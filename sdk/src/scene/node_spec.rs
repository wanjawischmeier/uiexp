use super::{Freeze, TextAlign};
use proto::program::NodeId;
use proto::scene::{Len, WireNode, WireText, NODE_KIND_TEXT, TEXT_ALIGN_MASK, TEXT_ALIGN_SHIFT, TEXT_WRAP};

#[derive(Clone, Copy, Debug)]
pub enum AlignItems {
    Stretch = 0,
    Start = 1,
    Center = 2,
    End = 3,
}

#[derive(Clone, Copy, Debug)]
pub enum Justify {
    Start = 0,
    Center = 1,
    End = 2,
    SpaceBetween = 3,
}

pub struct NodeSpec(pub(crate) WireNode, pub(crate) Option<WireText>, pub(crate) bool /* text was too long */);

impl NodeSpec {
    pub fn new(id: NodeId, parent: NodeId) -> NodeSpec {
        NodeSpec(WireNode::new(id, parent), None, false)
    }
    /// A leaf text node. Sized by its content unless width/height are set. Wraps only
    /// after `.wrap_text()`. `font_size` is t  he em size in logical px. `.color()` is the
    /// node's background; use `.text_color()` for the glyphs.
    pub fn text(id: NodeId, parent: NodeId, text: &str, font_size: f32) -> NodeSpec {
        let mut n = WireNode::new(id, parent);
        n.kind = NODE_KIND_TEXT;
        let (t, cut) = WireText::new(id, text, font_size);
        NodeSpec(n, Some(t), cut)
    }
    pub fn text_color(mut self, rgba: [f32; 4]) -> Self {
        if let Some(t) = &mut self.1 {
            t.color = rgba;
        }
        self
    }
    pub fn wrap_text(mut self) -> Self {
        if let Some(t) = &mut self.1 {
            t.flags |= TEXT_WRAP;
        }
        self
    }
    pub fn text_align(mut self, a: TextAlign) -> Self {
        if let Some(t) = &mut self.1 {
            t.flags = (t.flags & !TEXT_ALIGN_MASK) | ((a as u32) << TEXT_ALIGN_SHIFT);
        }
        self
    }
    pub fn width(mut self, w: Len) -> Self {
        self.0.width = w;
        self
    }
    pub fn height(mut self, h: Len) -> Self {
        self.0.height = h;
        self
    }
    pub fn min_width(mut self, w: Len) -> Self {
        self.0.min_width = w;
        self
    }
    pub fn max_width(mut self, w: Len) -> Self {
        self.0.max_width = w;
        self
    }
    pub fn size(self, w: Len, h: Len) -> Self {
        self.width(w).height(h)
    }
    pub fn basis(mut self, b: Len) -> Self {
        self.0.flex_basis = b;
        self
    }
    pub fn grow(mut self, g: f32) -> Self {
        self.0.flex_grow = g;
        self
    }
    pub fn shrink(mut self, s: f32) -> Self {
        self.0.flex_shrink = s;
        self
    }
    pub fn row(mut self) -> Self {
        self.0.direction = proto::scene::DIR_ROW;
        self
    }
    pub fn column(mut self) -> Self {
        self.0.direction = proto::scene::DIR_COLUMN;
        self
    }
    pub fn wrap(mut self) -> Self {
        self.0.wrap = 1;
        self
    }
    pub fn gap(mut self, g: f32) -> Self {
        self.0.gap = g;
        self
    }
    pub fn padding(mut self, p: f32) -> Self {
        self.0.padding = [p; 4];
        self
    }
    pub fn align_items(mut self, a: AlignItems) -> Self {
        self.0.align_items = a as u8;
        self
    }
    pub fn justify(mut self, j: Justify) -> Self {
        self.0.justify = j as u8;
        self
    }
    pub fn color(mut self, rgba: [f32; 4]) -> Self {
        self.0.color = rgba;
        self
    }
    /// Round the rectangle's corners by this many logical pixels.
    pub fn radius(mut self, radius: f32) -> Self {
        self.0.radius = radius.max(0.0);
        self
    }
    /// Draw a solid border inside the rectangle.
    pub fn border(mut self, width: f32, rgba: [f32; 4]) -> Self {
        self.0.border_width = width.max(0.0);
        self.0.border_color = rgba;
        self
    }
    pub fn visible(mut self, visible: bool) -> Self {
        self.0.visible = u8::from(visible);
        self
    }
    pub fn freeze(mut self, f: Freeze) -> Self {
        self.0.freeze = f as u8;
        self
    }
    /// Make the node take part in hit-testing.
    pub fn hit(mut self) -> Self {
        self.0.flags |= proto::scene::FLAG_HIT;
        self
    }
}

