use crate::program::NodeId;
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

pub const NODE_KIND_TEXT: u8 = 1; // leaf; content lives in SceneSnapshot::texts (keyed by node id)

// other kinds (input, surface) stay reserved: rejected
pub const FLAG_HIT: u32 = 1; // node takes part in hit-testing

pub const DIR_ROW: u8 = 0;

pub const DIR_COLUMN: u8 = 1;

// Fallback when a full relayout of a node's contents does not fit the island budget.
// The daemon makes nodes live as far as the caps allow; unknown values act as INTERIOR.
pub const FREEZE_INTERIOR: u8 = 0; // default: contents frozen, the box still flexes

pub const FREEZE_SIZES: u8 = 1; // children become fixed boxes, their positions still reflow

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct WireNode {
    pub id: NodeId,     // app-assigned, unique, stable across commits
    pub parent: NodeId, // NO_NODE for the single root; array order = sibling order
    pub flags: u32,
    pub kind: u8,
    pub direction: u8,   // DIR_*
    pub wrap: u8,        // 0 nowrap, 1 wrap
    pub align_items: u8, // 0 stretch, 1 start, 2 center, 3 end
    pub justify: u8,     // 0 start, 1 center, 2 end, 3 space-between
    pub visible: u8,
    pub freeze: u8, // FREEZE_*; unknown values behave like FREEZE_INTERIOR
    pub _pad: u8,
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
}

impl WireNode {
    pub fn new(id: NodeId, parent: NodeId) -> WireNode {
        WireNode {
            id,
            parent,
            flags: 0,
            kind: NODE_KIND_BOX,
            direction: DIR_ROW,
            wrap: 0,
            align_items: 0,
            justify: 0,
            visible: 1,
            freeze: FREEZE_INTERIOR,
            _pad: 0,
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
        }
    }
}
