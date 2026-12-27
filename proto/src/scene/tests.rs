use super::*;
use crate::program::{Instr, Op, Output, Prop, PropRef};

fn snap_of(spec: &[(NodeId, NodeId)]) -> Box<SceneSnapshot> {
    let mut s = SceneSnapshot::boxed();
    s.n_nodes = spec.len() as u32;
    for (i, &(id, parent)) in spec.iter().enumerate() {
        s.nodes[i] = WireNode::new(id, parent);
    }
    s
}

// window(1) -> row(2) -> [left(3), divider(4), right(5)]; right(5) -> 3 cards (6,7,8)
fn app_tree() -> Box<SceneSnapshot> {
    snap_of(&[(1, NO_NODE), (2, 1), (3, 2), (4, 2), (5, 2), (6, 5), (7, 5), (8, 5)])
}

#[test]
fn index_basics() {
    let s = app_tree();
    let idx = SceneIndex::build(&s).unwrap();
    assert_eq!(idx.n, 8);
    assert_eq!(idx.subtree_size[idx.index_of[&1]], 8);
    assert_eq!(idx.subtree_size[idx.index_of[&5]], 4);
    assert_eq!(idx.depth[idx.index_of[&6]], 3);
    // document order: window, row, left, divider, right, cards
    let ids: Vec<NodeId> = idx.preorder.iter().map(|&i| s.nodes[i].id).collect();
    assert_eq!(ids, vec![1, 2, 3, 4, 5, 6, 7, 8]);
}

#[test]
fn index_rejects_bad_trees() {
    let build = |spec: &[(NodeId, NodeId)]| SceneIndex::build(&snap_of(spec)).err();
    assert_eq!(build(&[(1, NO_NODE), (1, NO_NODE)]), Some(SnapReject::DuplicateId(1)));
    assert_eq!(build(&[(1, NO_NODE), (2, 9)]), Some(SnapReject::MissingParent(2)));
    assert_eq!(build(&[(1, NO_NODE), (2, NO_NODE)]), Some(SnapReject::MultipleRoots));
    assert_eq!(build(&[(1, 2), (2, 1)]), Some(SnapReject::NoRoot));
    assert_eq!(build(&[(1, NO_NODE), (2, 3), (3, 2)]), Some(SnapReject::Disconnected));
    assert_eq!(build(&[(1, NO_NODE), (2, 2)]), Some(SnapReject::Disconnected)); // own parent
    assert_eq!(build(&[(NO_NODE, NO_NODE)]), Some(SnapReject::ReservedId));
    assert_eq!(build(&[]), Some(SnapReject::NoRoot));

    let mut s = snap_of(&[(1, NO_NODE)]);
    s.nodes[0].kind = 7;
    assert_eq!(SceneIndex::build(&s).err(), Some(SnapReject::ReservedKind(1)));
    s.n_nodes = (MAX_NODES + 1) as u32;
    assert_eq!(SceneIndex::build(&s).err(), Some(SnapReject::TooManyNodes));
}

