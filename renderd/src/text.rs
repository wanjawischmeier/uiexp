//! Text: shaping (rustybuzz, a HarfBuzz port), rasterization (ab_glyph) into one CPU atlas,
//! greedy line breaking, bidi reordering, measurement and glyph placement.
//!
//! Thread split:
//! - `TextEngine` lives on the layout worker. It splits every text node into runs
//!   (bidi level x font), shapes each run, makes sure each glyph is in the atlas, and hands
//!   out `Arc<Shaped>`. Unchanged runs come from a cache.
//! - The render thread only runs `break_lines` / `measure` / `place` / `emit_glyphs` over
//!   those cached runs. Cost is bounded by MAX_TEXTS * MAX_RUN_GLYPHS.
//!
//! Units: advances, metrics and slots are in logical px. Bitmaps are rasterized at
//! `size * scale` (physical px) and glyph origins are snapped to the physical pixel grid.
//!
//! Known limits: no L1 whitespace rule per wrapped line, alignment is not mirrored for RTL
//! paragraphs, no emoji/colour fonts, no script-specific line breaking (CJK breaks only at
//! spaces or mid-word).

use ab_glyph::{point, Font, FontRef, GlyphId, PxScale};
use bytemuck::{Pod, Zeroable};
use log::{info, warn};
use proto::scene::{SceneIndex, SceneSnapshot, WireText, MAX_TEXTS, MAX_TEXT_BYTES, TEXT_ALIGN_MASK, TEXT_ALIGN_SHIFT, TEXT_WRAP};
use proto::Rect;
use std::{collections::HashMap, ops::Range, sync::Arc};
use unicode_bidi::BidiInfo;

pub const ATLAS_SIZE: u32 = 1024;
pub const MAX_GLYPHS: usize = 8192; // quads per frame
pub const MAX_RUN_GLYPHS: usize = 256; // glyphs per text node (shaping output is truncated)
const MAX_FONTS: usize = 6;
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

/// Atlas slot, in logical px (the bitmap is `scale` times larger in physical px).
#[derive(Clone, Copy, Debug)]
pub struct Slot {
    pub uv: [f32; 4], // u0 v0 u1 v1
    pub w: f32,
    pub h: f32,
    pub left: f32, // bitmap origin relative to the pen; y is relative to the baseline, down
    pub top: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct ShapedGlyph {
    pub gid: u32,
    pub advance: f32,
    pub x_off: f32,
    pub y_off: f32, // HarfBuzz convention: up is positive
    pub kind: GlyphKind,
    pub level: u8, // bidi embedding level (odd = right-to-left)
    pub slot: Option<Slot>,
}

/// Glyphs are stored in *logical* order (RTL runs are reversed back); `place` reorders each
/// line visually.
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
    pub scale: f32, // pixel snapping in `place`
    pub bidi: bool, // any glyph with level > 0: lines need visual reordering
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
pub struct GlyphInst {
    pub rect: [f32; 4], // x y w h, logical px
    pub uv: [f32; 4],
    pub color: [f32; 4],
}

/// Paint-order interleaving: draw rect instances `[previous rects_end, rects_end)`, then the
/// glyph quads `[glyph_start, glyph_end)`. One batch per visible text node, so at most
/// MAX_TEXTS batches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Batch {
    pub rects_end: u32,
    pub glyph_start: u32,
    pub glyph_end: u32,
}

#[derive(Clone, Default)]
pub struct GlyphList {
    pub quads: Vec<GlyphInst>,
    pub batches: Vec<Batch>,
}

#[derive(Clone)]
pub struct AtlasImage {
    pub gen: u64,        // 0 = nothing to upload
    pub pixels: Vec<u8>, // ATLAS_SIZE^2, R8; empty when there is no font
}
impl AtlasImage {
    pub fn empty() -> AtlasImage {
        AtlasImage { gen: 0, pixels: Vec::new() }
    }
}

// ---------------------------------------------------------------------------------------
// Line breaking, measurement, placement (render-thread safe: bounded loops, stack only)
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

