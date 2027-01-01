use crate::{caps::MAX_SIZE, program::NodeId};
use bytemuck::{Pod, Zeroable};

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct Len {
    pub kind: u32, // 0 auto, 1 px, 2 percent (0..1)
    pub value: f32,
}

impl Len {
    pub const AUTO: Len = Len { kind: 0, value: 0.0 };
    pub fn px(v: f32) -> Len {
        Len { kind: 1, value: v }
    }
    pub fn percent(v: f32) -> Len {
        Len { kind: 2, value: v }
    }
}

pub const NODE_KIND_BOX: u8 = 0;

pub const NODE_KIND_TEXT: u8 = 1; // leaf; its content is the node's WireText

// other kinds (input, surface) stay reserved: rejected
pub const FLAG_HIT: u32 = 1; // node takes part in hit-testing

// The node is its region's skeleton: a direct child, made of scaffold containers and empty
// boxes, drawn instead of the content while there is none for the region's box.
pub const FLAG_SKELETON: u32 = 2;

// The node and its subtree are a template: never laid out or drawn, only copied.
pub const FLAG_TEMPLATE: u32 = 4;

// The node's children approach new positions instead of jumping there.
pub const FLAG_EASE: u32 = 8;

// What a region shows when its box changed and no layout for it exists yet.
pub const FALLBACK_AUTO: u8 = 0; // the skeleton if there is one, else the old content, clipped
pub const FALLBACK_CLIP_OLD: u8 = 1;
pub const FALLBACK_BLANK: u8 = 2;

pub const DIR_ROW: u8 = 0;

pub const DIR_COLUMN: u8 = 1;

// Who places a node's children. Scaffold containers are solved by the render thread and may
// only sit at the root or inside another scaffold container. A FLEX node in that position
// (or at the root) is a region: the layout worker fills the box the scaffold gives it.
pub const LAYOUT_FLEX: u8 = 0;
pub const LAYOUT_ROW: u8 = 1;
pub const LAYOUT_COLUMN: u8 = 2;
pub const LAYOUT_GRID: u8 = 3; // uniform cells
pub const LAYOUT_STACK: u8 = 4; // every child gets the whole box, minus its inset
// The app gives every child its rect. Such a node is always a region, and no scaffold: each
// child's content is flex-laid-out inside its rect.
pub const LAYOUT_PLACED: u8 = 5;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct WireNode {
    pub id: NodeId,     // app-assigned, unique, stable across commits
    pub parent: NodeId, // NO_NODE for the single root; array order = sibling order
    pub flags: u32,
    pub tag: u32, // names a kind of container for `container_at`; 0 is none
    pub kind: u8,
    pub direction: u8,   // DIR_*
    pub wrap: u8,        // 0 nowrap, 1 wrap
    pub align_items: u8, // 0 stretch, 1 start, 2 center, 3 end
    pub justify: u8,     // 0 start, 1 center, 2 end, 3 space-between
    pub visible: u8, // hidden nodes keep their space
    pub layout: u8,  // LAYOUT_*
    pub fallback: u8, // FALLBACK_*, regions only
    pub width: Len,
    pub height: Len,
    pub min_width: Len,
    pub max_width: Len,
    pub flex_basis: Len,
    pub flex_grow: f32,
    pub flex_shrink: f32,
    pub gap: f32,
    pub padding: [f32; 4], // l, t, r, b
    pub color: [f32; 4],   // fill; alpha 0 = nothing drawn
    pub radius: f32,
    pub border_width: f32,
    pub border_color: [f32; 4],
    // Size along a scaffold row/column: weight 0 means exactly min_size, otherwise the node
    // takes a share of the free space, within min_size..=max_size.
    pub weight: f32,
    pub min_size: f32,
    pub max_size: f32,
    // LAYOUT_GRID containers only
    pub cell_min_width: f32,
    pub cell_height: f32,
    pub inset: [f32; 4], // l, t, r, b inside a scaffold stack
    // x, y, w, h of a child of an app-placed node, relative to its parent's top-left corner.
    // Padding and the flex sizes don't apply to it.
    pub place: [f32; 4],
}

impl WireNode {
    pub fn is_scaffold(&self) -> bool {
        matches!(self.layout, LAYOUT_ROW | LAYOUT_COLUMN | LAYOUT_GRID | LAYOUT_STACK)
    }

    pub fn new(id: NodeId, parent: NodeId) -> WireNode {
        WireNode {
            id,
            parent,
            flags: 0,
            tag: 0,
            kind: NODE_KIND_BOX,
            direction: DIR_ROW,
            wrap: 0,
            align_items: 0,
            justify: 0,
            visible: 1,
            layout: LAYOUT_FLEX,
            fallback: FALLBACK_AUTO,
            width: Len::AUTO,
            height: Len::AUTO,
            min_width: Len::AUTO,
            max_width: Len::AUTO,
            flex_basis: Len::AUTO,
            flex_grow: 0.0,
            flex_shrink: 1.0,
            gap: 0.0,
            padding: [0.0; 4],
            color: [0.0; 4],
            radius: 0.0,
            border_width: 0.0,
            border_color: [0.0; 4],
            weight: 1.0,
            min_size: 0.0,
            max_size: MAX_SIZE,
            cell_min_width: 0.0,
            cell_height: 0.0,
            inset: [0.0; 4],
            place: [0.0; 4],
        }
    }
}
