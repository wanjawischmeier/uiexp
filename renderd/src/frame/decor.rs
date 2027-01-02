//! What renderd draws around a window: the title bar with its buttons, and the border. It
//! is outside of what the app can draw on, in a position table of its own, and only written
//! again if it looks different. The title is shaped by a worker, like the app's texts.

use super::cover::Extent;
use crate::desk::{Button, BAR, BORDER, BUTTON};
use crate::gfx::{rgba8, Draw, Entry, Instance, Range, Ranges, Rect, Table, Uploads, Write};
use crate::layout::LRect;
use crate::text::{emit_glyphs, GlyphList, Shaped};
use crate::worker::{Inputs, RegionLayout};
use crate::scene::TITLE;
use proto::{
    program::NO_NODE,
    scene::{WireText, TEXT_ALIGN_SHIFT},
};
use std::sync::Arc;

const PADDING: f32 = 10.0; // left of the title
const FONT_SIZE: f32 = 13.0;

const ACTIVE: [f32; 4] = [0.2, 0.23, 0.34, 1.0];
const INACTIVE: [f32; 4] = [0.12, 0.13, 0.17, 1.0];
const ACTIVE_TEXT: [f32; 4] = [0.92, 0.94, 1.0, 1.0];
const INACTIVE_TEXT: [f32; 4] = [0.55, 0.57, 0.63, 1.0];
const HOVER: [f32; 4] = [0.33, 0.37, 0.52, 1.0];
const PRESSED: [f32; 4] = [0.15, 0.17, 0.25, 1.0];
const CLOSE_HOVER: [f32; 4] = [0.78, 0.25, 0.25, 1.0];
const CLOSE_PRESSED: [f32; 4] = [0.6, 0.15, 0.15, 1.0];
const STUCK: [f32; 4] = [0.5, 0.2, 0.1, 1.0]; // the app does not answer

/// The entries of the position table, after the window's own.
const BOXES: usize = 1;
const TITLE_AT: usize = 2;
const CLOSE_AT: usize = 3;
const SLOTS: usize = 4;

/// The texts of a title bar, in the order of the runs of its layout. Only the words of the
/// title are up to the app.
pub fn texts(title: &str) -> [WireText; 2] {
    let mut close = WireText::new(NO_NODE, "\u{d7}", FONT_SIZE + 5.0).0;
    close.flags = 1 << TEXT_ALIGN_SHIFT; // centered
    [WireText::new(NO_NODE, title, FONT_SIZE).0, close]
}

/// Each text is relative to the place it has in the bar, so that no size matters here.
pub fn lay_out(inputs: Inputs, epoch: u64, shaped: &[Option<Arc<Shaped>>]) -> RegionLayout {
    let snap = |v: f32| (v * inputs.scale).round() / inputs.scale;
    let rects: Vec<Rect> = shaped
        .iter()
        .zip([0.0, BUTTON])
        .map(|(text, w)| {
            let height = text.as_ref().map_or(0.0, |t| t.line_height);
            Rect { y: snap((BAR - height) / 2.0), w, ..Rect::default() }
        })
        .collect();
    let mut glyphs = GlyphList::default();
    emit_glyphs(shaped, &rects, &mut glyphs);
    RegionLayout::new(TITLE, inputs, epoch, Vec::new(), rects, glyphs)
}

/// What decides how it looks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    pub size: (f32, f32), // with the decorations
    pub scale: f32,
    pub active: bool,
    pub minimize: Button,
    pub close: Button,
    pub stuck: bool, // the app has not answered a close request
}

pub struct Decor {
    entries: [Entry; SLOTS],
    table: Option<Range>,
    range: Option<Range>,
    title: Option<Arc<RegionLayout>>,
    written: Option<(Look, Option<u64>)>, // with the serial of the title
    draws: Vec<(Draw, Extent)>,
}

impl Decor {
    pub fn new() -> Decor {
        let entries = [Entry::FIXED; SLOTS];
        Decor { entries, table: None, range: None, title: None, written: None, draws: Vec::new() }
    }

    /// Put the window here on the surface.
    pub fn place(&mut self, r: LRect) {
        self.entries[0] = Entry::new([r.x, r.y], [r.x, r.y, r.x + r.w, r.y + r.h]);
    }

    /// Where the window is on the surface, with its decorations.
    pub fn at(&self) -> &Entry {
        &self.entries[0]
    }

    pub fn draws(&self) -> &[(Draw, Extent)] {
        &self.draws
    }

