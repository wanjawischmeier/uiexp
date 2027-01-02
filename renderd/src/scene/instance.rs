//! Templates and their instances. An instance is a copy of a template's subtree, added to a
//! private version of the scene. The app's scene stays as it is until the app adopts the ids.

use super::store::INSTANCE_GENERATION;
use super::{Handle, SceneVersion};
use proto::{
    caps::{MAX_DEPTH, MAX_NODES, MAX_REGIONS, MAX_TEXTS},
    program::{NodeId, NO_NODE},
    scene::{FLAG_SKELETON, FLAG_TEMPLATE, NODE_KIND_BOX, NODE_KIND_TEXT},
};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Instance {
    pub id: NodeId, // of its root; the rest of the subtree has the ids after it, in preorder
    pub template: Handle,
    pub parent: Handle,
    pub before: Option<Handle>, // None, or no longer a child: at the end
}

impl SceneVersion {
    /// The template's nodes in preorder, if a copy of them may go into `parent`.
    pub fn plan_instance(&self, template: NodeId, parent: NodeId) -> Option<Vec<NodeId>> {
        let into = self.node(parent)?;
        if !self.is_template(template)
            || into.kind != NODE_KIND_BOX
            || self.inherits(parent, FLAG_SKELETON | FLAG_TEMPLATE)
        {
            return None;
        }
        let (mut above, mut cur) = (0, parent);
        while cur != NO_NODE && above <= MAX_DEPTH {
            above += 1;
            cur = self.node(cur)?.parent;
        }

        let (mut ids, mut texts, mut regions) = (Vec::new(), 0, 0);
        let mut pending = vec![(template, 1, into.is_scaffold())];
        while let Some((id, depth, under_scaffold)) = pending.pop() {
            let node = self.node(id)?;
            // the content of a region can't hold scaffold containers
            if above + depth > MAX_DEPTH || (node.is_scaffold() && !under_scaffold) {
                return None;
            }
            ids.push(id);
            texts += usize::from(node.kind == NODE_KIND_TEXT);
            regions += usize::from(under_scaffold && !node.is_scaffold());
            let children = self.children(id)?;
            pending.extend(children.iter().rev().map(|&c| (c, depth + 1, node.is_scaffold())));
        }
        if self.index.len() + ids.len() > MAX_NODES {
            return None;
        }
        for &id in self.index.keys() {
            texts += usize::from(self.text(id).is_some());
            regions += usize::from(self.is_region(id));
        }
        (texts <= MAX_TEXTS && regions <= MAX_REGIONS).then_some(ids)
    }

    /// This scene with the instances added. One that no longer fits, or whose ids the app
    /// has taken over, is left out.
    pub fn with_instances(&self, instances: impl Iterator<Item = Instance>) -> SceneVersion {
        let mut next = self.clone();
        for instance in instances {
            next.add_instance(instance);
        }
        next
    }

    fn add_instance(&mut self, instance: Instance) -> Option<()> {
        self.resolve(instance.template)?;
        self.resolve(instance.parent)?;
        let ids = self.plan_instance(instance.template.id, instance.parent.id)?;
        let new = |old: NodeId| instance.id + ids.iter().position(|&n| n == old).unwrap_or(0) as u32;
        if ids.iter().any(|&old| self.index.contains_key(&new(old))) {
            return None;
        }
        let before = instance.before.filter(|&b| self.resolve(b).is_some()).map(|b| b.id);
        for (i, &old) in ids.iter().enumerate() {
            let mut entry = self.entry(old)?.clone();
            let id = new(old);
            entry.node.id = id;
            if i == 0 {
                entry.node.parent = instance.parent.id;
                entry.node.flags &= !FLAG_TEMPLATE;
            } else {
                entry.node.parent = new(entry.node.parent);
            }
            if let Some(text) = &mut entry.text {
                text.node = id;
            }
            entry.children = Arc::new(entry.children.iter().map(|&c| new(c)).collect());
            entry.handle = Handle { id, generation: INSTANCE_GENERATION };
            (entry.rev, entry.paint) = (0, 0);
            self.allocate(entry);
        }
        let parent = self.entry_mut(instance.parent.id)?;
        let children = Arc::make_mut(&mut parent.children);
        let at = children.iter().position(|&c| Some(c) == before).unwrap_or(children.len());
        children.insert(at, instance.id);
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::{
        caps::RESERVED_ID,
        scene::{Commit, Patch, WireNode, WireText, LAYOUT_ROW},
    };

    #[test]
    fn an_instance_is_a_copy_the_app_can_adopt() {
        let mut root = WireNode::new(1, NO_NODE);
        root.layout = LAYOUT_ROW;
        let mut template = WireNode::new(3, 1);
        template.flags = FLAG_TEMPLATE;
        let mut label = WireNode::new(4, 3);
        label.kind = NODE_KIND_TEXT;
        let text = WireText::new(4, "new", 12.0).0;
        let insert = |node, text| Patch::Insert { node, before: None, text };
        let patches = vec![
            insert(root, None),
            insert(WireNode::new(2, 1), None),
            insert(template, None),
            insert(label, Some(text)),
        ];
        let scene = SceneVersion::default().apply(&Commit { seq: 1, ack_seq: 0, patches }).unwrap();
        assert!(scene.is_region(2) && !scene.is_region(3));
        assert_eq!(&*scene.children_with(1, &[]), [2]);

        let id = RESERVED_ID;
        let (template, parent) = (scene.handle(3).unwrap(), scene.handle(2).unwrap());
        let instance = Instance { id, template, parent, before: None };
        let view = scene.with_instances([instance].into_iter());
        assert_eq!(view.children(2), Some(&[id][..]));
        assert_eq!(view.node(id + 1).map(|n| n.parent), Some(id));
        assert!(view.node(id).is_some_and(|n| n.flags & FLAG_TEMPLATE == 0));
        assert!(scene.node(id).is_none()); // the app's scene is untouched

        // adopted: the same handle, so what was laid out for the instance stays
        let patches = vec![insert(WireNode::new(id, 2), None)];
        let next = scene.apply(&Commit { seq: 2, ack_seq: 0, patches }).unwrap();
        assert_eq!(next.handle(id), view.handle(id));
        assert_eq!(next.with_instances([instance].into_iter()).children(2), Some(&[id][..]));
    }
}
