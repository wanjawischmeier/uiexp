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
    Place { node: NodeId, rect: [f32; 4] }, // x, y, w, h: see `WireNode::place`
    /// The `Place` patches of this commit answer this drag. renderd ignores them if a newer
    /// drag has started and the commit acks nothing new, so they should hold every rect that
    /// drag may have changed.
    Answer { gesture: u64, seq: u64 },
    /// What the title bar of the window says. Only the words count, not their looks.
    SetTitle(Box<WireText>),
}

#[derive(Clone, Debug)]
pub struct Commit {
    pub seq: u64,
    pub ack_seq: u64,
    pub patches: Vec<Patch>,
}
