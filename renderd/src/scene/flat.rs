use super::SceneVersion;
use proto::{program::{NodeId, NO_NODE}, scene::{WireNode, WireText}};

/// A scene version in preorder, for one layout pass: the root is index 0, parents precede
/// children and siblings keep their order. All vectors are parallel.
pub struct FlatScene<'a> {
    pub nodes: Vec<&'a WireNode>,
    pub texts: Vec<Option<&'a WireText>>,
    pub parent: Vec<Option<usize>>,
    pub children: Vec<Vec<usize>>,
}

impl SceneVersion {
    /// O(nodes). Call off the render thread.
    pub fn flatten(&self) -> FlatScene<'_> {
        let n = self.index.len();
        let mut flat = FlatScene {
            nodes: Vec::with_capacity(n),
            texts: Vec::with_capacity(n),
            parent: Vec::with_capacity(n),
            children: Vec::with_capacity(n),
        };
        let root = self.index.keys().copied().find(|&id| self.node(id).is_some_and(|n| n.parent == NO_NODE));
        let mut pending: Vec<(NodeId, Option<usize>)> = root.into_iter().map(|id| (id, None)).collect();
        while let Some((id, parent)) = pending.pop() {
            let Some(entry) = self.entry(id) else { continue };
            let i = flat.nodes.len();
            flat.nodes.push(&entry.node);
            flat.texts.push(entry.text.as_ref());
            flat.parent.push(parent);
            flat.children.push(Vec::with_capacity(entry.children.len()));
            if let Some(p) = parent {
                flat.children[p].push(i);
            }
            pending.extend(entry.children.iter().rev().map(|&c| (c, Some(i))));
        }
        flat
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::scene::{Commit, Patch};

    #[test]
    fn preorder_keeps_sibling_order() {
        let insert = |id, parent| Patch::Insert { node: WireNode::new(id, parent), before: None, text: None };
        let patches = vec![insert(1, NO_NODE), insert(2, 1), insert(3, 1), insert(4, 2)];
        let scene = SceneVersion::default().apply(&Commit { seq: 1, ack_seq: 0, patches }).unwrap();
        let flat = scene.flatten();
        assert_eq!(flat.nodes.iter().map(|n| n.id).collect::<Vec<_>>(), [1, 2, 4, 3]);
        assert_eq!(flat.parent, [None, Some(0), Some(1), Some(0)]);
        assert_eq!(flat.children[0], [1, 3]);
        assert!(SceneVersion::default().flatten().nodes.is_empty());
    }
}
