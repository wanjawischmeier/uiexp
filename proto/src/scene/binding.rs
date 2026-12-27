use crate::program::NodeId;
use bytemuck::{Pod, Zeroable};

pub const BIND_FILL: u8 = 0; // rgba from then_v / else_v

pub const BIND_BORDER: u8 = 1; // rgba

pub const BIND_BORDER_WIDTH: u8 = 2; // [0]

pub const BIND_RADIUS: u8 = 3; // [0]

pub const CMP_EQ: u8 = 0;

pub const CMP_NE: u8 = 1;

pub const CMP_LT: u8 = 2;

pub const CMP_GT: u8 = 3;

/// A daemon-visible state variable. The app's value is authoritative once it acknowledges
/// the last end event that wrote the variable (same sticky rules as property overrides).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct WireVar {
    pub id: u32,
    pub value: f32,
}

/// `node.target = if var <cmp> rhs { then_v } else { else_v }`, evaluated on the daemon
/// whenever the draw list is built. No expressions, no loops: one compare per binding.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct WireBinding {
    pub node: NodeId,
    pub var: u32,
    pub rhs: f32,
    pub target: u8,
    pub cmp: u8,
    pub _pad: [u8; 2],
    pub then_v: [f32; 4],
    pub else_v: [f32; 4],
}
