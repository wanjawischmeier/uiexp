use super::{SceneIndex, SceneSnapshot, FREEZE_SIZES};
use crate::caps::{MAX_CUTS, MAX_LEASE_NODES};
use crate::program::NodeId;
use std::collections::{HashSet, VecDeque};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cut {
    Node(NodeId),       // the node's interior is frozen; the box itself still flexes in its parent
    ChildrenOf(NodeId), // each child keeps its last-solved size and interior; the parent still relayouts
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Demotion {
    SubtreeTooLarge, // everything below the root was cut instead
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScopeReject {
    UnknownNode(NodeId),
    TooManyCuts,
    BadCutKind,
    CutIsRoot,
    CutOutsideRoot(NodeId),
    TooLarge(usize),
}

pub struct Scope {
    pub root: usize,
    pub nodes: Vec<usize>, // island in preorder; frozen boxes included as leaves
    /// Interior frozen: the node is a leaf in the island, its children are not relaid out.
    pub frozen: Vec<bool>, // parallel to `nodes`
    /// The node's own size is also frozen at its last-solved value (children of a `ChildrenOf` cut).
    pub fixed_size: Vec<bool>, // parallel to `nodes`
    writable: HashSet<NodeId>, // ids of non-frozen island nodes
}

impl Scope {
    pub fn contains_writable(&self, id: NodeId) -> bool {
        self.writable.contains(&id)
    }

    /// One-node scope for behaviors that only write constant-time properties (visual props,
    /// visibility, variables). It exists so the gesture machinery has a uniform shape; the
    /// island it creates is a single leaf and is never relaid out.
    pub(super) fn anchor(snap: &SceneSnapshot, root: usize) -> Scope {
        let mut writable = HashSet::new();
        writable.insert(snap.nodes()[root].id);
        Scope { root, nodes: vec![root], frozen: vec![true], fixed_size: vec![false], writable }
    }
}

fn build_scope(idx: &SceneIndex, snap: &SceneSnapshot, root: usize, cuts: &[Cut]) -> Result<Scope, ScopeReject> {
    let lookup = |id: NodeId| idx.index_of.get(&id).copied().ok_or(ScopeReject::UnknownNode(id));
    let mut is_frozen = vec![false; idx.n];
    let mut is_fixed = vec![false; idx.n];
    for cut in cuts {
        match *cut {
            Cut::Node(id) => {
                let i = lookup(id)?;
                if i == root {
                    return Err(ScopeReject::CutIsRoot);
                }
                if !idx.in_subtree(root, i) {
                    return Err(ScopeReject::CutOutsideRoot(id));
                }
                is_frozen[i] = true;
            }
            Cut::ChildrenOf(id) => {
                let i = lookup(id)?;
                if !idx.in_subtree(root, i) {
                    return Err(ScopeReject::CutOutsideRoot(id));
                }
                for &c in &idx.children[i] {
                    is_frozen[c] = true;
                    is_fixed[c] = true;
                }
            }
        }
    }

    let (mut nodes, mut frozen, mut fixed_size, mut writable) = (Vec::new(), Vec::new(), Vec::new(), HashSet::new());
    let mut stack = vec![root];
    while let Some(i) = stack.pop() {
        nodes.push(i);
        frozen.push(is_frozen[i]);
        fixed_size.push(is_fixed[i]);
        // A frozen interior still has a flexing box, so it can be written. Only boxes whose
        // size is frozen (children of a `Sizes` node) are read-only.
        if !is_fixed[i] {
            writable.insert(snap.nodes()[i].id);
        }
        if is_frozen[i] {
            continue;
        }
        for &c in idx.children[i].iter().rev() {
            stack.push(c);
        }
    }
    Ok(Scope { root, nodes, frozen, fixed_size, writable })
}

/// Build the island for `root` and `cuts`. If it exceeds the node cap, demote
/// deterministically: freeze all children of the root (frame-only resize).
pub(super) fn finish_scope(
    idx: &SceneIndex,
    snap: &SceneSnapshot,
    root_id: NodeId,
    cuts: &[Cut],
) -> Result<(Scope, Option<Demotion>), ScopeReject> {
    let root = *idx.index_of.get(&root_id).ok_or(ScopeReject::UnknownNode(root_id))?;
    let scope = build_scope(idx, snap, root, cuts)?;
    if scope.nodes.len() <= MAX_LEASE_NODES {
        return Ok((scope, None));
    }
    let demoted = build_scope(idx, snap, root, &[Cut::ChildrenOf(root_id)])?;
    if demoted.nodes.len() <= MAX_LEASE_NODES {
        Ok((demoted, Some(Demotion::SubtreeTooLarge)))
    } else {
        Err(ScopeReject::TooLarge(demoted.nodes.len()))
    }
}

/// Explicit cuts (the low-level form; the daemon derives them from node freeze modes).
pub fn resolve_scope(
    idx: &SceneIndex,
    snap: &SceneSnapshot,
    root_id: NodeId,
    cuts: &[Cut],
) -> Result<(Scope, Option<Demotion>), ScopeReject> {
    if cuts.len() > MAX_CUTS {
        return Err(ScopeReject::TooManyCuts);
    }
    finish_scope(idx, snap, root_id, cuts)
}

/// Island size if `i` stays a leaf: itself, plus its children as fixed boxes when its
/// fallback is `Sizes`.
fn fallback_cost(idx: &SceneIndex, sizes: &[bool], i: usize) -> usize {
    1 + if sizes[i] { idx.children[i].len() } else { 0 }
}

/// Make nodes live breadth-first for as long as the island stays within `cap`. The root and
/// every node in `forced` (the path to a written node) are always live. A node that cannot
/// go live takes its fallback: `Sizes` (children fixed) if that fits, else `Interior`.
/// Returns the cuts and the number of nodes that fell back.
pub(super) fn expand_scope(idx: &SceneIndex, snap: &SceneSnapshot, root: usize, forced: &[bool], cap: usize) -> (Vec<Cut>, usize) {
    let nodes = snap.nodes();
    let mut sizes: Vec<bool> = nodes.iter().map(|n| n.freeze == FREEZE_SIZES).collect();
    let mut live = vec![false; idx.n];
    let mut total = fallback_cost(idx, &sizes, root);
    let mut queue = VecDeque::from([root]);

    while let Some(i) = queue.pop_front() {
        let must = i == root || forced[i];
        // Cost if `i` goes live: itself plus each child at its fallback cost.
        let mut t = total - fallback_cost(idx, &sizes, i) + 1;
        let mut degraded = Vec::new();
        for &c in &idx.children[i] {
            if sizes[c] && !forced[c] && t + fallback_cost(idx, &sizes, c) > cap {
                sizes[c] = false; // Sizes does not fit: fall one step further to Interior
                degraded.push(c);
            }
            t += fallback_cost(idx, &sizes, c);
        }
        if t <= cap || must {
            live[i] = true;
            total = t;
            queue.extend(idx.children[i].iter().copied());
        } else {
            for c in degraded {
                sizes[c] = true;
            }
        }
    }

    let mut cuts = Vec::new();
    let mut fell_back = 0;
    let mut stack = vec![root];
    while let Some(i) = stack.pop() {
        if live[i] {
            stack.extend(idx.children[i].iter().rev().copied());
        } else if !idx.children[i].is_empty() {
            fell_back += 1;
            cuts.push(if sizes[i] { Cut::ChildrenOf(nodes[i].id) } else { Cut::Node(nodes[i].id) });
        }
    }
    (cuts, fell_back)
}
