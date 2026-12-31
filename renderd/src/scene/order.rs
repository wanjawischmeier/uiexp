//! Order previews: how a behaviour shows nodes moved, swapped or removed before the app has
//! done it. They change what the scaffold solve and the layout worker read as children.

use super::{Handle, SceneVersion};
use proto::{
    caps::MAX_DEPTH,
    program::{NodeId, Side, NO_NODE},
    scene::NODE_KIND_BOX,
};
use std::borrow::Cow;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Reorder {
    Move { node: Handle, anchor: Handle, side: Side }, // `Side::End`: into `anchor`
    Swap { a: Handle, b: Handle },
    Remove { node: Handle },
}

impl SceneVersion {
    /// The container a move to this side of `anchor` goes into.
    fn container(&self, anchor: NodeId, side: Side) -> Option<NodeId> {
        match side {
            Side::End => Some(anchor),
            _ => self.node(anchor).map(|n| n.parent).filter(|&p| p != NO_NODE),
        }
    }

    /// The children of `parent` with the previews applied, oldest first. Templates are left
    /// out: nothing that reads this lays them out or counts them as siblings.
    pub fn children_with<'a>(&'a self, parent: NodeId, reorders: &[Reorder]) -> Cow<'a, [NodeId]> {
        let base = self.children(parent).unwrap_or(&[]);
        let templates = base.iter().any(|&c| self.is_template(c));
        if reorders.is_empty() && !templates {
            return Cow::Borrowed(base);
        }
        let mut list = base.to_vec();
        if templates {
            list.retain(|&c| !self.is_template(c));
        }
        for reorder in reorders {
            match *reorder {
                Reorder::Move { node, anchor, side } => {
                    list.retain(|&c| c != node.id);
                    if self.container(anchor.id, side) == Some(parent) {
                        let at = match (side, list.iter().position(|&c| c == anchor.id)) {
                            (Side::Before, Some(i)) => i,
                            (Side::After, Some(i)) => i + 1,
                            _ => list.len(),
                        };
                        list.insert(at, node.id);
                    }
                }
                Reorder::Swap { a, b } => {
                    for c in &mut list {
                        if *c == a.id {
                            *c = b.id;
                        } else if *c == b.id {
                            *c = a.id;
                        }
                    }
                }
                Reorder::Remove { node } => list.retain(|&c| c != node.id),
            }
        }
        Cow::Owned(list)
    }

    /// The parent of `node` with the previews applied. None for the root and removed nodes.
    pub fn parent_with(&self, node: NodeId, reorders: &[Reorder]) -> Option<NodeId> {
        let mut parent = Some(self.node(node)?.parent).filter(|&p| p != NO_NODE);
        for reorder in reorders {
            match *reorder {
                Reorder::Move { node: moved, anchor, side } if moved.id == node => {
                    parent = self.container(anchor.id, side);
                }
                Reorder::Swap { a, b } if a.id == node => parent = self.node(b.id).map(|n| n.parent),
                Reorder::Swap { a, b } if b.id == node => parent = self.node(a.id).map(|n| n.parent),
                Reorder::Remove { node: removed } if removed.id == node => parent = None,
                _ => {}
            }
        }
        parent
    }

    /// The region whose content holds `node`. None for scaffold nodes.
    pub fn region_of(&self, node: NodeId) -> Option<Handle> {
        let mut cur = node;
        for _ in 0..=MAX_DEPTH {
            if cur == NO_NODE {
                break;
            }
            if self.is_region(cur) {
                return self.handle(cur);
            }
            cur = self.node(cur)?.parent;
        }
        None
    }

    fn contains(&self, ancestor: NodeId, node: NodeId) -> bool {
        let mut cur = node;
        for _ in 0..=MAX_DEPTH {
            if cur == ancestor {
                return true;
            }
            let Some(n) = self.node(cur) else { break };
            cur = n.parent;
        }
        false
    }

    /// Whether a preview can be shown, and if so which region has to be laid out again for
    /// it (None: the scaffold does it). Nodes stay within the scaffold or within one region.
    pub fn reorder_region(&self, reorder: &Reorder) -> Option<Option<Handle>> {
        let parent = |id: NodeId| self.node(id).map(|n| n.parent).filter(|&p| p != NO_NODE);
        let scaffold = |id: NodeId| self.node(id).is_some_and(|n| n.is_scaffold()) && !self.in_skeleton(id);
        let (from, to) = match *reorder {
            Reorder::Move { node, anchor, side } => {
                let to = self.container(anchor.id, side)?;
                let fits = self.node(to).is_some_and(|n| n.kind == NODE_KIND_BOX);
                if node == anchor || !fits || self.contains(node.id, to) {
                    return None;
                }
                (parent(node.id)?, to)
            }
            Reorder::Swap { a, b } => {
                if self.contains(a.id, b.id) || self.contains(b.id, a.id) {
                    return None;
                }
                (parent(a.id)?, parent(b.id)?)
            }
            Reorder::Remove { node } => {
                let from = parent(node.id)?;
                (from, from)
            }
        };
        if scaffold(from) && scaffold(to) {
            return Some(None);
        }
        let region = self.region_of(from)?;
        (self.region_of(to) == Some(region)).then_some(Some(region))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::scene::{Commit, Patch, WireNode, LAYOUT_ROW};

    #[test]
    fn previews_change_the_order_of_children() {
        let mut root = WireNode::new(1, NO_NODE);
        root.layout = LAYOUT_ROW;
        let patches = [root, WireNode::new(2, 1), WireNode::new(3, 1), WireNode::new(4, 1)]
            .map(|node| Patch::Insert { node, before: None, text: None })
            .to_vec();
        let scene = SceneVersion::default().apply(&Commit { seq: 1, ack_seq: 0, patches }).unwrap();
        let h = |id| scene.handle(id).unwrap();
        let with = |r| scene.children_with(1, &[r]).into_owned();

        let before = Reorder::Move { node: h(4), anchor: h(2), side: Side::Before };
        assert_eq!(with(before), [4, 2, 3]);
        assert_eq!(with(Reorder::Move { node: h(4), anchor: h(2), side: Side::After }), [2, 4, 3]);
        assert_eq!(with(Reorder::Move { node: h(2), anchor: h(1), side: Side::End }), [3, 4, 2]);
        assert_eq!(with(Reorder::Swap { a: h(2), b: h(4) }), [4, 3, 2]);
        assert_eq!(with(Reorder::Remove { node: h(3) }), [2, 4]);
        assert_eq!(scene.reorder_region(&before), Some(None));
        assert_eq!(scene.reorder_region(&Reorder::Move { node: h(2), anchor: h(2), side: Side::Before }), None);
    }
}
