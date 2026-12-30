use super::{Reorder, SceneVersion};
use proto::{program::NodeId, scene::{WireNode, WireText}};

/// A subtree in preorder, for one layout pass: its root is index 0, parents precede
/// children and siblings keep their order. All vectors are parallel.
pub struct FlatScene<'a> {
    pub nodes: Vec<&'a WireNode>,
    pub texts: Vec<Option<&'a WireText>>,
    pub parent: Vec<Option<usize>>,
    pub children: Vec<Vec<usize>>,
}

impl SceneVersion {
    /// The subtree at `root`. O(subtree). Call off the render thread.
    #[cfg(test)]
    pub fn flatten_from(&self, root: NodeId) -> FlatScene<'_> {
        self.flatten_with(root, &[])
    }

    /// `flatten_from`, with the order previews applied.
    pub fn flatten_with(&self, root: NodeId, reorders: &[Reorder]) -> FlatScene<'_> {
        let mut flat = FlatScene { nodes: Vec::new(), texts: Vec::new(), parent: Vec::new(), children: Vec::new() };
        let mut pending: Vec<(NodeId, Option<usize>)> = vec![(root, None)];
        while let Some((id, parent)) = pending.pop() {
            let Some(entry) = self.entry(id) else { continue };
            let i = flat.nodes.len();
            flat.nodes.push(&entry.node);
            flat.texts.push(entry.text.as_ref());
            flat.parent.push(parent);
            let children = self.children_with(id, reorders);
            flat.children.push(Vec::with_capacity(children.len()));
            if let Some(p) = parent {
                flat.children[p].push(i);
            }
            // skeletons are not content: the render thread draws them itself
            let content = children.iter().rev().filter(|&&c| !self.is_skeleton_root(c));
            pending.extend(content.map(|&c| (c, Some(i))));
        }
        flat
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::{program::NO_NODE, scene::{Commit, Patch}};

    #[test]
    fn preorder_keeps_sibling_order() {
        let insert = |id, parent| Patch::Insert { node: WireNode::new(id, parent), before: None, text: None };
        let patches = vec![insert(1, NO_NODE), insert(2, 1), insert(3, 1), insert(4, 2)];
        let scene = SceneVersion::default().apply(&Commit { seq: 1, ack_seq: 0, patches }).unwrap();
        let flat = scene.flatten_from(1);
        assert_eq!(flat.nodes.iter().map(|n| n.id).collect::<Vec<_>>(), [1, 2, 4, 3]);
        assert_eq!(flat.parent, [None, Some(0), Some(1), Some(0)]);
        assert_eq!(flat.children[0], [1, 3]);
        let sub = scene.flatten_from(2);
        assert_eq!(sub.nodes.iter().map(|n| n.id).collect::<Vec<_>>(), [2, 4]);
        assert_eq!(sub.parent, [None, Some(0)]);
        assert!(scene.flatten_from(99).nodes.is_empty());
    }
}
