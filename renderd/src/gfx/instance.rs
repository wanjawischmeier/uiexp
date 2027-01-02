//! What the GPU reads, as in quad.wgsl: one instance per rect or glyph, drawn in order, and
//! the position table. Moving or clipping something only takes another entry.

use super::rect::{Rect, MAX_RECTS, NO_CLIP};
use crate::text::{Glyph, MAX_GLYPHS};
use bytemuck::{Pod, Zeroable};

/// Most instances of a window.
pub const MAX_QUADS: usize = MAX_RECTS + MAX_GLYPHS;
/// The position table of a window: first the slots, of which the first is for the window itself
/// and each other for a region's content or for a node drawn away from its place in it. Then the
/// entries of the boxes, which are all new in every composed frame.
pub const MAX_SLOTS: usize = 1 + MAX_RECTS;
pub const MAX_ENTRIES: usize = MAX_SLOTS + MAX_RECTS;

const ENTRY_BITS: u32 = 20;
const GLYPH: u32 = 1 << 31; // the bits in between are the atlas layer
const _: () = assert!(MAX_ENTRIES < 1 << ENTRY_BITS);

/// An entry of the position table. The first one of a table is on the surface. It applies to
/// all others, which are relative to the window.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct Entry {
    pub clip: [f32; 4],   // min x, min y, max x, max y
    pub offset: [f32; 2], // logical px; on physical pixels, or text blurs
    pad: [f32; 2],
}

impl Entry {
    pub const FIXED: Entry = Entry::new([0.0; 2], NO_CLIP);

    pub const fn new(offset: [f32; 2], clip: [f32; 4]) -> Entry {
        Entry { clip, offset, pad: [0.0; 2] }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct Instance {
    pub rect: [f32; 4], // x y w h, logical px, before the entry's offset
    pub color: [u8; 4],
    extra: [u32; 2], // rects: border colour, then radius and border width; glyphs: atlas corners
    refs: u32,       // entry in the window's table, atlas layer, GLYPH
}

const _: () = assert!(std::mem::size_of::<Instance>() == 32 && std::mem::size_of::<Entry>() == 32);

pub fn rgba8(color: [f32; 4]) -> [u8; 4] {
    color.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8) // NaN becomes 0
}

fn halves(low: u16, high: u16) -> u32 {
    low as u32 | (high as u32) << 16
}

impl Instance {
    /// Draws nothing, but takes its place.
    pub const EMPTY: Instance = Instance { rect: [0.0; 4], color: [0; 4], extra: [0; 2], refs: 0 };

    /// The rect's own clip is not used.
    pub fn rect(r: &Rect, entry: usize) -> Instance {
        let sixteenths = |px: f32| (px * 16.0).round() as u16; // saturates, NaN becomes 0
        Instance {
            rect: [r.x, r.y, r.w, r.h],
            color: rgba8(r.color),
            extra: [
                u32::from_le_bytes(rgba8(r.border_color)),
                halves(sixteenths(r.radius), sixteenths(r.border_width)),
            ],
            refs: entry as u32,
        }
    }

    pub fn glyph(g: &Glyph, color: [u8; 4], entry: usize) -> Instance {
        let [x0, y0, x1, y1] = g.uv;
        Instance {
            rect: g.rect,
            color,
            extra: [halves(x0, y0), halves(x1, y1)],
            refs: entry as u32 | (g.layer as u32) << ENTRY_BITS | GLYPH,
        }
    }

    pub fn entry(&self) -> usize {
        (self.refs & ((1 << ENTRY_BITS) - 1)) as usize
    }

    /// Refer to the entry that comes `by` later.
    pub fn shift_entry(&mut self, by: usize) {
        self.refs += by as u32;
    }

    #[cfg(test)]
    pub fn is_glyph(&self) -> bool {
        self.refs & GLYPH != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instances_are_packed_as_the_shader_reads_them() {
        let color = [1.0, 0.5, -1.0, f32::NAN];
        let rect = Rect { radius: 2.5, border_width: 1.0, color, border_color: [0.0, 0.0, 1.0, 1.0], ..Rect::default() };
        let r = Instance::rect(&rect, 7);
        assert_eq!((r.color, r.extra), ([255, 128, 0, 0], [0xffff_0000, 16 << 16 | 40]));
        assert_eq!((r.entry(), r.is_glyph()), (7, false));

        let g = Instance::glyph(&Glyph { rect: [0.0; 4], uv: [1, 2, 3, 4], layer: 5 }, [0; 4], 7);
        assert_eq!(g.extra, [2 << 16 | 1, 4 << 16 | 3]);
        assert_eq!((g.entry(), g.is_glyph(), g.refs >> ENTRY_BITS & 0x7ff), (7, true, 5));
    }

    #[test]
    fn the_shader_is_valid() {
        use wgpu::naga::{front::wgsl, valid};
        let module = wgsl::parse_str(super::super::SHADER).unwrap();
        valid::Validator::new(valid::ValidationFlags::all(), valid::Capabilities::empty()).validate(&module).unwrap();
    }
}
