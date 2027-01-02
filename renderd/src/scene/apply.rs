use super::store::{Entry, INSTANCE_GENERATION};
use super::{Handle, SceneVersion};
use proto::{
    caps::{MAX_BEHAVIORS, MAX_DEPTH, MAX_NODES, MAX_PATCHES, MAX_PLACED, MAX_REGIONS, MAX_SIZE, MAX_TEXTS, MAX_WEIGHT, MIN_WEIGHT, RESERVED_ID},
    program::{validate, NodeId, Reject, NO_NODE},
    scene::{Commit, Patch, WireNode, LAYOUT_COLUMN, LAYOUT_FLEX, LAYOUT_GRID, LAYOUT_PLACED,
        LAYOUT_ROW, LAYOUT_STACK,
        NODE_KIND_BOX, NODE_KIND_TEXT, FALLBACK_AUTO, FALLBACK_BLANK, FLAG_SKELETON, FLAG_TEMPLATE, WireText,
        WireBehavior, BEHAVIOR_DELEGATED, BEHAVIOR_INTENTS, TRIGGER_DRAG, TRIGGER_HOVER},
};
use std::sync::Arc;

#[derive(Debug, PartialEq, Eq)]
pub enum ApplyError {
    Sequence,
    Capacity,
    Missing(NodeId),
    Duplicate(NodeId),
    Structure,
    Text(NodeId),
    Layout(NodeId),
    Skeleton(NodeId),
    Template(NodeId),
    Behavior(u32),        // bad settings, or its node does not exist
    Program(u32, Reject), // of this behaviour
    GenerationExhausted,
}

