use super::*;
use super::atlas::Atlas;
use crate::scene::Handle;
use std::{
    collections::HashSet,
    sync::{
        atomic::AtomicUsize,
        mpsc::{channel, Receiver, Sender},
    },
};

// ---------------------------------------------------------------------------------------
// Shaping (one layout worker at a time per window)
// ---------------------------------------------------------------------------------------

/// Everything that determines a `Shaped` besides the engine state (scale and atlas reset
/// clear the cache, so they are not part of the key).
#[derive(Hash, PartialEq, Eq)]
struct ShapeKey {
    text: String,
    size: u32,
    flags: u32,
    color: [u32; 4],
}
impl ShapeKey {
    fn of(wt: &WireText) -> ShapeKey {
        ShapeKey { text: wt.text().to_owned(), size: wt.font_size.to_bits(), flags: wt.flags, color: wt.color.map(f32::to_bits) }
    }
}

/// The text of one window: its shaped runs and its part of the glyph atlas. Each window has
/// its own lock, and no amount of text in one takes anything from another.
pub struct WindowText {
    slots: HashMap<(u8, u32, u32), Option<Slot>>, // (font, glyph, physical size * 4) -> slot
    shapes: HashMap<ShapeKey, Arc<Shaped>>,       // shared by all regions
    used: HashMap<Handle, Vec<Arc<Shaped>>>,      // the runs of each region's latest call
    atlas: Atlas,
    epoch: u64,
    scale: f32,
    full: bool,
    newest: u64, // seq of the newest scene shaped from
    uploads: Sender<Upload>,
}

impl WindowText {
    /// The receiver gets the glyphs that results refer to, always before the result. None if
    /// the atlas has no room for another window.
    pub fn new(pool: &Arc<PagePool>) -> Option<(WindowText, Receiver<Upload>)> {
        let (uploads, rx) = channel();
        let text = WindowText {
            slots: HashMap::new(),
            shapes: HashMap::new(),
            used: HashMap::new(),
            atlas: Atlas::new(pool.clone())?,
            epoch: 0,
            scale: 1.0,
            full: false,
            newest: 0,
            uploads,
        };
        Some((text, rx))
    }

    /// How many atlas pages the window has, now and later.
    pub fn pages(&self) -> Arc<AtomicUsize> {
        self.atlas.count.clone()
    }

    /// Drop the shaped runs. The atlas stays, so nothing on screen is affected.
    pub fn forget_runs(&mut self) {
        (self.shapes, self.used) = (HashMap::new(), HashMap::new());
    }

    /// Changes when the atlas is cleared: everything shaped before is then invalid.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Forget the runs of regions that do not exist in the scene `seq`. An older scene than
    /// another worker's must not forget the newer one's regions.
    pub fn retain_regions(&mut self, seq: u64, live: impl Fn(Handle) -> bool) {
        if seq < self.newest {
            return;
        }
        self.newest = seq;
        self.used.retain(|&region, _| live(region));
        self.drop_unused_runs();
    }

    fn drop_unused_runs(&mut self) {
        // one reference is the map's own
        self.shapes.retain(|_, run| Arc::strong_count(run) > 1);
    }

