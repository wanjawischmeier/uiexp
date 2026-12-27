use crate::program::{NodeId, WireProgram};
use bytemuck::{Pod, Zeroable};

pub const END_KEEP: u8 = 0;

pub const END_REVERT: u8 = 1;

pub const KEY_NONE: u8 = 0;

pub const KEY_ESCAPE: u8 = 1;

pub const TRIGGER_DRAG: u8 = 0;

pub const TRIGGER_CLICK: u8 = 1;

pub const TRIGGER_PRESS: u8 = 2; // runs once on pointer-down, like a click with no wait for release

/// Recorded by the SDK. Not part of commits until the new program model lands.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct WireBehavior {
    pub id: u32,
    pub trigger_node: NodeId, // pointer-down on this node starts the gesture
    pub button: u8,           // 0 left, 1 right, 2 middle
    pub on_end: u8,           // END_*
    pub cancel_key: u8,       // KEY_*
    pub trigger_kind: u8,     // TRIGGER_*
    pub slop_px: f32,
    pub program: WireProgram,
}

impl WireBehavior {
    pub fn new(id: u32, trigger_node: NodeId, program: WireProgram) -> WireBehavior {
        let mut b: WireBehavior = Zeroable::zeroed();
        b.id = id;
        b.trigger_node = trigger_node;
        b.program = program;
        b
    }
}