impl SceneVersion {
    /// Apply to a private candidate. The original remains unchanged on failure.
    pub fn apply(&self, commit: &Commit) -> Result<Self, ApplyError> {
        if commit.seq <= self.seq || commit.ack_seq < self.ack_seq {
            return Err(ApplyError::Sequence);
        }
        if commit.patches.len() > MAX_PATCHES { return Err(ApplyError::Capacity); }
        let mut next = self.clone();
        // (node, only fields changed that don't matter to a region rooted at it)
        let mut dirty: Vec<(NodeId, bool)> = Vec::new();
        // (node, whether it is its text that has another colour)
        let mut repainted: Vec<(NodeId, bool)> = Vec::new();
        let mut paint = false; // something may look different, whatever its layout
        let mut listening: Vec<u32> = Vec::new(); // behaviours set by this commit
        for patch in &commit.patches {
            match *patch {
                Patch::Insert { node, before, text } => {
                    if node.id == NO_NODE || next.entry(node.id).is_some() {
                        return Err(ApplyError::Duplicate(node.id));
                    }
                    if next.index.len() >= MAX_NODES { return Err(ApplyError::Capacity); }
                    next.check_parent(node.parent, before)?;
                    if node.parent == NO_NODE && (!next.index.is_empty() || before.is_some()) {
                        return Err(ApplyError::Structure);
                    }
                    next.generation = next.generation.checked_add(1).ok_or(ApplyError::GenerationExhausted)?;
                    let generation = if node.id >= RESERVED_ID { INSTANCE_GENERATION } else { next.generation };
                    next.allocate(Entry {
                        handle: Handle { id: node.id, generation },
                        node, text, children: Arc::new(Vec::new()), rev: 0, paint: 0,
                    });
                    next.attach(node.id, node.parent, before)?;
                    dirty.push((node.id, false));
                    paint = true; // it may take over an instance
                    if node.parent == NO_NODE { next.root = Some(node.id); }
                }
                Patch::Remove { node } => {
                    let parent = next.entry(node).ok_or(ApplyError::Missing(node))?.node.parent;
                    next.detach(node, parent)?;
                    dirty.push((parent, false));
                    paint = true;
                    if next.root == Some(node) { next.root = None; }
                    let mut pending = vec![node];
                    while let Some(id) = pending.pop() {
                        let entry = next.entry(id).ok_or(ApplyError::Missing(id))?;
                        pending.extend(entry.children.iter().copied());
                        next.remove_slot(id);
                    }
                }
                Patch::Move { node, parent, before } => {
                    let old_parent = next.entry(node).ok_or(ApplyError::Missing(node))?.node.parent;
                    if old_parent == NO_NODE || parent == NO_NODE || before == Some(node) {
                        return Err(ApplyError::Structure);
                    }
                    next.check_parent(parent, before)?;
                    let mut ancestor = parent;
                    for _ in 0..=MAX_DEPTH {
                        if ancestor == node { return Err(ApplyError::Structure); }
                        if ancestor == NO_NODE { break; }
                        ancestor = next.entry(ancestor).ok_or(ApplyError::Missing(ancestor))?.node.parent;
                    }
                    if ancestor != NO_NODE { return Err(ApplyError::Structure); }
                    next.detach(node, old_parent)?;
                    next.entry_mut(node).ok_or(ApplyError::Missing(node))?.node.parent = parent;
                    next.attach(node, parent, before)?;
                    dirty.extend([(old_parent, false), (parent, false)]);
                    paint = true;
                    // a region that only changes its place in the scaffold keeps its content
                    let in_scaffold = |id| next.node(id).is_some_and(|n| n.is_scaffold());
                    if !(in_scaffold(old_parent) && in_scaffold(parent)) {
                        dirty.push((node, false));
                    }
                }
                Patch::SetNode { node } => {
                    let entry = next.entry_mut(node.id).ok_or(ApplyError::Missing(node.id))?;
                    let old = entry.node;
                    if old.parent != node.parent { return Err(ApplyError::Structure); }
                    entry.node = node;
                    paint |= old != node;
                    // compose takes paint from the newest scene: it needs no new layout
                    if same_apart_from_paint(&old, &node) {
                        if old != node {
                            repainted.push((node.id, false));
                        }
                    } else {
                        dirty.push((node.id, same_as_region_root(&old, &node)));
                        // joining or leaving the content of the parent region
                        if (old.flags ^ node.flags) & (FLAG_SKELETON | FLAG_TEMPLATE) != 0 {
                            dirty.push((node.parent, false));
                        }
                        // the children may start or stop being regions
                        if old.layout != node.layout {
                            dirty.extend(entry.children.iter().map(|&c| (c, false)));
                        }
                    }
                }
                Patch::SetText { node, text } => {
                    let entry = next.entry_mut(node).ok_or(ApplyError::Missing(node))?;
                    if entry.text != text {
                        let recolored = matches!((entry.text, text),
                            (Some(a), Some(b)) if a == WireText { color: a.color, ..b });
                        paint |= entry.text.map(|t| t.color) != text.map(|t| t.color);
                        entry.text = text;
                        if recolored {
                            repainted.push((node, true));
                        } else {
                            dirty.push((node, false));
                        }
                    }
                }
                Patch::SetBehavior(ref behavior) => {
                    next.set_behavior(behavior)?;
                    listening.push(behavior.id);
                }
                Patch::Place { node, rect } => {
                    let entry = next.entry_mut(node).ok_or(ApplyError::Missing(node))?;
                    if entry.node.place != rect {
                        entry.node.place = rect;
                        dirty.push((node, false));
                    }
                }
                // ingest has already dropped what an outdated answer placed
                Patch::Answer { .. } => {}
                Patch::SetTitle(ref title) => {
                    if !title.bytes.get(..title.len as usize).is_some_and(|b| std::str::from_utf8(b).is_ok()) {
                        return Err(ApplyError::Text(NO_NODE));
                    }
                    if next.title() != title.text() {
                        (next.title, next.title_rev) = (Some(**title), commit.seq);
                    }
                }
                Patch::RemoveBehavior { id } => {
                    if next.behaviors.iter().any(|b| b.id == id) {
                        Arc::make_mut(&mut next.behaviors).retain(|b| b.id != id);
                    }
                }
            }
        }
        let mut texts = 0;
        let mut regions = 0;
        let mut placed = 0;
        for &id in next.index.keys() {
            let entry = next.entry(id).ok_or(ApplyError::Missing(id))?;
            match (entry.node.kind, entry.text) {
                (NODE_KIND_BOX, None) => {}
                (NODE_KIND_TEXT, Some(t)) if t.node == id && entry.children.is_empty()
                    && (t.len as usize) <= t.bytes.len()
                    && std::str::from_utf8(&t.bytes[..t.len as usize]).is_ok() => { texts += 1; }
                _ => return Err(ApplyError::Text(id)),
            }
            let skeleton_root = entry.node.flags & FLAG_SKELETON != 0;
            let in_skeleton = next.in_skeleton(id);
            if skeleton_root {
                // one per region, as a direct child
                let parent = entry.node.parent;
                let only = next.children(parent).is_some_and(|c| c.iter().filter(|&&c| next.is_skeleton_root(c)).count() == 1);
                if !next.is_region(parent) || !only { return Err(ApplyError::Skeleton(id)); }
            }
            let in_template = next.in_template(id);
            if entry.node.flags & FLAG_TEMPLATE != 0 {
                let parent = entry.node.parent;
                if parent == NO_NODE || next.in_skeleton(id) || next.in_template(parent) {
                    return Err(ApplyError::Template(id));
                }
            }
            if in_template && skeleton_root { return Err(ApplyError::Skeleton(id)); }
            let plain = entry.node.kind == NODE_KIND_BOX && (entry.node.is_scaffold() || entry.children.is_empty());
            if in_skeleton && !plain { return Err(ApplyError::Skeleton(id)); }
            // a skeleton is the one place where scaffolds may sit inside a region
            let in_scaffold = skeleton_root || match entry.node.parent {
                NO_NODE => true,
                p => next.entry(p).ok_or(ApplyError::Missing(p))?.node.is_scaffold(),
            };
            if !valid_layout(&entry.node, in_scaffold) { return Err(ApplyError::Layout(id)); }
            let region = in_scaffold && !in_skeleton && !in_template && !entry.node.is_scaffold();
            let fallback = entry.node.fallback;
            if fallback > FALLBACK_BLANK || (fallback != FALLBACK_AUTO && !(region || in_template)) {
                return Err(ApplyError::Layout(id));
            }
            if region { regions += 1; }
            if entry.node.layout == LAYOUT_PLACED {
                if !region { return Err(ApplyError::Layout(id)); }
                placed += 1;
            }
            let mut cur = id;
            let mut depth = 0;
            while cur != NO_NODE {
                if depth > MAX_DEPTH { return Err(ApplyError::Structure); }
                cur = next.entry(cur).ok_or(ApplyError::Missing(cur))?.node.parent;
                depth += 1;
            }
        }
        if texts > MAX_TEXTS || regions > MAX_REGIONS || placed > MAX_PLACED { return Err(ApplyError::Capacity); }
        // a behaviour lives as long as its node; a new one must have it by now
        let orphaned = |b: &Arc<WireBehavior>| !next.index.contains_key(&b.node);
        if let Some(b) = next.behaviors.iter().find(|b| listening.contains(&b.id) && orphaned(b)) {
            return Err(ApplyError::Behavior(b.id));
        }
        if next.behaviors.iter().any(orphaned) {
            Arc::make_mut(&mut next.behaviors).retain(|b| next.index.contains_key(&b.node));
        }
        // after validation: ownership is only well defined in the final tree
        for (id, root_unaffected) in dirty {
            next.stamp(id, root_unaffected, commit.seq);
        }
        for (id, text) in repainted {
            next.stamp_paint(id, text, commit.seq);
        }
        if paint {
            next.paint_seq = commit.seq;
        }
        next.seq = commit.seq;
        next.ack_seq = commit.ack_seq;
        Ok(next)
    }

