use crate::{caps::MAX_TEXT_BYTES, program::NodeId};
use bytemuck::{Pod, Zeroable};

pub const TEXT_WRAP: u32 = 1;

pub const TEXT_ALIGN_SHIFT: u32 = 1;

pub const TEXT_ALIGN_MASK: u32 = 3 << TEXT_ALIGN_SHIFT; // 0 left, 1 center, 2 right

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct WireText {
    pub node: NodeId,
    pub font_size: f32, // logical px (em size)
    pub len: u32,       // bytes used in `bytes`
    pub flags: u32,     // TEXT_WRAP | align
    pub color: [f32; 4],
    pub bytes: [u8; MAX_TEXT_BYTES],
}

impl WireText {
    /// Returns the entry and whether `text` had to be cut to fit.
    pub fn new(node: NodeId, text: &str, font_size: f32) -> (WireText, bool) {
        let mut t: WireText = Zeroable::zeroed();
        t.node = node;
        t.font_size = font_size;
        t.color = [1.0; 4];
        let mut end = text.len().min(MAX_TEXT_BYTES);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        t.bytes[..end].copy_from_slice(&text.as_bytes()[..end]);
        t.len = end as u32;
        (t, end < text.len())
    }
    pub fn text(&self) -> &str {
        let n = (self.len as usize).min(MAX_TEXT_BYTES);
        std::str::from_utf8(&self.bytes[..n]).unwrap_or("")
    }
}