#[test]
fn cuts_shape_the_island() {
    let s = app_tree();
    let idx = SceneIndex::build(&s).unwrap();
    let ids = |sc: &Scope| -> Vec<NodeId> { sc.nodes.iter().map(|&i| s.nodes[i].id).collect() };

    // no cuts: the whole row subtree
    let (sc, d) = resolve_scope(&idx, &s, 2, &[]).unwrap();
    assert_eq!(ids(&sc), vec![2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(d, None);

    // Cut::Node(right): right stays as a frozen leaf, its cards are excluded
    let (sc, _) = resolve_scope(&idx, &s, 2, &[Cut::Node(5)]).unwrap();
    assert_eq!(ids(&sc), vec![2, 3, 4, 5]);
    assert!(sc.contains_writable(5) && sc.contains_writable(3)); // box flexes, interior frozen

    // Cut::ChildrenOf(right): the cards are frozen leaves, right relayouts live
    let (sc, _) = resolve_scope(&idx, &s, 2, &[Cut::ChildrenOf(5)]).unwrap();
    assert_eq!(ids(&sc), vec![2, 3, 4, 5, 6, 7, 8]);
    assert!(sc.contains_writable(5) && !sc.contains_writable(6));
    assert_eq!(sc.frozen.iter().filter(|f| **f).count(), 3);

    assert_eq!(resolve_scope(&idx, &s, 2, &[Cut::Node(2)]).err(), Some(ScopeReject::CutIsRoot));
    assert_eq!(resolve_scope(&idx, &s, 2, &[Cut::Node(1)]).err(), Some(ScopeReject::CutOutsideRoot(1)));
    assert_eq!(resolve_scope(&idx, &s, 2, &[Cut::Node(99)]).err(), Some(ScopeReject::UnknownNode(99)));
    let many = vec![Cut::Node(3); MAX_CUTS + 1];
    assert_eq!(resolve_scope(&idx, &s, 2, &many).err(), Some(ScopeReject::TooManyCuts));
}

#[test]
fn oversized_scope_demotes_to_frame_only() {
    // root(1) -> 3 panels (2,3,4), each with 200 leaves: 604 nodes > cap
    let mut spec = vec![(1, NO_NODE), (2, 1), (3, 1), (4, 1)];
    let mut next = 10;
    for panel in 2..=4 {
        for _ in 0..200 {
            spec.push((next, panel));
            next += 1;
        }
    }
    let s = snap_of(&spec);
    let idx = SceneIndex::build(&s).unwrap();
    let (sc, d) = resolve_scope(&idx, &s, 1, &[]).unwrap();
    assert_eq!(d, Some(Demotion::SubtreeTooLarge));
    assert_eq!(sc.nodes.len(), 4); // root + 3 frozen panels
    assert!(sc.contains_writable(1) && !sc.contains_writable(2));
}

fn width_program(node: NodeId) -> WireProgram {
    // writes pointer_dx + start(node.width) to node.width
    WireProgram::from_parts(
        &[
            Instr::new(Op::Input, 2, 0, 0, 0.0),
            Instr::new(Op::Start, 0, 0, 0, 0.0),
            Instr::new(Op::Add, 0, 1, 0, 0.0),
        ],
        &[PropRef::new(node, Prop::Width)],
        &[],
        &[Output::new(PropRef::new(node, Prop::Width), 2)],
    )
    .unwrap()
}

#[test]
fn behavior_resolution() {
    let s = app_tree();
    let idx = SceneIndex::build(&s).unwrap();

    let mut b = WireBehavior::new(1, 4, width_program(3));
    assert_eq!(resolve_behavior(&b, &s, &idx).err(), Some(BehaviorReject::NotLayoutDriving));

    b.scope_root = 2;
    assert!(resolve_behavior(&b, &s, &idx).is_ok());

    // program writes a node outside the scope root
    let outside = WireBehavior { scope_root: 2, ..WireBehavior::new(2, 4, width_program(1)) };
    assert_eq!(
        resolve_behavior(&outside, &s, &idx).err(),
        Some(BehaviorReject::Program(Reject::OutsideScope(1)))
    );

    // program writes a child of a `Sizes` node (a frozen box)
    let mut s2 = app_tree();
    let five = idx.index_of[&5];
    s2.nodes[five].freeze = FREEZE_SIZES;
    let mut frozen = WireBehavior::new(3, 4, width_program(6));
    frozen.scope_root = 2;
    assert_eq!(
        resolve_behavior(&frozen, &s2, &idx).err(),
        Some(BehaviorReject::Program(Reject::OutsideScope(6)))
    );

    let unknown = WireBehavior { scope_root: 2, ..WireBehavior::new(4, 99, width_program(3)) };
    assert_eq!(resolve_behavior(&unknown, &s, &idx).err(), Some(BehaviorReject::UnknownTrigger(99)));
}

#[test]
fn island_expands_within_the_budget() {
    let mut s = app_tree(); // 2 -> [3, 4, 5], 5 -> [6, 7, 8]
    let idx = SceneIndex::build(&s).unwrap();
    let (root, five) = (idx.index_of[&2], idx.index_of[&5]);
    let none = vec![false; idx.n];

    // plenty of budget: everything is live, nothing is cut
    assert_eq!(expand_scope(&idx, &s, root, &none, 100), (vec![], 0));

    // 7 nodes would be needed; with 5, node 5 falls back to Interior (the default)
    assert_eq!(expand_scope(&idx, &s, root, &none, 5), (vec![Cut::Node(5)], 1));

    // a Sizes fallback that does not fit degrades to Interior too
    s.nodes[five].freeze = FREEZE_SIZES;
    assert_eq!(expand_scope(&idx, &s, root, &none, 5), (vec![Cut::Node(5)], 1));

    // a node on the path to a written node is always live, even over budget
    let mut forced = none.clone();
    forced[five] = true;
    assert_eq!(expand_scope(&idx, &s, root, &forced, 5), (vec![], 0));
}

#[test]
fn snapshot_roundtrip_through_shared_memory() {
    let (server, fd) = Shm::create().unwrap();
    let client = Shm::from_fd(fd).unwrap();

    let mut snap = app_tree();
    snap.ack_seq = 7;
    assert_eq!(client.commit_snapshot(&snap), 1);

    let mut out = SceneSnapshot::boxed();
    let mut meta = SnapMeta::default();
    let (outcome, _) = server.read_snapshot(0, &mut out, &mut meta);
    assert_eq!(outcome, ReadOutcome::Updated);
    assert_eq!(meta.generation, 1);
    assert_eq!(out.ack_seq, 7);
    assert_eq!(out.n_nodes, 8);
    assert_eq!(out.nodes[5], snap.nodes[5]);

    let (outcome, _) = server.read_snapshot(meta.generation, &mut out, &mut meta);
    assert_eq!(outcome, ReadOutcome::Unchanged);

    snap.ack_seq = 8;
    assert_eq!(client.commit_snapshot(&snap), 2);
    let (outcome, _) = server.read_snapshot(1, &mut out, &mut meta);
    assert_eq!((outcome, meta.generation, out.ack_seq), (ReadOutcome::Updated, 2, 8));
}

#[test]
fn wire_sizes_are_pinned() {
    // Two additional Len fields carry min/max width through the shared-memory snapshot.
    assert_eq!(std::mem::size_of::<WireNode>(), 104);
    assert_eq!(std::mem::size_of::<WireBehavior>(), 1028);
    assert_eq!(std::mem::size_of::<WireText>(), 152);
    assert_eq!(std::mem::size_of::<WireVar>(), 8);
    assert_eq!(std::mem::size_of::<WireBinding>(), 48);
    assert_eq!(
        std::mem::size_of::<SceneSnapshot>(),
        32 + 1024 * 104 + 8 * 1028 + MAX_TEXTS * 152 + MAX_VARS * 8 + MAX_BINDINGS * 48
    );
    assert_eq!(std::mem::size_of::<SceneSnapshot>() % 8, 0);
}

#[test]
fn text_nodes_are_validated() {
    let with_text = |spec: &[(NodeId, NodeId)], text_node: NodeId| {
        let mut s = snap_of(spec);
        s.nodes[1].kind = NODE_KIND_TEXT;
        s.texts[0] = WireText::new(text_node, "hi", 14.0).0;
        s.n_texts = 1;
        s
    };
    let two = [(1, NO_NODE), (2, 1)];

    assert!(SceneIndex::build(&with_text(&two, 2)).is_ok());
    assert_eq!(SceneIndex::build(&with_text(&two, 9)).err(), Some(SnapReject::TextWithoutNode(9)));
    assert_eq!(SceneIndex::build(&with_text(&two, 1)).err(), Some(SnapReject::TextOnBox(1)));

    let mut missing = snap_of(&two);
    missing.nodes[1].kind = NODE_KIND_TEXT;
    assert_eq!(SceneIndex::build(&missing).err(), Some(SnapReject::MissingText(2)));

    let kids = [(1, NO_NODE), (2, 1), (3, 2)];
    assert_eq!(SceneIndex::build(&with_text(&kids, 2)).err(), Some(SnapReject::TextHasChildren(2)));

    let mut bad = with_text(&two, 2);
    bad.texts[0].bytes[0] = 0xFF;
    assert_eq!(SceneIndex::build(&bad).err(), Some(SnapReject::BadText(2)));
}

#[test]
fn bindings_are_validated() {
    let mut s = app_tree();
    s.vars[0] = WireVar { id: 1, value: 0.0 };
    s.n_vars = 1;
    let good = WireBinding { node: 3, var: 1, rhs: 1.0, target: BIND_FILL, cmp: CMP_EQ, _pad: [0; 2], then_v: [1.0; 4], else_v: [0.0; 4] };
    s.bindings[0] = good;
    s.n_bindings = 1;
    assert!(SceneIndex::build(&s).is_ok());

    s.bindings[0] = WireBinding { var: 2, ..good };
    assert_eq!(SceneIndex::build(&s).err(), Some(SnapReject::BadBinding(3)));
    s.bindings[0] = WireBinding { node: 99, ..good };
    assert_eq!(SceneIndex::build(&s).err(), Some(SnapReject::BadBinding(99)));
    s.bindings[0] = WireBinding { cmp: 9, ..good };
    assert_eq!(SceneIndex::build(&s).err(), Some(SnapReject::BadBinding(3)));
}

#[test]
fn constant_time_behaviors_need_no_scope() {
    let mut s = app_tree();
    s.vars[0] = WireVar { id: 1, value: 0.0 };
    s.n_vars = 1;
    let idx = SceneIndex::build(&s).unwrap();
    let prog = WireProgram::from_parts(
        &[Instr::new(Op::Const, 0, 0, 0, 5.0)],
        &[],
        &[],
        &[Output::new(PropRef::new(1, Prop::Var), 0)],
    )
    .unwrap();
    let r = resolve_behavior(&WireBehavior::new(1, 4, prog), &s, &idx).unwrap();
    assert_eq!(r.scope.nodes.len(), 1);

    // an undeclared variable is rejected
    s.n_vars = 0;
    let idx = SceneIndex::build(&s).unwrap();
    assert_eq!(
        resolve_behavior(&WireBehavior::new(1, 4, prog), &s, &idx).err(),
        Some(BehaviorReject::Program(Reject::UnknownVar(1)))
    );
}