    fn set_behavior(&mut self, behavior: &WireBehavior) -> Result<(), ApplyError> {
        let b = behavior;
        if b.trigger > TRIGGER_HOVER || b.button > 2
            || b.flags & !(BEHAVIOR_DELEGATED | BEHAVIOR_INTENTS) != 0
            || (b.flags & BEHAVIOR_INTENTS != 0 && b.trigger != TRIGGER_DRAG)
            || !(b.slop_px.is_finite() && b.slop_px >= 0.0)
        {
            return Err(ApplyError::Behavior(b.id));
        }
        validate(&b.program).map_err(|e| ApplyError::Program(b.id, e))?;
        let list = Arc::make_mut(&mut self.behaviors);
        match list.iter().position(|old| old.id == b.id) {
            Some(i) => list[i] = Arc::new(*b),
            None if list.len() >= MAX_BEHAVIORS => return Err(ApplyError::Capacity),
            None => list.push(Arc::new(*b)),
        }
        Ok(())
    }

    /// Give the region containing `id` a new content revision. `id` may be gone by now, or
    /// be outside every region.
    fn stamp(&mut self, id: NodeId, root_unaffected: bool, rev: u64) {
        let mut cur = id;
        for _ in 0..=MAX_DEPTH {
            // nothing in a skeleton or a template is content
            if self.is_skeleton_root(cur) || self.is_template(cur) { return; }
            if self.is_region(cur) {
                // a region's own paint is drawn by the render thread from the newest scene
                if !(root_unaffected && cur == id) {
                    if let Some(entry) = self.entry_mut(cur) { entry.rev = rev; }
                }
                return;
            }
            match self.node(cur) {
                Some(n) if !n.is_scaffold() => cur = n.parent,
                _ => return,
            }
        }
    }

