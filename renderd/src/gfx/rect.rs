use bytemuck::{Pod, Zeroable};

/// Instance capacity for client content: one rect per node.
pub const MAX_RECTS: usize = proto::caps::MAX_NODES;

/// A filled rectangle in logical pixels, colour is non-premultiplied sRGB-as-authored RGBA.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub color: [f32; 4],
    pub radius: f32,
    pub border_width: f32,
    pub border_color: [f32; 4],
}

const _: () = assert!(std::mem::size_of::<Rect>() == 56);