/// UAX #9 rule L2 on one line: from the highest level down to the lowest odd level, reverse
/// every maximal run of glyphs at that level or higher. `order` holds glyph indices and is
/// permuted into visual order (levels travel with the glyphs).
fn reorder(glyphs: &[ShapedGlyph], order: &mut [u16]) {
    let (mut hi, mut lo_odd) = (0u8, u8::MAX);
    for &gi in order.iter() {
        let l = glyphs[gi as usize].level;
        hi = hi.max(l);
        if l & 1 == 1 {
            lo_odd = lo_odd.min(l);
        }
    }
    let mut lvl = hi;
    while lvl >= lo_odd {
        let n = order.len();
        let mut i = 0;
        while i < n {
            if glyphs[order[i] as usize].level >= lvl {
                let s = i;
                while i < n && glyphs[order[i] as usize].level >= lvl {
                    i += 1;
                }
                order[s..i].reverse();
            } else {
                i += 1;
            }
        }
        lvl -= 1; // lo_odd >= 1, so this stops before underflow
    }
}

/// Quad origins (relative to the node's top-left) for every visible glyph, laid out for a
/// node `width` wide, snapped to the physical pixel grid.
pub fn place(s: &Shaped, width: f32, mut emit: impl FnMut(f32, f32, &Slot)) {
    let mut line = 0usize;
    let snap = |v: f32| (v * s.scale).round() / s.scale;
    break_lines(s, s.wrap.then_some(width), |range, lw| {
        let ox = match s.align {
            1 => (width - lw) * 0.5,
            2 => width - lw,
            _ => 0.0,
        }
        .max(0.0);
        let base = line as f32 * s.line_height + s.baseline;

        let mut order = [0u16; MAX_RUN_GLYPHS]; // shaping truncates runs to this size
        let n = range.len().min(MAX_RUN_GLYPHS);
        for k in 0..n {
            order[k] = (range.start + k) as u16;
        }
        if s.bidi {
            reorder(&s.glyphs, &mut order[..n]);
        }

        let mut pen = ox;
        for &gi in &order[..n] {
            let g = &s.glyphs[gi as usize];
            if let Some(slot) = &g.slot {
                emit(snap(pen + g.x_off + slot.left), snap(base - g.y_off + slot.top), slot);
            }
            pen += g.advance;
        }
        line += 1;
    });
}

