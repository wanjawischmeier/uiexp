use bytemuck::{Pod, Zeroable};

/// Instance capacity for client content: one rect per node, and a barrier per region.
pub const MAX_RECTS: usize = proto::caps::MAX_NODES + proto::caps::MAX_REGIONS;

/// Clip bounds (min x, min y, max x, max y) that cut nothing off.
pub const NO_CLIP: [f32; 4] = [-1.0e9, -1.0e9, 1.0e9, 1.0e9];

/// A filled rectangle in logical pixels, colour is non-premultiplied sRGB-as-authored RGBA.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub color: [f32; 4],
    pub radius: f32,
    pub border_width: f32,
    pub border_color: [f32; 4],
    pub clip: [f32; 4],
}

impl Default for Rect {
    fn default() -> Rect {
        Rect {
            x: 0.0,
            y: 0.0,
            w: 0.0,
            h: 0.0,
            color: [0.0; 4],
            radius: 0.0,
            border_width: 0.0,
            border_color: [0.0; 4],
            clip: NO_CLIP,
        }
    }
}

const _: () = assert!(std::mem::size_of::<Rect>() == 72);
