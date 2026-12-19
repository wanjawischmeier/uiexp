//! Text: shaping (rustybuzz, a HarfBuzz port), rasterization (ab_glyph) into one CPU atlas,
//! greedy line breaking, measurement and glyph placement.
//!
//! Thread split:
//! - `TextEngine` lives on the layout worker. It shapes every text node of a snapshot, makes
//!   sure each glyph is in the atlas, and hands out `Arc<Shaped>` (advances + atlas slots).
//! - The render thread only runs `break_lines` / `measure` / `place` over those cached runs
//!   (Taffy measure callback, gesture islands, draw list). Cost is bounded by
//!   MAX_TEXTS * MAX_TEXT_BYTES.
//!
//! Known limits: LTR only (no bidi), no font fallback, one font, text is drawn above all
//! boxes, glyphs are rasterized at logical size (blurry at scale factors != 1).

use ab_glyph::{point, Font, FontRef, GlyphId, PxScale};
use bytemuck::{Pod, Zeroable};
use log::{info, warn};
use proto::scene::{SceneIndex, SceneSnapshot, WireText, MAX_TEXTS, MAX_TEXT_BYTES, TEXT_ALIGN_MASK, TEXT_ALIGN_SHIFT, TEXT_WRAP};
use proto::Rect;
use std::{collections::HashMap, ops::Range, sync::Arc};

pub const ATLAS_SIZE: u32 = 1024;
pub const MAX_GLYPHS: usize = 8192;
const _: () = assert!(MAX_GLYPHS >= MAX_TEXTS * MAX_TEXT_BYTES);
const WRAP_EPS: f32 = 0.05; // float slack so a measured width never re-wraps itself

// ---------------------------------------------------------------------------------------
// Data
// ---------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GlyphKind {
    Normal,
    Space,   // break opportunity after it, trailing ones don't count toward line width
    Newline, // forced break, zero width, never drawn
}