    /// None if nothing has been composed, or if there was no room.
    pub fn table(&self) -> Option<Table<'_>> {
        let range = self.table.as_ref()?;
        Some(Table { page: range.page, start: range.start, slots: &self.entries, boxes_at: SLOTS as u32 })
    }

    /// Show this title from now on. Its glyphs must be uploaded in this frame at the latest.
    pub fn set_title(&mut self, title: Option<&Arc<RegionLayout>>, retire: impl FnMut(Arc<RegionLayout>)) {
        if title.map(|t| t.serial) != self.title.as_ref().map(|t| t.serial) {
            let old = std::mem::replace(&mut self.title, title.cloned());
            old.into_iter().for_each(retire);
        }
    }

    /// True if anything has changed: then `uploads` has it.
    pub fn compose(&mut self, look: Look, ranges: &mut Ranges, uploads: &mut Uploads) -> bool {
        let wanted = Some((look, self.title.as_ref().map(|t| t.serial)));
        if self.written == wanted {
            return false;
        }
        self.written = None;
        self.draws.clear();
        uploads.instances.clear();
        uploads.writes.clear();
        uploads.boxes.clear();

        let snap = |v: f32| (v * look.scale).round() / look.scale;
        let ((w, h), bar, line) = (look.size, snap(BAR), snap(BORDER));
        let (minimize_at, close_at) = (snap(w - 2.0 * BUTTON), snap(w - BUTTON));
        self.entries[TITLE_AT] = Entry::new([snap(PADDING), 0.0], [0.0, 0.0, minimize_at, bar]);
        self.entries[CLOSE_AT] = Entry::new([close_at, 0.0], [close_at, 0.0, w, bar]);

        let (color, text_color) = if look.active { (ACTIVE, ACTIVE_TEXT) } else { (INACTIVE, INACTIVE_TEXT) };
        let minimize_color = match look.minimize {
            Button::Pressed => PRESSED,
            Button::Hovered => HOVER,
            Button::Idle => color,
        };
        let close_color = match look.close {
            Button::Pressed => CLOSE_PRESSED,
            Button::Hovered => CLOSE_HOVER,
            Button::Idle if look.stuck => STUCK,
            Button::Idle => color,
        };
        let boxes = [
            ([0.0, 0.0, w, bar], color),
            ([0.0, bar, line, h - bar], color),
            ([w - line, bar, line, h - bar], color),
            ([0.0, h - line, w, line], color),
            ([minimize_at, 0.0, close_at - minimize_at, bar], minimize_color),
            ([snap(minimize_at + BUTTON / 2.0 - 5.0), snap(BAR / 2.0), snap(10.0), line], ACTIVE_TEXT),
            ([close_at, 0.0, w - close_at, bar], close_color),
        ];
        for ([x, y, w, h], color) in boxes {
            uploads.instances.push(Instance::rect(&Rect { x, y, w, h, color, ..Rect::default() }, BOXES));
        }
        if let Some(title) = &self.title {
            for run in &title.glyphs.runs {
                let (entry, color) = if run.node == 0 { (TITLE_AT, text_color) } else { (CLOSE_AT, ACTIVE_TEXT) };
                let glyphs = &title.glyphs.glyphs[run.start as usize..run.end as usize];
                uploads.instances.extend(glyphs.iter().map(|g| Instance::glyph(g, rgba8(color), entry)));
            }
        }

        let len = uploads.instances.len();
        if !ranges.fit(&mut self.table, SLOTS) || !ranges.fit(&mut self.range, len) {
            uploads.instances.clear();
            return false; // there will be room in a later frame
        }
        let Some(range) = &self.range else { return false };
        uploads.writes.push(Write { page: range.page, start: range.start, instances: 0..len });
        let draw = Draw { page: range.page, start: range.start, end: range.start + len as u32 };
        let area = w * bar + 2.0 * line * (h - bar) + w * line;
        self.draws.push((draw, Extent { bounds: [0.0, 0.0, w, h], cover: [0.0, 0.0, w, bar], area }));
        self.written = wanted;
        true
    }

    /// What it has on the GPU, in instances.
    pub fn instances(&self) -> usize {
        [&self.table, &self.range].into_iter().flatten().map(Range::size).sum()
    }

    /// Give back everything on the GPU.
    pub fn clear(&mut self, ranges: &mut Ranges) {
        ranges.free(self.range.take());
        ranges.free(self.table.take());
        self.draws.clear();
        self.written = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gfx::NO_CLIP;
    use crate::text::{Glyph, TextRun};

    #[test]
    fn it_is_only_written_if_it_looks_different() {
        let mut ranges = Ranges::default();
        let (mut decor, mut uploads) = (Decor::new(), Uploads::default());
        let look = Look { size: (200.0, 100.0), scale: 1.0, active: true, minimize: Button::Idle, close: Button::Idle, stuck: false };
        decor.place(LRect { x: 10.0, y: 20.0, w: 200.0, h: 100.0 });
        assert!(!decor.compose(look, &mut ranges, &mut uploads)); // no page yet
        ranges.add_page();
        assert!(decor.compose(look, &mut ranges, &mut uploads));
        assert_eq!(uploads.instances.len(), 7);
        assert!(!decor.compose(look, &mut ranges, &mut uploads));
        decor.place(LRect { x: 50.0, y: 20.0, w: 200.0, h: 100.0 });
        assert!(!decor.compose(look, &mut ranges, &mut uploads));
        assert_eq!(decor.table().unwrap().slots[0].offset, [50.0, 20.0]);

        let run = |node, start| TextRun { node, start, end: start + 1, color: [1.0; 4], clip: NO_CLIP };
        let glyphs = GlyphList { glyphs: vec![Glyph::default(); 2], runs: vec![run(0, 0), run(1, 1)] };
        let inputs = Inputs { rev: 0, order: 0, w: 0.0, h: 0.0, scale: 1.0 };
        let title = Arc::new(RegionLayout::new(TITLE, inputs, 0, Vec::new(), Vec::new(), glyphs));
        decor.set_title(Some(&title), |_| panic!("there was none"));
        assert!(decor.compose(look, &mut ranges, &mut uploads));
        let entries: Vec<_> = uploads.instances[7..].iter().map(|i| i.entry()).collect();
        assert_eq!(entries, [TITLE_AT, CLOSE_AT]);
        assert!(decor.compose(Look { active: false, ..look }, &mut ranges, &mut uploads));

        decor.clear(&mut ranges);
        assert!(ranges.unused() && decor.draws().is_empty());
    }
}