    /// Shape the texts of one region; the result is parallel to `texts`. The runs stay cached
    /// until the region's next call. `scale` is the window scale factor: glyphs are
    /// rasterized at `size * scale`. A scale change or a full atlas clears the atlas.
    pub fn shape_texts(
        &mut self,
        fonts: &Fonts,
        region: Handle,
        texts: &[Option<&WireText>],
        scale: f32,
    ) -> Vec<Option<Arc<Shaped>>> {
        let scale = if scale.is_finite() { scale.clamp(0.5, 4.0) } else { 1.0 };
        if (scale - self.scale).abs() > 1e-3 {
            self.scale = scale;
            self.reset_atlas();
        }
        self.used.remove(&region);
        let mut retried = false;
        loop {
            self.full = false;
            let mut out: Vec<Option<Arc<Shaped>>> = vec![None; texts.len()];
            let mut runs = Vec::new();
            for (slot, wt) in out.iter_mut().zip(texts) {
                let Some(wt) = *wt else { continue };
                let key = ShapeKey::of(wt);
                let run = match self.shapes.get(&key) {
                    Some(run) => run.clone(),
                    None => {
                        let was_full = std::mem::replace(&mut self.full, false);
                        let run = Arc::new(self.shape(fonts, wt));
                        // a run with glyphs that did not fit is used now, but never cached
                        if !self.full {
                            self.shapes.insert(key, run.clone());
                        }
                        self.full |= was_full;
                        run
                    }
                };
                runs.push(run.clone());
                *slot = Some(run);
            }
            if self.full {
                if !retried && self.worth_resetting(&runs) {
                    self.reset_atlas();
                    retried = true;
                    continue;
                }
                warn!("text: glyph atlas too small for this scene; some glyphs are not drawn");
            }
            self.used.insert(region, runs);
            self.drop_unused_runs();
            let bitmaps = self.atlas.take_new();
            if !bitmaps.is_empty() {
                // fails if the window is gone
                let _ = self.uploads.send(Upload { epoch: self.epoch, bitmaps });
            }
            return out;
        }
    }

    /// True if over a quarter of the cached glyphs belong to no live run, so a reset frees
    /// real space. Right after a reset this is false, so a scene that cannot fit never makes
    /// regions invalidate each other forever.
    fn worth_resetting(&self, current: &[Arc<Shaped>]) -> bool {
        let live: HashSet<(u16, [u16; 4])> = self
            .used
            .values()
            .flatten()
            .chain(current)
            .flat_map(|run| &run.glyphs)
            .filter_map(|g| g.slot)
            .map(|s| (s.layer, s.uv))
            .collect();
        let cached = self.slots.values().filter(|s| s.is_some()).count();
        live.len() * 4 < cached * 3
    }

    fn reset_atlas(&mut self) {
        self.slots.clear();
        self.shapes.clear(); // cached runs refer to atlas slots
        self.used.clear();
        self.atlas.clear();
        self.epoch += 1;
    }