#[derive(Clone, Copy, Debug)]
pub struct Slot {
    pub uv: [f32; 4], // u0 v0 u1 v1
    pub w: f32,
    pub h: f32,
    pub left: f32, // bitmap origin relative to the pen, baseline-relative y (down)
    pub top: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct ShapedGlyph {
    pub gid: u32,
    pub advance: f32,
    pub x_off: f32,
    pub y_off: f32, // HarfBuzz convention: up is positive
    pub kind: GlyphKind,
    pub slot: Option<Slot>,
}

#[derive(Debug)]
pub struct Shaped {
    pub glyphs: Vec<ShapedGlyph>,
    pub line_height: f32,
    pub baseline: f32, // from the top of a line box
    pub max_line_width: f32,
    pub min_word_width: f32,
    pub wrap: bool,
    pub align: u8, // 0 left, 1 center, 2 right
    pub color: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
pub struct GlyphInst {
    pub rect: [f32; 4], // x y w h, logical px
    pub uv: [f32; 4],
    pub color: [f32; 4],
}

#[derive(Clone)]
pub struct AtlasImage {
    pub gen: u64, // 0 = nothing to upload
    pub pixels: Vec<u8>, // ATLAS_SIZE^2, R8; empty when there is no font
}
impl AtlasImage {
    pub fn empty() -> AtlasImage {
        AtlasImage { gen: 0, pixels: Vec::new() }
    }
}

// ---------------------------------------------------------------------------------------
// Line breaking, measurement, placement (render-thread safe: no allocation, bounded loops)
// ---------------------------------------------------------------------------------------

/// Greedy breaking. Calls `f(glyph range, line width without trailing spaces)` once per line;
/// there is always at least one line. `max_w = None` only breaks at newlines.
pub fn break_lines(s: &Shaped, max_w: Option<f32>, mut f: impl FnMut(Range<usize>, f32)) {
    let g = &s.glyphs;
    let limit = max_w.unwrap_or(f32::INFINITY) + WRAP_EPS;
    let mut start = 0usize;
    let mut x = 0.0f32; // advance of g[start..i], including spaces
    let mut vis = 0.0f32; // advance up to the last non-space glyph
    let mut last_break: Option<(usize, f32)> = None; // (index after the space, width before it)
    let mut i = 0usize;
    while i < g.len() {
        let gl = &g[i];
        match gl.kind {
            GlyphKind::Newline => {
                f(start..i, vis);
                start = i + 1;
                x = 0.0;
                vis = 0.0;
                last_break = None;
                i += 1;
                continue;
            }
            GlyphKind::Space => {
                x += gl.advance;
                last_break = Some((i + 1, vis));
                i += 1;
                continue;
            }
            GlyphKind::Normal => {}
        }
        if x + gl.advance > limit && i > start {
            if let Some((bi, bw)) = last_break.filter(|(bi, _)| *bi > start) {
                f(start..bi, bw);
                start = bi;
                x = g[start..i].iter().map(|g| g.advance).sum();
                vis = x; // no spaces after the last break opportunity
                last_break = None;
                continue; // re-check glyph i against the new line
            }
            f(start..i, vis); // a single word wider than the box: break mid-word
            start = i;
            x = 0.0;
            vis = 0.0;
            last_break = None;
        }
        x += gl.advance;
        vis = x;
        i += 1;
    }
    f(start..g.len(), vis);
}

#[derive(Clone, Copy, Debug)]
pub enum Avail {
    Definite(f32),
    MinContent,
    MaxContent,
}

fn sane(v: f32) -> f32 {
    if v.is_finite() {
        v.max(0.0)
    } else {
        0.0
    }
}

/// Taffy measure: (width, height) of the run given known dimensions and available width.
pub fn measure(s: &Shaped, known_w: Option<f32>, known_h: Option<f32>, avail_w: Avail) -> (f32, f32) {
    let w = match known_w {
        Some(w) => sane(w),
        None if !s.wrap => s.max_line_width,
        None => match avail_w {
            Avail::Definite(w) => s.max_line_width.min(sane(w)),
            Avail::MinContent => s.min_word_width,
            Avail::MaxContent => s.max_line_width,
        },
    };
    let h = match known_h {
        Some(h) => sane(h),
        None => {
            let mut lines = 0u32;
            break_lines(s, s.wrap.then_some(w), |_, _| lines += 1);
            lines as f32 * s.line_height
        }
    };
    (w, h)
}

/// Quad origins (relative to the node's top-left) for every visible glyph, laid out for a
/// node `width` wide.
pub fn place(s: &Shaped, width: f32, mut emit: impl FnMut(f32, f32, &Slot)) {
    let mut line = 0usize;
    break_lines(s, s.wrap.then_some(width), |range, lw| {
        let ox = match s.align {
            1 => (width - lw) * 0.5,
            2 => width - lw,
            _ => 0.0,
        }
        .max(0.0);
        let base = line as f32 * s.line_height + s.baseline;
        let mut pen = ox;
        for g in &s.glyphs[range] {
            if let Some(slot) = &g.slot {
                emit((pen + g.x_off + slot.left).round(), (base - g.y_off + slot.top).round(), slot);
            }
            pen += g.advance;
        }
        line += 1;
    });
}

/// Glyph quads for a whole scene. `rects` is the absolute draw list (parallel to nodes).
pub fn emit_glyphs(texts: &[Option<Arc<Shaped>>], hidden: &[bool], rects: &[Rect], out: &mut Vec<GlyphInst>) {
    out.clear();
    for (i, t) in texts.iter().enumerate() {
        let Some(sh) = t else { continue };
        if hidden.get(i).copied().unwrap_or(true) {
            continue;
        }
        let Some(r) = rects.get(i) else { continue };
        place(sh, r.w, |gx, gy, slot| {
            if out.len() < MAX_GLYPHS {
                out.push(GlyphInst { rect: [r.x + gx, r.y + gy, slot.w, slot.h], uv: slot.uv, color: sh.color });
            }
        });
    }
}

impl Shaped {
    fn finish(mut self) -> Shaped {
        let mut widest = 0.0f32;
        break_lines(&self, None, |_, w| widest = widest.max(w));
        self.max_line_width = widest;
        let (mut cur, mut min_word) = (0.0f32, 0.0f32);
        for g in &self.glyphs {
            if g.kind == GlyphKind::Normal {
                cur += g.advance;
                min_word = min_word.max(cur);
            } else {
                cur = 0.0;
            }
        }
        self.min_word_width = min_word;
        self
    }
}

// ---------------------------------------------------------------------------------------
// Engine (layout worker only)
// ---------------------------------------------------------------------------------------

#[derive(Default)]
struct Packer {
    x: u32,
    y: u32,
    row_h: u32,
}
impl Packer {
    fn alloc(&mut self, w: u32, h: u32) -> Option<(u32, u32)> {
        let (w, h) = (w + 1, h + 1); // 1px padding against bleeding
        if w > ATLAS_SIZE || h > ATLAS_SIZE {
            return None;
        }
        if self.x + w > ATLAS_SIZE {
            self.x = 0;
            self.y += self.row_h;
            self.row_h = 0;
        }
        if self.y + h > ATLAS_SIZE {
            return None;
        }
        let p = (self.x, self.y);
        self.x += w;
        self.row_h = self.row_h.max(h);
        Some(p)
    }
}

pub struct TextEngine {
    font: FontRef<'static>,
    face: rustybuzz::Face<'static>,
    upem: f32,
    scale_k: f32, // ab_glyph PxScale per px of em size
    cache: HashMap<(u32, u32), Option<Slot>>,
    packer: Packer,
    atlas: Arc<AtlasImage>,
    full: bool,
    touched: bool,
}

const DEFAULT_FONTS: &[&str] = &[
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    "/usr/share/fonts/TTF/DejaVuSans.ttf",
    "/usr/share/fonts/dejavu/DejaVuSans.ttf",
    "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
    "/usr/share/fonts/liberation/LiberationSans-Regular.ttf",
    "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
    "/usr/share/fonts/noto/NotoSans-Regular.ttf",
    "/usr/share/fonts/google-noto/NotoSans-Regular.ttf",
];

fn find_font() -> Option<(String, Vec<u8>)> {
    let mut cands: Vec<String> = std::env::var("RENDERD_FONT").into_iter().collect();
    cands.extend(DEFAULT_FONTS.iter().map(|s| s.to_string()));
    cands.into_iter().find_map(|p| std::fs::read(&p).ok().map(|b| (p, b)))
}

impl TextEngine {
    /// Loads `$RENDERD_FONT` or a common system font. None = text nodes measure as 0x0.
    pub fn load() -> Option<TextEngine> {
        let Some((path, bytes)) = find_font() else {
            warn!("text: no font found (set RENDERD_FONT=/path/to/font.ttf); text nodes will be empty");
            return None;
        };
        let data: &'static [u8] = Box::leak(bytes.into_boxed_slice()); // lives as long as the process
        let font = match FontRef::try_from_slice(data) {
            Ok(f) => f,
            Err(e) => {
                warn!("text: cannot parse font {path}: {e}");
                return None;
            }
        };
        let Some(face) = rustybuzz::Face::from_slice(data, 0) else {
            warn!("text: rustybuzz cannot parse font {path}");
            return None;
        };
        let upem = font.units_per_em().unwrap_or(1000.0).max(1.0);
        let scale_k = font.height_unscaled() / upem;
        info!("text: using font {path} (units/em {upem})");
        Some(TextEngine {
            font,
            face,
            upem,
            scale_k,
            cache: HashMap::new(),
            packer: Packer::default(),
            atlas: Arc::new(AtlasImage { gen: 0, pixels: vec![0; (ATLAS_SIZE * ATLAS_SIZE) as usize] }),
            full: false,
            touched: false,
        })
    }