    /// Give the region containing `id` a new paint revision. Like `stamp`, it ignores
    /// skeletons and templates, and a region's own box, but not the text of a region.
    fn stamp_paint(&mut self, id: NodeId, text: bool, rev: u64) {
        if self.in_skeleton(id) || self.in_template(id) { return; }
        let Some(region) = self.region_of(id).filter(|r| text || r.id != id) else { return };
        if let Some(entry) = self.entry_mut(region.id) { entry.paint = rev; }
    }

    fn check_parent(&self, parent: NodeId, before: Option<NodeId>) -> Result<(), ApplyError> {
        if parent == NO_NODE {
            return if before.is_none() { Ok(()) } else { Err(ApplyError::Structure) };
        }
        let p = self.entry(parent).ok_or(ApplyError::Missing(parent))?;
        if p.node.kind != NODE_KIND_BOX || before.is_some_and(|id| !p.children.contains(&id)) {
            return Err(ApplyError::Structure);
        }
        Ok(())
    }

    fn attach(&mut self, node: NodeId, parent: NodeId, before: Option<NodeId>) -> Result<(), ApplyError> {
        if parent == NO_NODE { return Ok(()); }
        let p = self.entry_mut(parent).ok_or(ApplyError::Missing(parent))?;
        let children = Arc::make_mut(&mut p.children);
        let pos = match before {
            Some(id) => children.iter().position(|&n| n == id).ok_or(ApplyError::Structure)?,
            None => children.len(),
        };
        children.insert(pos, node);
        Ok(())
    }

    fn detach(&mut self, node: NodeId, parent: NodeId) -> Result<(), ApplyError> {
        if parent == NO_NODE { return Ok(()); }
        let p = self.entry_mut(parent).ok_or(ApplyError::Missing(parent))?;
        let children = Arc::make_mut(&mut p.children);
        let pos = children.iter().position(|&n| n == node).ok_or(ApplyError::Structure)?;
        children.remove(pos);
        Ok(())
    }
}

