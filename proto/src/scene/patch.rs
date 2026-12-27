use crate::program::NodeId;
use super::{WireNode, WireText};
use bytemuck::{Pod, Zeroable};

/// A renderd-visible state variable with the app's value.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct WireVar {
    pub id: u32,
    pub value: f32,
}

/// One change to the retained scene. See `codec.rs` for the wire encoding.
#[derive(Clone, Copy, Debug)]
pub enum Patch {
    Insert { node: WireNode, before: Option<NodeId>, text: Option<WireText> },
    Remove { node: NodeId },
    Move { node: NodeId, parent: NodeId, before: Option<NodeId> },
    SetNode { node: WireNode },
    SetText { node: NodeId, text: Option<WireText> },
    SetVar(WireVar),
}

#[derive(Clone, Debug)]
pub struct Commit {
    pub seq: u64,
    pub ack_seq: u64,
    pub patches: Vec<Patch>,
}