    pub fn atlas(&self) -> Arc<AtlasImage> {
        self.atlas.clone()
    }

    /// Shape every text node; result is parallel to the snapshot's nodes. If the atlas fills
    /// up, it is cleared and the whole scene is shaped once more.
    pub fn shape_scene(&mut self, snap: &SceneSnapshot, idx: &SceneIndex) -> Vec<Option<Arc<Shaped>>> {
        let texts = snap.texts();
        for attempt in 0..2 {
            self.full = false;
            self.touched = false;
            let mut out: Vec<Option<Arc<Shaped>>> = vec![None; idx.n];
            for (i, ti) in idx.text_of.iter().enumerate() {
                if let Some(ti) = ti {
                    out[i] = Some(Arc::new(self.shape(&texts[*ti])));
                }
            }
            if !self.full {
                return out;
            }
            if attempt == 1 {
                warn!("text: glyph atlas too small for this scene; some glyphs are not drawn");
                return out;
            }
            self.reset_atlas();
        }
        unreachable!()
    }

    fn reset_atlas(&mut self) {
        self.cache.clear();
        self.packer = Packer::default();
        let img = Arc::make_mut(&mut self.atlas);
        img.pixels.fill(0);
        img.gen += 1;
    }

    fn shape(&mut self, wt: &WireText) -> Shaped {
        let text = wt.text();
        let size = if wt.font_size.is_finite() { wt.font_size.clamp(4.0, 200.0) } else { 14.0 };
        let k = size / self.upem;

        let mut buf = rustybuzz::UnicodeBuffer::new();
        buf.push_str(text);
        buf.guess_segment_properties();
        buf.set_direction(rustybuzz::Direction::LeftToRight); // no bidi yet
        let out = rustybuzz::shape(&self.face, &[], buf);

        let mut glyphs = Vec::with_capacity(out.len());
        for (inf, pos) in out.glyph_infos().iter().zip(out.glyph_positions()) {
            let ch = text.get(inf.cluster as usize..).and_then(|s| s.chars().next());
            let kind = match ch {
                Some('\n') => GlyphKind::Newline,
                Some(c) if c.is_whitespace() => GlyphKind::Space,
                _ => GlyphKind::Normal,
            };
            let slot = if kind == GlyphKind::Normal { self.slot_for(inf.glyph_id, size) } else { None };
            glyphs.push(ShapedGlyph {
                gid: inf.glyph_id,
                advance: if kind == GlyphKind::Newline { 0.0 } else { pos.x_advance as f32 * k },
                x_off: pos.x_offset as f32 * k,
                y_off: pos.y_offset as f32 * k,
                kind,
                slot,
            });
        }

        let asc = self.font.ascent_unscaled() * k;
        let desc = self.font.descent_unscaled() * k;
        let gap = self.font.line_gap_unscaled() * k;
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
        }
        .finish()
    }

