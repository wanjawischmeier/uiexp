use crate::program::NodeId;
use super::{WireBehavior, WireNode, WireText};

/// One change to the retained scene. See `codec.rs` for the wire encoding.
#[derive(Clone, Debug)]
pub enum Patch {
    Insert { node: WireNode, before: Option<NodeId>, text: Option<WireText> },
    Remove { node: NodeId },
    Move { node: NodeId, parent: NodeId, before: Option<NodeId> },
    SetNode { node: WireNode },
    SetText { node: NodeId, text: Option<WireText> },
    SetBehavior(Box<WireBehavior>), // adds, or replaces the one with the same id
    RemoveBehavior { id: u32 },     // unknown ids are ignored
}

#[derive(Clone, Debug)]
pub struct Commit {
    pub seq: u64,
    pub ack_seq: u64,
    pub patches: Vec<Patch>,
}