    fn shape(&mut self, fonts: &Fonts, wt: &WireText) -> Shaped {
        let text = wt.text();
        let size = if wt.font_size.is_finite() { wt.font_size.clamp(4.0, 200.0) } else { 14.0 };
        let phys = size * self.scale;

        // 1. runs: maximal stretches with one bidi level and one font
        let info = BidiInfo::new(text, None);
        let mut runs: Vec<(Range<usize>, u8, usize)> = Vec::new();
        let mut cur: Option<(usize, u8, usize)> = None;
        for (bi, ch) in text.char_indices() {
            let level = info.levels.get(bi).map_or(0, |l| l.number());
            let font = fonts.pick(ch, cur.map(|c| c.2));
            if let Some((s, l, f)) = cur {
                if l == level && f == font {
                    continue;
                }
                runs.push((s..bi, l, f));
            }
            cur = Some((bi, level, font));
        }
        if let Some((s, l, f)) = cur {
            runs.push((s..text.len(), l, f));
        }

        // 2. shape each run in its own direction; RTL output is reversed back to logical order
        let mut glyphs: Vec<ShapedGlyph> = Vec::new();
        for (range, level, fi) in runs {
            let run_text = &text[range];
            let rtl = level & 1 == 1;
            let k = size / fonts.0[fi].upem;

            let mut buf = rustybuzz::UnicodeBuffer::new();
            buf.push_str(run_text);
            buf.guess_segment_properties(); // script + language
            buf.set_direction(if rtl { rustybuzz::Direction::RightToLeft } else { rustybuzz::Direction::LeftToRight });
            let out = rustybuzz::shape(&fonts.0[fi].face, &[], buf);

            let first = glyphs.len();
            for (inf, pos) in out.glyph_infos().iter().zip(out.glyph_positions()) {
                let ch = run_text.get(inf.cluster as usize..).and_then(|s| s.chars().next());
                let kind = match ch {
                    Some('\n') => GlyphKind::Newline,
                    Some(c) if c.is_whitespace() => GlyphKind::Space,
                    _ => GlyphKind::Normal,
                };
                let slot = if kind == GlyphKind::Normal { self.slot_for(fonts, fi, inf.glyph_id, phys) } else { None };
                glyphs.push(ShapedGlyph {
                    gid: inf.glyph_id,
                    advance: if kind == GlyphKind::Newline { 0.0 } else { pos.x_advance as f32 * k },
                    x_off: pos.x_offset as f32 * k,
                    y_off: pos.y_offset as f32 * k,
                    kind,
                    level,
                    slot,
                });
            }
            if rtl {
                glyphs[first..].reverse();
            }
        }
        glyphs.truncate(MAX_RUN_GLYPHS);

        // 3. line metrics always come from the primary font
        let k0 = size / fonts.0[0].upem;
        let f0 = &fonts.0[0].font;
        let (asc, desc, gap) = (f0.ascent_unscaled() * k0, f0.descent_unscaled() * k0, f0.line_gap_unscaled() * k0);
        let col = |v: f32| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 };
        Shaped {
            glyphs,
            line_height: (asc - desc + gap).max(1.0),
            baseline: asc + gap * 0.5,
            max_line_width: 0.0,
            min_word_width: 0.0,
            wrap: wt.flags & TEXT_WRAP != 0,
            align: ((wt.flags & TEXT_ALIGN_MASK) >> TEXT_ALIGN_SHIFT).min(2) as u8,
            color: wt.color.map(col),
            scale: self.scale,
            bidi: false,
        }
        .finish()
    }

    fn slot_for(&mut self, fonts: &Fonts, fi: usize, gid: u32, phys: f32) -> Option<Slot> {
        let key = (fi as u8, gid, (phys * 4.0).round() as u32);
        if let Some(s) = self.slots.get(&key) {
            return *s;
        }
        match self.atlas.rasterize(&fonts.0[fi], gid, phys, self.scale) {
            Ok(slot) => {
                self.slots.insert(key, slot);
                slot
            }
            Err(()) => {
                self.full = true; // not cached: retried after the reset
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regions_keep_their_own_runs() {
        let Some(fonts) = Fonts::load() else { return }; // needs a system font
        let (mut window, uploads) = WindowText::new(&PagePool::new()).unwrap();
        let (a, b) = (WireText::new(1, "alpha", 14.0).0, WireText::new(2, "beta", 14.0).0);
        let mut shape = |id, text: &WireText| {
            window.shape_texts(&fonts, Handle { id, generation: 1 }, &[Some(text)], 1.0)[0].clone().unwrap()
        };
        let first = shape(1, &a);
        shape(2, &b);
        assert!(Arc::ptr_eq(&first, &shape(1, &a)));
        drop(first);
        window.retain_regions(5, |region| region.id == 2);
        assert_eq!(window.shapes.len(), 1);
        window.retain_regions(4, |_| false); // an older scene
        assert_eq!(window.shapes.len(), 1);
        assert_eq!(uploads.try_iter().count(), 2); // the third call had no new glyphs
    }

    #[test]
    fn large_glyphs_are_stretched_and_a_new_scale_starts_over() {
        let Some(fonts) = Fonts::load() else { return }; // needs a system font
        let (mut window, uploads) = WindowText::new(&PagePool::new()).unwrap();
        let text = WireText::new(1, "W", 200.0).0;
        let mut slot = |scale| {
            let run = window.shape_texts(&fonts, Handle { id: 1, generation: 1 }, &[Some(&text)], scale)[0].clone();
            run.unwrap().glyphs[0].slot.unwrap()
        };
        let (small, large) = (slot(1.0), slot(4.0));
        assert!((small.w - large.w).abs() < 3.0 && (small.top - large.top).abs() < 3.0); // logical px
        assert!(large.uv.iter().all(|&v| v as u32 <= PAGE_SIZE));
        assert_eq!(uploads.try_iter().map(|u| u.epoch).collect::<Vec<_>>(), [0, 1]);
    }
}
