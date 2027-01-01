use crate::program::{NodeId, WireProgram};
use bytemuck::{Pod, Zeroable};

pub const TRIGGER_DRAG: u8 = 0;
pub const TRIGGER_CLICK: u8 = 1; // the move phase runs while the button is held
pub const TRIGGER_KEY: u8 = 2;
pub const TRIGGER_HOVER: u8 = 3; // active while the pointer is over the node

/// The behaviour covers the node's children: the one under the pointer is `pressed`.
pub const BEHAVIOR_DELEGATED: u8 = 1;
/// A drag that moves a child of an app-placed container: renderd tells the app where it is
/// (see `Drag`), and the app places the children.
pub const BEHAVIOR_INTENTS: u8 = 2;

/// Recorded by the SDK and sent with a commit.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct WireBehavior {
    pub id: u32,
    pub node: NodeId, // where the behaviour listens
    pub trigger: u8,  // TRIGGER_*
    pub button: u8,   // 0 left, 1 right, 2 middle
    pub flags: u8,    // BEHAVIOR_*
    pub _pad: u8,
    pub slop_px: f32, // pointer movement before a drag starts
    pub key: u32,     // TRIGGER_KEY: the character
    /// BEHAVIOR_INTENTS: how long a dropped card waits for the app's ack. 0: for as long
    /// as it takes.
    pub drop_timeout_ms: u32,
    pub program: WireProgram,
}

impl WireBehavior {
    pub fn new(id: u32, node: NodeId, trigger: u8, program: WireProgram) -> WireBehavior {
        let mut b: WireBehavior = Zeroable::zeroed();
        b.id = id;
        b.node = node;
        b.trigger = trigger;
        b.program = program;
        b
    }
}
