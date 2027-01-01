use super::TextAlign;
use proto::program::NodeId;
use proto::scene::{Len, WireNode, WireText, LAYOUT_COLUMN, LAYOUT_GRID, LAYOUT_PLACED, LAYOUT_ROW, LAYOUT_STACK,
    NODE_KIND_TEXT, TEXT_ALIGN_MASK, TEXT_ALIGN_SHIFT, TEXT_WRAP};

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
    // Scaffold containers are placed by the render thread, in the same frame as the change.
    // They may only sit at the root or inside another scaffold container. Any other node in
    // that position is a region, laid out by the worker inside the box it is given.

    /// Children side by side, sized by `fixed`, `fill` and `limits`.
    pub fn scaffold_row(mut self) -> Self {
        self.0.layout = LAYOUT_ROW;
        self
    }
    /// Children on top of each other, sized by `fixed`, `fill` and `limits`.
    pub fn scaffold_column(mut self) -> Self {
        self.0.layout = LAYOUT_COLUMN;
        self
    }
    /// Uniform cells: as many columns of at least `min_cell_width` as fit.
    pub fn grid(mut self, min_cell_width: f32, cell_height: f32) -> Self {
        self.0.layout = LAYOUT_GRID;
        self.0.cell_min_width = min_cell_width;
        self.0.cell_height = cell_height;
        self
    }
    /// Every child gets the whole box, minus its `inset`. Later children paint on top.
    pub fn stack(mut self) -> Self {
        self.0.layout = LAYOUT_STACK;
        self
    }
    /// The app gives every child its rect, with `place` or `Patches::place`. Only where a
    /// region can be: at the root or inside a scaffold container.
    pub fn app_placed(mut self) -> Self {
        self.0.layout = LAYOUT_PLACED;
        self
    }
    /// The rect inside an app-placed parent, relative to its top-left corner.
    pub fn place(mut self, x: f32, y: f32, w: f32, h: f32) -> Self {
        self.0.place = [x, y, w, h];
        self
    }
    /// Exactly `size` px along the parent scaffold row or column.
    pub fn fixed(mut self, size: f32) -> Self {
        self.0.weight = 0.0;
        self.0.min_size = size;
        self.0.max_size = size;
        self
    }
    /// A share of the free space along the parent scaffold row or column (default 1).
    pub fn fill(mut self, weight: f32) -> Self {
        self.0.weight = weight;
        self
    }
    /// Bounds for `fill`.
    pub fn limits(mut self, min: f32, max: f32) -> Self {
        self.0.min_size = min;
        self.0.max_size = max;
        self
    }
    /// Names a kind of container, for `container_at`. 0 is none.
    pub fn tag(mut self, tag: u32) -> Self {
        self.0.tag = tag;
        self
    }
    /// Distance from the edges of a scaffold stack.
    pub fn inset(mut self, px: f32) -> Self {
        self.0.inset = [px; 4];
        self
    }
    /// Mark as the skeleton of the parent region: scaffold containers and empty boxes only.
    pub fn skeleton(mut self) -> Self {
        self.0.flags |= proto::scene::FLAG_SKELETON;
        self
    }
    /// For regions: after a box change, keep the old content (clipped) until the new one is
    /// ready, even if there is a skeleton.
    pub fn fallback_clip_old(mut self) -> Self {
        self.0.fallback = proto::scene::FALLBACK_CLIP_OLD;
        self
    }
    /// For regions: after a box change, show only the background until the content is ready.
    pub fn fallback_blank(mut self) -> Self {
        self.0.fallback = proto::scene::FALLBACK_BLANK;
        self
    }
    /// Make this subtree a template: never shown, only copied by `instantiate`.
    pub fn template(mut self) -> Self {
        self.0.flags |= proto::scene::FLAG_TEMPLATE;
        self
    }
    /// Children glide to new positions instead of jumping there.
    pub fn ease(mut self) -> Self {
        self.0.flags |= proto::scene::FLAG_EASE;
        self
    }
    /// Make the node take part in hit-testing.
    pub fn hit(mut self) -> Self {
        self.0.flags |= proto::scene::FLAG_HIT;
        self
    }
}

