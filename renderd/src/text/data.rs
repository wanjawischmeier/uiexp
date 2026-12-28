use super::*;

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
    pub clip: [f32; 4], // min x, min y, max x, max y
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
    pub epoch: u64,      // bumped when the atlas is cleared: earlier UVs are invalid
    pub rev: u64,        // bumped on every change; 0 = nothing to upload
    pub pixels: Vec<u8>, // ATLAS_SIZE^2, R8; empty when there is no font
}
impl AtlasImage {
    pub fn empty() -> AtlasImage {
        AtlasImage { epoch: 0, rev: 0, pixels: Vec::new() }
    }
}