/// Glyph quads for a whole scene, in node (= paint) order, plus the batches that interleave
/// them with the rects. `rects` is the absolute draw list (parallel to nodes).
pub fn emit_glyphs(texts: &[Option<Arc<Shaped>>], hidden: &[bool], rects: &[Rect], out: &mut GlyphList) {
    out.quads.clear();
    out.batches.clear();
    for (i, t) in texts.iter().enumerate() {
        let Some(sh) = t else { continue };
        if hidden.get(i).copied().unwrap_or(true) {
            continue;
        }
        let Some(r) = rects.get(i) else { continue };
        let start = out.quads.len();
        place(sh, r.w, |gx, gy, slot| {
            if out.quads.len() < MAX_GLYPHS {
                out.quads.push(GlyphInst { rect: [r.x + gx, r.y + gy, slot.w, slot.h], uv: slot.uv, color: sh.color });
            }
        });
        if out.quads.len() > start {
            out.batches.push(Batch { rects_end: i as u32 + 1, glyph_start: start as u32, glyph_end: out.quads.len() as u32 });
        }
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
        self.bidi = self.glyphs.iter().any(|g| g.level > 0);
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

struct FontEntry {
    font: FontRef<'static>,
    face: rustybuzz::Face<'static>,
    upem: f32,
    scale_k: f32, // ab_glyph PxScale per px of em size
}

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

pub struct TextEngine {
    fonts: Vec<FontEntry>, // [0] = primary (metrics), the rest are fallbacks in priority order
    cache: HashMap<(u8, u32, u32), Option<Slot>>, // (font, glyph, physical size * 4) -> slot
    shapes: HashMap<ShapeKey, Arc<Shaped>>,       // runs used by the previous scene
    packer: Packer,
    atlas: Arc<AtlasImage>,
    scale: f32,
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

/// Script-specific fallbacks, tried after `$RENDERD_FALLBACK_FONTS` (colon separated).
const FALLBACK_FONTS: &[&str] = &[
    "/usr/share/fonts/truetype/noto/NotoSansArabic-Regular.ttf",
    "/usr/share/fonts/noto/NotoSansArabic-Regular.ttf",
    "/usr/share/fonts/truetype/noto/NotoSansHebrew-Regular.ttf",
    "/usr/share/fonts/noto/NotoSansHebrew-Regular.ttf",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/truetype/noto/NotoSansSymbols2-Regular.ttf",
    "/usr/share/fonts/truetype/freefont/FreeSans.ttf",
];

fn load_font(path: &str) -> Option<FontEntry> {
    let bytes = std::fs::read(path).ok()?;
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
    info!("text: loaded font {path} (units/em {upem})");
    Some(FontEntry { font, face, upem, scale_k })
}

impl TextEngine {
    /// Loads `$RENDERD_FONT` (or a common system font) as the primary font, then up to
    /// MAX_FONTS-1 fallbacks. None = text nodes measure as 0x0.
    pub fn load() -> Option<TextEngine> {
        let mut primary: Vec<String> = std::env::var("RENDERD_FONT").into_iter().collect();
        primary.extend(DEFAULT_FONTS.iter().map(|s| s.to_string()));
        let mut fonts = Vec::new();
        let mut seen: Vec<String> = Vec::new();
        for p in primary {
            if let Some(f) = load_font(&p) {
                seen.push(p);
                fonts.push(f);
                break;
            }
        }
        if fonts.is_empty() {
            warn!("text: no font found (set RENDERD_FONT=/path/to/font.ttf); text nodes will be empty");
            return None;
        }

        let mut fallbacks: Vec<String> = std::env::var("RENDERD_FALLBACK_FONTS")
            .map(|v| v.split(':').filter(|s| !s.is_empty()).map(str::to_owned).collect())
            .unwrap_or_default();
        fallbacks.extend(FALLBACK_FONTS.iter().map(|s| s.to_string()));
        fallbacks.extend(DEFAULT_FONTS.iter().map(|s| s.to_string()));
        for p in fallbacks {
            if fonts.len() >= MAX_FONTS {
                break;
            }
            if seen.contains(&p) {
                continue;
            }
            if let Some(f) = load_font(&p) {
                seen.push(p);
                fonts.push(f);
            }
        }
        info!("text: {} font(s) loaded", fonts.len());

        Some(TextEngine {
            fonts,
            cache: HashMap::new(),
            shapes: HashMap::new(),
            packer: Packer::default(),
            atlas: Arc::new(AtlasImage { gen: 0, pixels: vec![0; (ATLAS_SIZE * ATLAS_SIZE) as usize] }),
            scale: 1.0,
            full: false,
            touched: false,
        })
    }

    pub fn atlas(&self) -> Arc<AtlasImage> {
        self.atlas.clone()
    }

    /// Shape every text node; result is parallel to the snapshot's nodes. `scale` is the
    /// window scale factor: glyphs are rasterized at `size * scale`. A scale change or a
    /// full atlas clears the atlas (and the shape cache); a full atlas reshapes once more.
    pub fn shape_scene(&mut self, snap: &SceneSnapshot, idx: &SceneIndex, scale: f32) -> Vec<Option<Arc<Shaped>>> {
        let scale = if scale.is_finite() { scale.clamp(0.5, 4.0) } else { 1.0 };
        if (scale - self.scale).abs() > 1e-3 {
            self.scale = scale;
            self.reset_atlas();
        }
        let texts = snap.texts();
        for attempt in 0..2 {
            self.full = false;
            self.touched = false;
            let mut next: HashMap<ShapeKey, Arc<Shaped>> = HashMap::new();
            let mut out: Vec<Option<Arc<Shaped>>> = vec![None; idx.n];
            for (i, ti) in idx.text_of.iter().enumerate() {
                let Some(ti) = ti else { continue };
                let wt = &texts[*ti];
                let key = ShapeKey::of(wt);
                let hit = self.shapes.get(&key).cloned();
                let sh = match hit {
                    Some(s) => s,
                    None => {
                        let was_full = std::mem::replace(&mut self.full, false);
                        let s = Arc::new(self.shape(wt));
                        let incomplete = self.full; // some glyph did not fit the atlas
                        self.full |= was_full;
                        if incomplete {
                            out[i] = Some(s); // used now, but never cached
                            continue;
                        }
                        s
                    }
                };
                out[i] = Some(sh.clone());
                next.insert(key, sh); // only runs used by this scene survive
            }
            self.shapes = next;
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
        self.shapes.clear(); // cached runs refer to atlas slots
        self.packer = Packer::default();
        let img = Arc::make_mut(&mut self.atlas);
        img.pixels.fill(0);
        img.gen += 1;
    }

    /// Font for `ch`: stay in the current font if it covers the char, else the first font
    /// that does, else the primary font (its .notdef box). Whitespace never starts a new run.
    fn pick_font(&self, ch: char, cur: Option<usize>) -> usize {
        if ch.is_whitespace() || ch.is_control() {
            return cur.unwrap_or(0);
        }
        let covers = |f: &FontEntry| f.font.glyph_id(ch).0 != 0;
        if let Some(c) = cur {
            if covers(&self.fonts[c]) {
                return c;
            }
        }
        self.fonts.iter().position(|f| covers(f)).unwrap_or(0)
    }

    fn shape(&mut self, wt: &WireText) -> Shaped {
        let text = wt.text();
        let size = if wt.font_size.is_finite() { wt.font_size.clamp(4.0, 200.0) } else { 14.0 };
        let phys = size * self.scale;

        // 1. runs: maximal stretches with one bidi level and one font
        let info = BidiInfo::new(text, None);
        let mut runs: Vec<(Range<usize>, u8, usize)> = Vec::new();
        let mut cur: Option<(usize, u8, usize)> = None;
        for (bi, ch) in text.char_indices() {
            let level = info.levels.get(bi).map_or(0, |l| l.number());
            let font = self.pick_font(ch, cur.map(|c| c.2));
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
            let k = size / self.fonts[fi].upem;

            let mut buf = rustybuzz::UnicodeBuffer::new();
            buf.push_str(run_text);
            buf.guess_segment_properties(); // script + language
            buf.set_direction(if rtl { rustybuzz::Direction::RightToLeft } else { rustybuzz::Direction::LeftToRight });
            let out = rustybuzz::shape(&self.fonts[fi].face, &[], buf);

            let first = glyphs.len();
            for (inf, pos) in out.glyph_infos().iter().zip(out.glyph_positions()) {
                let ch = run_text.get(inf.cluster as usize..).and_then(|s| s.chars().next());
                let kind = match ch {
                    Some('\n') => GlyphKind::Newline,
                    Some(c) if c.is_whitespace() => GlyphKind::Space,
                    _ => GlyphKind::Normal,
                };
                let slot = if kind == GlyphKind::Normal { self.slot_for(fi, inf.glyph_id, phys) } else { None };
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
        let k0 = size / self.fonts[0].upem;
        let f0 = &self.fonts[0].font;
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

    fn slot_for(&mut self, fi: usize, gid: u32, phys: f32) -> Option<Slot> {
        let key = (fi as u8, gid, (phys * 4.0).round() as u32);
        if let Some(s) = self.cache.get(&key) {
            return *s;
        }
        match self.rasterize(fi, gid, phys) {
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

    fn rasterize(&mut self, fi: usize, gid: u32, phys: f32) -> Result<Option<Slot>, ()> {
        if gid > u16::MAX as u32 {
            return Ok(None);
        }
        let fe = &self.fonts[fi];
        let scale = PxScale::from(phys * fe.scale_k);
        let glyph = GlyphId(gid as u16).with_scale_and_position(scale, point(0.0, 0.0));
        let Some(og) = fe.font.outline_glyph(glyph) else { return Ok(None) }; // e.g. blank glyphs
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
        let inv = 1.0 / self.scale; // bitmap is physical px, the slot is logical
        Ok(Some(Slot {
            uv: [ax as f32 / s, ay as f32 / s, (ax + w) as f32 / s, (ay + h) as f32 / s],
            w: w as f32 * inv,
            h: h as f32 * inv,
            left: b.min.x * inv,
            top: b.min.y * inv,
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
                level: 0,
                slot: None,
            })
            .collect();
        Shaped {
            glyphs,
            line_height: 20.0,
            baseline: 15.0,
            max_line_width: 0.0,
            min_word_width: 0.0,
            wrap,
            align: 0,
            color: [1.0; 4],
            scale: 1.0,
            bidi: false,
        }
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
        assert_eq!(lines(&s, Some(w)).len(), 2);
    }

    #[test]
    fn rtl_runs_are_reversed_visually() {
        // logical "ab" (LTR) + "cd" (RTL): visual order is a b d c
        let mut s = mono("abcd", 10.0, false);
        s.glyphs[2].level = 1;
        s.glyphs[3].level = 1;
        let mut order = [0u16, 1, 2, 3];
        reorder(&s.glyphs, &mut order);
        assert_eq!(order, [0, 1, 3, 2]);

        // all-RTL line is fully reversed; nested level 2 (LTR inside RTL) is restored
        let mut s = mono("abcd", 10.0, false);
        for (g, l) in s.glyphs.iter_mut().zip([1u8, 2, 2, 1]) {
            g.level = l;
        }
        let mut order = [0u16, 1, 2, 3];
        reorder(&s.glyphs, &mut order);
        assert_eq!(order, [3, 1, 2, 0]);
    }
}