/// Whether two versions of a node differ in nothing but how it is drawn.
fn same_apart_from_paint(a: &WireNode, b: &WireNode) -> bool {
    let repainted = WireNode {
        color: a.color,
        radius: a.radius,
        border_width: a.border_width,
        border_color: a.border_color,
        visible: a.visible,
        tag: a.tag,
        ..*b
    };
    repainted == *a
}

/// Whether a region lays out its content the same way with either of these as its root.
/// Everything else is paint, or placement by the parent scaffold.
fn same_as_region_root(a: &WireNode, b: &WireNode) -> bool {
    (a.kind, a.layout, a.direction, a.wrap, a.align_items, a.justify)
        == (b.kind, b.layout, b.direction, b.wrap, b.align_items, b.justify)
        && a.gap == b.gap
        && a.padding == b.padding
}

/// `in_scaffold`: the node is the root or a child of a scaffold container. The ranges also
/// reject NaN and infinity.
fn valid_layout(n: &WireNode, in_scaffold: bool) -> bool {
    let length = |v: f32| (0.0..=MAX_SIZE).contains(&v);
    let weight = n.weight == 0.0 || (MIN_WEIGHT..=MAX_WEIGHT).contains(&n.weight);
    let item = weight && length(n.min_size) && length(n.max_size) && n.min_size <= n.max_size
        && n.inset.iter().chain(&n.place).all(|&v| length(v));
    let container = n.kind == NODE_KIND_BOX && in_scaffold;
    item && match n.layout {
        LAYOUT_FLEX => true,
        LAYOUT_ROW | LAYOUT_COLUMN | LAYOUT_STACK | LAYOUT_PLACED => container,
        LAYOUT_GRID => container && (1.0..=MAX_SIZE).contains(&n.cell_min_width) && length(n.cell_height),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::scene::WireNode;

    fn commit(seq: u64, patches: Vec<Patch>) -> Commit {
        Commit { seq, ack_seq: 0, patches }
    }

    #[test]
    fn edits_share_old_versions_and_fail_atomically() {
        let empty = SceneVersion::default();
        let root = WireNode::new(1, NO_NODE);
        let child = WireNode::new(2, 1);
        let first = empty.apply(&commit(1, vec![
            Patch::Insert { node: root, before: None, text: None },
            Patch::Insert { node: child, before: None, text: None },
        ])).unwrap();
        assert_eq!(first.children(1), Some([2].as_slice()));
        assert!(first.apply(&commit(2, vec![
            Patch::Remove { node: 2 },
            Patch::Remove { node: 99 },
        ])).is_err());
        assert!(first.node(2).is_some());
        let old_handle = first.handle(2).unwrap();
        let second = first.apply(&commit(2, vec![
            Patch::Remove { node: 2 },
            Patch::Insert { node: child, before: None, text: None },
        ])).unwrap();
        assert!(second.resolve(old_handle).is_none());
        assert!(first.resolve(old_handle).is_some());
    }

    #[test]
    fn only_content_changes_bump_a_region_revision() {
        let mut root = WireNode::new(1, NO_NODE);
        root.layout = LAYOUT_ROW;
        let (a, b, child) = (WireNode::new(2, 1), WireNode::new(3, 1), WireNode::new(4, 2));
        let patches = [root, a, b, child].map(|node| Patch::Insert { node, before: None, text: None });
        let first = SceneVersion::default().apply(&commit(1, patches.to_vec())).unwrap();
        let revs = |s: &SceneVersion| [2, 3].map(|id| s.revision(id).unwrap());
        assert_eq!(revs(&first), [1, 1]);

        let after = |patch| revs(&first.apply(&commit(2, vec![patch])).unwrap());
        let mut paint = a;
        paint.color = [1.0; 4];
        assert_eq!(after(Patch::SetNode { node: paint }), [1, 1]);
        let mut padded = a;
        padded.padding = [4.0; 4];
        assert_eq!(after(Patch::SetNode { node: padded }), [2, 1]);
        let mut lit = child;
        lit.color = [1.0; 4];
        assert_eq!(after(Patch::SetNode { node: lit }), [1, 1]); // paint only
        let mut wide = child;
        wide.width = proto::scene::Len::px(20.0);
        assert_eq!(after(Patch::SetNode { node: wide }), [2, 1]);
        assert_eq!(after(Patch::SetNode { node: child }), [1, 1]); // unchanged
        assert_eq!(after(Patch::Move { node: 4, parent: 3, before: None }), [2, 2]);
        assert_eq!(after(Patch::Remove { node: 4 }), [2, 1]);

        // what the region's instances depend on
        let painted = |patch| {
            let next = first.apply(&commit(2, vec![patch])).unwrap();
            [2, 3].map(|id| next.paint_revision(id).unwrap())
        };
        assert_eq!(painted(Patch::SetNode { node: lit }), [2, 1]);
        assert_eq!(painted(Patch::SetNode { node: wide }), [2, 1]);
        assert_eq!(painted(Patch::SetNode { node: paint }), [1, 1]); // its own box is not among them
        assert_eq!(painted(Patch::SetNode { node: child }), [1, 1]);
        let anything = |patch| first.apply(&commit(2, vec![patch])).unwrap().paint_seq();
        assert_eq!([lit, paint, wide, child].map(|node| anything(Patch::SetNode { node })), [2, 2, 2, 1]);
    }

    #[test]
    fn behaviors_are_checked_and_live_as_long_as_their_node() {
        use proto::program::{Instr, Op, WireProgram};

        let behavior = |id, node, code: &[Instr]| {
            let program = WireProgram::from_parts([&[], code, &[], &[]], &[]).unwrap();
            Patch::SetBehavior(Box::new(WireBehavior::new(id, node, TRIGGER_DRAG, program)))
        };
        let insert = |id, parent| Patch::Insert { node: WireNode::new(id, parent), before: None, text: None };
        let first = SceneVersion::default()
            .apply(&commit(1, vec![behavior(7, 2, &[]), insert(1, NO_NODE), insert(2, 1)]))
            .unwrap();
        assert_eq!(first.behaviors().len(), 1);

        let error = |patch| first.apply(&commit(2, vec![patch])).err();
        assert_eq!(error(behavior(8, 9, &[])), Some(ApplyError::Behavior(8))); // no node 9
        let itself = [Instr::new(Op::Neg, 0, 0, 0, 0)];
        assert_eq!(error(behavior(8, 2, &itself)), Some(ApplyError::Program(8, Reject::BadOperand { pc: 0 })));

        let replaced = first.apply(&commit(2, vec![behavior(7, 1, &[])])).unwrap();
        assert_eq!((replaced.behaviors().len(), replaced.behaviors()[0].node), (1, 1));
        let removed = first.apply(&commit(2, vec![Patch::RemoveBehavior { id: 7 }])).unwrap();
        assert!(removed.behaviors().is_empty());
        let orphaned = first.apply(&commit(2, vec![Patch::Remove { node: 2 }])).unwrap();
        assert!(orphaned.behaviors().is_empty());
        assert_eq!(first.behaviors().len(), 1);
    }

    #[test]
    fn move_reorders_siblings_and_rejects_cycles() {
        let scene = SceneVersion::default().apply(&commit(1, vec![
            Patch::Insert { node: WireNode::new(1, NO_NODE), before: None, text: None },
            Patch::Insert { node: WireNode::new(2, 1), before: None, text: None },
            Patch::Insert { node: WireNode::new(3, 1), before: None, text: None },
        ])).unwrap();
        let reordered = scene.apply(&commit(2, vec![
            Patch::Move { node: 3, parent: 1, before: Some(2) },
        ])).unwrap();
        assert_eq!(reordered.children(1), Some([3, 2].as_slice()));
        assert!(reordered.apply(&commit(3, vec![
            Patch::Move { node: 2, parent: 2, before: None },
        ])).is_err());
    }
}

#[cfg(test)]
mod validation_tests {
    use super::*;
    use proto::scene::{WireNode, WireText};

    fn insert(id: NodeId, parent: NodeId) -> Patch {
        Patch::Insert { node: WireNode::new(id, parent), before: None, text: None }
    }

    fn text_node(id: NodeId, parent: NodeId, text: Option<WireText>) -> Patch {
        let mut node = WireNode::new(id, parent);
        node.kind = NODE_KIND_TEXT;
        Patch::Insert { node, before: None, text }
    }

    fn reject(patches: Vec<Patch>) -> Option<ApplyError> {
        SceneVersion::default().apply(&Commit { seq: 1, ack_seq: 0, patches }).err()
    }

    #[test]
    fn rejects_bad_trees() {
        let root = insert(1, NO_NODE);
        assert_eq!(reject(vec![root.clone(), root.clone()]), Some(ApplyError::Duplicate(1)));
        assert_eq!(reject(vec![root.clone(), insert(2, 9)]), Some(ApplyError::Missing(9)));
        assert_eq!(reject(vec![root.clone(), insert(2, NO_NODE)]), Some(ApplyError::Structure));
        assert_eq!(reject(vec![insert(2, 2)]), Some(ApplyError::Missing(2)));
        assert_eq!(reject(vec![insert(NO_NODE, NO_NODE)]), Some(ApplyError::Duplicate(NO_NODE)));
        let mut odd = WireNode::new(1, NO_NODE);
        odd.kind = 7;
        assert_eq!(reject(vec![Patch::Insert { node: odd, before: None, text: None }]), Some(ApplyError::Text(1)));

        let mut chain = vec![root];
        chain.extend((2..=MAX_DEPTH as NodeId + 2).map(|id| insert(id, id - 1)));
        assert_eq!(reject(chain), Some(ApplyError::Structure));
    }

    fn put(id: NodeId, parent: NodeId, edit: fn(&mut WireNode)) -> Patch {
        let mut node = WireNode::new(id, parent);
        edit(&mut node);
        Patch::Insert { node, before: None, text: None }
    }

    #[test]
    fn rejects_bad_layouts() {
        let column = put(1, NO_NODE, |n| n.layout = LAYOUT_COLUMN);
        assert_eq!(reject(vec![column.clone(), put(2, 1, |n| n.layout = LAYOUT_ROW)]), None);
        assert_eq!(reject(vec![insert(1, NO_NODE), put(2, 1, |n| n.layout = LAYOUT_ROW)]), Some(ApplyError::Layout(2)));
        let bad: [fn(&mut WireNode); 5] = [
            |n| n.layout = 9,
            |n| n.weight = f32::NAN,
            |n| n.weight = 1000.0,
            |n| (n.min_size, n.max_size) = (2.0, 1.0),
            |n| n.layout = LAYOUT_GRID, // no cell width
        ];
        for edit in bad {
            assert_eq!(reject(vec![column.clone(), put(2, 1, edit)]), Some(ApplyError::Layout(2)));
        }
        let mut many = vec![column];
        many.extend((2..MAX_REGIONS as NodeId + 2).map(|id| insert(id, 1)));
        assert_eq!(reject(many.clone()), None);
        many.push(insert(1000, 1));
        assert_eq!(reject(many), Some(ApplyError::Capacity));
    }

    #[test]
    fn skeletons_are_restricted_and_are_not_content() {
        let column = put(1, NO_NODE, |n| n.layout = LAYOUT_COLUMN);
        let skeleton = |id, parent| {
            let mut node = WireNode::new(id, parent);
            (node.flags, node.layout) = (FLAG_SKELETON, LAYOUT_COLUMN);
            Patch::Insert { node, before: None, text: None }
        };
        let good = vec![column, insert(2, 1), skeleton(3, 2), insert(4, 3)];
        let scene = SceneVersion::default().apply(&Commit { seq: 1, ack_seq: 0, patches: good.clone() }).unwrap();
        assert!(scene.is_region(2) && !scene.is_region(4));
        assert_eq!(scene.skeleton(2), Some(3));
        assert_eq!(scene.flatten_from(2).nodes.len(), 1);
        let mut lit = WireNode::new(4, 3);
        lit.color = [1.0; 4];
        let next = scene.apply(&Commit { seq: 2, ack_seq: 0, patches: vec![Patch::SetNode { node: lit }] }).unwrap();
        assert_eq!(next.revision(2), Some(1));

        let with = |extra| reject(good.iter().cloned().chain([extra]).collect());
        assert_eq!(with(skeleton(5, 2)).map(|e| matches!(e, ApplyError::Skeleton(_))), Some(true));
        assert_eq!(with(skeleton(5, 1)), Some(ApplyError::Skeleton(5)));
        assert_eq!(with(insert(5, 4)), Some(ApplyError::Skeleton(4)));
        let text = WireText::new(5, "no", 14.0).0;
        assert_eq!(with(text_node(5, 3, Some(text))), Some(ApplyError::Skeleton(5)));
        assert_eq!(reject(vec![put(1, NO_NODE, |n| n.flags = FLAG_SKELETON)]), Some(ApplyError::Skeleton(1)));
        let odd = put(1, NO_NODE, |n| (n.layout, n.fallback) = (LAYOUT_COLUMN, FALLBACK_BLANK));
        assert_eq!(reject(vec![odd]), Some(ApplyError::Layout(1)));
    }

    #[test]
    fn app_placed_containers_are_regions() {
        let column = put(1, NO_NODE, |n| n.layout = LAYOUT_COLUMN);
        let placed = |id, parent| put(id, parent, |n| n.layout = LAYOUT_PLACED);
        let good = vec![column.clone(), placed(2, 1), insert(3, 2)];
        let scene = SceneVersion::default().apply(&Commit { seq: 1, ack_seq: 0, patches: good }).unwrap();
        assert!(scene.is_region(2) && !scene.is_region(3));

        let place = |rect| Commit { seq: 2, ack_seq: 0, patches: vec![Patch::Place { node: 3, rect }] };
        let moved = scene.apply(&place([10.0, 0.0, 5.0, 5.0])).unwrap();
        assert_eq!((scene.revision(2), moved.revision(2)), (Some(1), Some(2)));
        assert_eq!(scene.apply(&place([0.0; 4])).unwrap().revision(2), Some(1)); // unchanged
        assert_eq!(scene.apply(&place([f32::NAN, 0.0, 1.0, 1.0])).err(), Some(ApplyError::Layout(3)));

        // only where a region can be
        assert_eq!(reject(vec![insert(1, NO_NODE), placed(2, 1)]), Some(ApplyError::Layout(2)));
        let many = |n: usize| {
            let containers = (2..n as NodeId + 2).map(|id| placed(id, 1));
            reject([column.clone()].into_iter().chain(containers).collect())
        };
        assert_eq!(many(MAX_PLACED), None);
        assert_eq!(many(MAX_PLACED + 1), Some(ApplyError::Capacity));
    }

    #[test]
    fn rejects_bad_text() {
        let root = insert(1, NO_NODE);
        let text = WireText::new(2, "hi", 14.0).0;
        assert_eq!(reject(vec![root.clone(), text_node(2, 1, Some(text))]), None);
        assert_eq!(reject(vec![root.clone(), text_node(2, 1, None)]), Some(ApplyError::Text(2)));
        assert_eq!(reject(vec![root.clone(), text_node(2, 1, Some(WireText::new(9, "hi", 14.0).0))]), Some(ApplyError::Text(2)));
        let mut bad = text;
        bad.bytes[0] = 0xFF;
        assert_eq!(reject(vec![root.clone(), text_node(2, 1, Some(bad))]), Some(ApplyError::Text(2)));
        assert_eq!(reject(vec![root, text_node(2, 1, Some(text)), insert(3, 2)]), Some(ApplyError::Structure));
    }
}