    fn slot_for(&mut self, gid: u32, size: f32) -> Option<Slot> {
        let key = (gid, (size * 4.0).round() as u32);
        if let Some(s) = self.cache.get(&key) {
            return *s;
        }
        match self.rasterize(gid, size) {
            Ok(slot) => {
                self.cache.insert(key, slot);
                slot
            }
            Err(()) => {
                self.full = true; // not cached: retried after the reset
                None
            }
        }
    }

    fn rasterize(&mut self, gid: u32, size: f32) -> Result<Option<Slot>, ()> {
        if gid > u16::MAX as u32 {
            return Ok(None);
        }
        let scale = PxScale::from(size * self.scale_k);
        let glyph = GlyphId(gid as u16).with_scale_and_position(scale, point(0.0, 0.0));
        let Some(og) = self.font.outline_glyph(glyph) else { return Ok(None) }; // e.g. blank glyphs
        let b = og.px_bounds();
        let (w, h) = (b.width().ceil() as u32, b.height().ceil() as u32);
        if w == 0 || h == 0 {
            return Ok(None);
        }
        let (ax, ay) = self.packer.alloc(w, h).ok_or(())?;
        if !self.touched {
            self.touched = true;
            Arc::make_mut(&mut self.atlas).gen += 1;
        }
        let img = Arc::make_mut(&mut self.atlas);
        og.draw(|x, y, c| {
            if x < w && y < h {
                img.pixels[((ay + y) * ATLAS_SIZE + ax + x) as usize] = (c.clamp(0.0, 1.0) * 255.0).round() as u8;
            }
        });
        let s = ATLAS_SIZE as f32;
        Ok(Some(Slot {
            uv: [ax as f32 / s, ay as f32 / s, (ax + w) as f32 / s, (ay + h) as f32 / s],
            w: w as f32,
            h: h as f32,
            left: b.min.x,
            top: b.min.y,
        }))
    }
}

// ---------------------------------------------------------------------------------------
// Tests (no font needed: monospace runs built by hand)
// ---------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn mono(text: &str, adv: f32, wrap: bool) -> Shaped {
        let glyphs = text
            .chars()
            .map(|c| ShapedGlyph {
                gid: 0,
                advance: if c == '\n' { 0.0 } else { adv },
                x_off: 0.0,
                y_off: 0.0,
                kind: match c {
                    '\n' => GlyphKind::Newline,
                    c if c.is_whitespace() => GlyphKind::Space,
                    _ => GlyphKind::Normal,
                },
                slot: None,
            })
            .collect();
        Shaped { glyphs, line_height: 20.0, baseline: 15.0, max_line_width: 0.0, min_word_width: 0.0, wrap, align: 0, color: [1.0; 4] }
            .finish()
    }

    fn lines(s: &Shaped, w: Option<f32>) -> Vec<(Range<usize>, f32)> {
        let mut v = Vec::new();
        break_lines(s, w, |r, lw| v.push((r, lw)));
        v
    }

    #[test]
    fn breaks_at_spaces() {
        let s = mono("aa bb cc", 10.0, true);
        assert_eq!((s.max_line_width, s.min_word_width), (80.0, 20.0));
        assert_eq!(lines(&s, Some(50.0)), vec![(0..6, 50.0), (6..8, 20.0)]);
        assert_eq!(lines(&s, None).len(), 1);
    }

    #[test]
    fn breaks_inside_a_long_word_and_at_newlines() {
        let s = mono("abcdef", 10.0, true);
        assert_eq!(lines(&s, Some(25.0)).len(), 3);
        let s = mono("a\nb", 10.0, false);
        assert_eq!(lines(&s, None), vec![(0..1, 10.0), (2..3, 10.0)]);
    }

    #[test]
    fn measure_matches_placement_width() {
        let s = mono("aa bb cc", 10.0, true);
        let (w, h) = measure(&s, None, None, Avail::Definite(50.0));
        assert_eq!((w, h), (50.0, 40.0));
        assert_eq!(measure(&s, None, None, Avail::MinContent).0, 20.0);
        assert_eq!(measure(&s, None, None, Avail::MaxContent), (80.0, 20.0));
        // laying out at exactly the measured width must give the same line count
        assert_eq!(lines(&s, Some(w)).len(), 2);
    }
}