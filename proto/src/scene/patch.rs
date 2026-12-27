use crate::program::NodeId;
use super::{WireNode, WireText, WireVar};

/// In-process patch representation. The commit-ring encoding comes later.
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
