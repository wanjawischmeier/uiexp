//! Scene snapshot: node tree + behaviors, published by the app through a second seqlock.
//! Everything is fixed-size `Pod`, so it lives directly in shared memory. The daemon treats
//! it as untrusted: `SceneIndex::build` validates the tree, `resolve_behavior` the programs.

use crate::program::{self, NodeId, Prop, Reject, WireProgram, NO_NODE};
use crate::{now_ns, ReadOutcome, Shm, SNAP_OFFSET};
use bytemuck::{Pod, Zeroable};
use std::collections::{HashMap, HashSet, VecDeque};
use std::ptr;
use std::sync::atomic::{fence, Ordering};

pub const MAX_NODES: usize = 1024;
pub const MAX_BEHAVIORS: usize = 8;
pub const MAX_CUTS: usize = 16;
pub const MAX_DEPTH: usize = 64;
pub const MAX_LEASE_NODES: usize = 18; // rough guess
pub const MAX_TEXTS: usize = 64;
pub const MAX_TEXT_BYTES: usize = 120;
pub const MAX_VARS: usize = 64;
pub const MAX_BINDINGS: usize = 128;

pub const BIND_FILL: u8 = 0; // rgba from then_v / else_v
pub const BIND_BORDER: u8 = 1; // rgba
pub const BIND_BORDER_WIDTH: u8 = 2; // [0]
pub const BIND_RADIUS: u8 = 3; // [0]
pub const CMP_EQ: u8 = 0;
pub const CMP_NE: u8 = 1;
pub const CMP_LT: u8 = 2;
pub const CMP_GT: u8 = 3;

// ---------------------------------------------------------------------------------------
// Wire types
// ---------------------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct Len {
    pub kind: u32, // 0 auto, 1 px, 2 percent (0..1)
    pub value: f32,
}
impl Len {
    pub const AUTO: Len = Len { kind: 0, value: 0.0 };
    pub fn px(v: f32) -> Len {
        Len { kind: 1, value: v }
    }
    pub fn percent(v: f32) -> Len {
        Len { kind: 2, value: v }
    }
}

pub const NODE_KIND_BOX: u8 = 0;
pub const NODE_KIND_TEXT: u8 = 1; // leaf; content lives in SceneSnapshot::texts (keyed by node id)
// other kinds (input, surface) stay reserved: rejected
pub const FLAG_HIT: u32 = 1; // node takes part in hit-testing
pub const DIR_ROW: u8 = 0;
pub const DIR_COLUMN: u8 = 1;
// Fallback when a full relayout of a node's contents does not fit the island budget.
// The daemon makes nodes live as far as the caps allow; unknown values act as INTERIOR.
pub const FREEZE_INTERIOR: u8 = 0; // default: contents frozen, the box still flexes
pub const FREEZE_SIZES: u8 = 1; // children become fixed boxes, their positions still reflow

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct WireNode {
    pub id: NodeId,     // app-assigned, unique, stable across commits
    pub parent: NodeId, // NO_NODE for the single root; array order = sibling order
    pub flags: u32,
    pub kind: u8,
    pub direction: u8,   // DIR_*
    pub wrap: u8,        // 0 nowrap, 1 wrap
    pub align_items: u8, // 0 stretch, 1 start, 2 center, 3 end
    pub justify: u8,     // 0 start, 1 center, 2 end, 3 space-between
    pub visible: u8,
    pub freeze: u8, // FREEZE_*; unknown values behave like FREEZE_INTERIOR
    pub _pad: u8,
    pub width: Len,
    pub height: Len,
    pub min_width: Len,
    pub max_width: Len,
    pub flex_basis: Len,
    pub flex_grow: f32,
    pub flex_shrink: f32,
    pub gap: f32,
    pub padding: [f32; 4], // l, t, r, b
    pub color: [f32; 4],   // fill; alpha 0 = nothing drawn
    pub radius: f32,
    pub border_width: f32,
    pub border_color: [f32; 4],
}
impl WireNode {
    pub fn new(id: NodeId, parent: NodeId) -> WireNode {
        WireNode {
            id,
            parent,
            flags: 0,
            kind: NODE_KIND_BOX,
            direction: DIR_ROW,
            wrap: 0,
            align_items: 0,
            justify: 0,
            visible: 1,
            freeze: FREEZE_INTERIOR,
            _pad: 0,
            width: Len::AUTO,
            height: Len::AUTO,
            min_width: Len::AUTO,
            max_width: Len::AUTO,
            flex_basis: Len::AUTO,
            flex_grow: 0.0,
            flex_shrink: 1.0,
            gap: 0.0,
            padding: [0.0; 4],
            color: [0.0; 4],
            radius: 0.0,
            border_width: 0.0,
            border_color: [0.0; 4],
        }
    }
}

pub const END_KEEP: u8 = 0;
pub const END_REVERT: u8 = 1;
pub const END_RELAYOUT_AND_RELEASE: u8 = 2;
pub const KEY_NONE: u8 = 0;
pub const KEY_ESCAPE: u8 = 1;
pub const TRIGGER_DRAG: u8 = 0;
pub const TRIGGER_CLICK: u8 = 1;
pub const TRIGGER_PRESS: u8 = 2; // runs once on pointer-down, like a click with no wait for release

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct WireBehavior {
    pub id: u32,
    pub trigger_node: NodeId, // pointer-down on this node starts the gesture
    pub button: u8,           // 0 left, 1 right, 2 middle
    pub on_end: u8,           // END_*
    pub cancel_key: u8,       // KEY_*
    pub trigger_kind: u8, // TRIGGER_DRAG or TRIGGER_CLICK; keeps the wire layout unchanged
    pub slop_px: f32,
    pub scope_root: NodeId, // layout boundary; NO_NODE = not layout-driving (rejected for now)
    pub program: WireProgram,
}
impl WireBehavior {
    pub fn new(id: u32, trigger_node: NodeId, program: WireProgram) -> WireBehavior {
        let mut b: WireBehavior = Zeroable::zeroed();
        b.id = id;
        b.trigger_node = trigger_node;
        b.scope_root = NO_NODE;
        b.program = program;
        b
    }
}

pub const TEXT_WRAP: u32 = 1;
pub const TEXT_ALIGN_SHIFT: u32 = 1;
pub const TEXT_ALIGN_MASK: u32 = 3 << TEXT_ALIGN_SHIFT; // 0 left, 1 center, 2 right

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct WireText {
    pub node: NodeId,
    pub font_size: f32, // logical px (em size)
    pub len: u32,       // bytes used in `bytes`
    pub flags: u32,     // TEXT_WRAP | align
    pub color: [f32; 4],
    pub bytes: [u8; MAX_TEXT_BYTES],
}
impl WireText {
    /// Returns the entry and whether `text` had to be cut to fit.
    pub fn new(node: NodeId, text: &str, font_size: f32) -> (WireText, bool) {
        let mut t: WireText = Zeroable::zeroed();
        t.node = node;
        t.font_size = font_size;
        t.color = [1.0; 4];
        let mut end = text.len().min(MAX_TEXT_BYTES);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        t.bytes[..end].copy_from_slice(&text.as_bytes()[..end]);
        t.len = end as u32;
        (t, end < text.len())
    }
    pub fn text(&self) -> &str {
        let n = (self.len as usize).min(MAX_TEXT_BYTES);
        std::str::from_utf8(&self.bytes[..n]).unwrap_or("")
    }
}

/// A daemon-visible state variable. The app's value is authoritative once it acknowledges
/// the last end event that wrote the variable (same sticky rules as property overrides).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct WireVar {
    pub id: u32,
    pub value: f32,
}

/// `node.target = if var <cmp> rhs { then_v } else { else_v }`, evaluated on the daemon
/// whenever the draw list is built. No expressions, no loops: one compare per binding.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct WireBinding {
    pub node: NodeId,
    pub var: u32,
    pub rhs: f32,
    pub target: u8,
    pub cmp: u8,
    pub _pad: [u8; 2],
    pub then_v: [f32; 4],
    pub else_v: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct SceneSnapshot {
    pub ack_seq: u64, // last BehaviorEnded seq the app has processed
    pub n_nodes: u32,
    pub n_behaviors: u32,
    pub n_texts: u32,
    pub n_vars: u32,
    pub n_bindings: u32,
    pub _pad: u32,
    pub nodes: [WireNode; MAX_NODES],
    pub behaviors: [WireBehavior; MAX_BEHAVIORS],
    pub texts: [WireText; MAX_TEXTS],
    pub vars: [WireVar; MAX_VARS],
    pub bindings: [WireBinding; MAX_BINDINGS],
}
impl SceneSnapshot {
    pub fn boxed() -> Box<SceneSnapshot> {
        Box::new(Zeroable::zeroed())
    }
    pub fn nodes(&self) -> &[WireNode] {
        &self.nodes[..(self.n_nodes as usize).min(MAX_NODES)]
    }
    pub fn behaviors(&self) -> &[WireBehavior] {
        &self.behaviors[..(self.n_behaviors as usize).min(MAX_BEHAVIORS)]
    }
    pub fn texts(&self) -> &[WireText] {
        &self.texts[..(self.n_texts as usize).min(MAX_TEXTS)]
    }
    pub fn vars(&self) -> &[WireVar] {
        &self.vars[..(self.n_vars as usize).min(MAX_VARS)]
    }
    pub fn bindings(&self) -> &[WireBinding] {
        &self.bindings[..(self.n_bindings as usize).min(MAX_BINDINGS)]
    }
}

// ---------------------------------------------------------------------------------------
// Seqlock publish / read (same scheme as the rect path, second sequence counter)
// ---------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default)]
pub struct SnapMeta {
    pub generation: u64,
    pub commit_ns: u64,
}

impl Shm {
    fn snap_ptr(&self) -> *mut u64 {
        unsafe { self.base.add(SNAP_OFFSET) as *mut u64 }
    }

    /// App side. Wait-free, single writer. Returns the new generation.
    pub fn commit_snapshot(&self, snap: &SceneSnapshot) -> u64 {
        let h = self.header();
        let seq = h.snap_seq.load(Ordering::Relaxed) & !1;
        h.snap_seq.store(seq.wrapping_add(1), Ordering::Relaxed);
        fence(Ordering::Release);

        let words: &[u64] = bytemuck::cast_slice(bytemuck::bytes_of(snap));
        let dst = self.snap_ptr();
        for (i, w) in words.iter().enumerate() {
            unsafe { ptr::write_volatile(dst.add(i), *w) };
        }
        let generation = h.snap_generation.load(Ordering::Relaxed) + 1;
        h.snap_generation.store(generation, Ordering::Relaxed);
        h.snap_commit_ns.store(now_ns(), Ordering::Relaxed);

        h.snap_seq.store(seq.wrapping_add(2), Ordering::Release);
        generation
    }

    /// Daemon side. Never blocks; gives up after a bounded number of retries.
    pub fn read_snapshot(&self, last_gen: u64, out: &mut SceneSnapshot, meta: &mut SnapMeta) -> (ReadOutcome, u32) {
        let h = self.header();
        let mut retries = 0;
        for _ in 0..crate::MAX_READ_TRIES {
            let s1 = h.snap_seq.load(Ordering::Acquire);
            if s1 & 1 == 1 {
                retries += 1;
                std::hint::spin_loop();
                continue;
            }
            let generation = h.snap_generation.load(Ordering::Relaxed);
            if generation == last_gen {
                return (ReadOutcome::Unchanged, retries);
            }
            let commit_ns = h.snap_commit_ns.load(Ordering::Relaxed);

            let dst: &mut [u64] = bytemuck::cast_slice_mut(bytemuck::bytes_of_mut(out));
            let src = self.snap_ptr() as *const u64;
            for (i, w) in dst.iter_mut().enumerate() {
                *w = unsafe { ptr::read_volatile(src.add(i)) };
            }

            fence(Ordering::Acquire);
            if h.snap_seq.load(Ordering::Relaxed) == s1 {
                meta.generation = generation;
                meta.commit_ns = commit_ns;
                return (ReadOutcome::Updated, retries);
            }
            retries += 1;
        }
        (ReadOutcome::Torn, retries)
    }
}

// ---------------------------------------------------------------------------------------
// Tree index and validation
// ---------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapReject {
    TooManyNodes,
    NoRoot,
    MultipleRoots,
    ReservedId,
    DuplicateId(NodeId),
    MissingParent(NodeId),
    ReservedKind(NodeId),
    Disconnected, // cycle or unreachable node
    TooDeep,
    TooManyTexts,
    TextWithoutNode(NodeId),
    TextOnBox(NodeId),
    DuplicateText(NodeId),
    MissingText(NodeId),
    BadText(NodeId), // over-long or not UTF-8
    TextHasChildren(NodeId),
    TooManyVars,
    DuplicateVar(u32),
    TooManyBindings,
    BadBinding(NodeId),
}

pub struct SceneIndex {
    pub n: usize,
    pub root: usize,
    pub index_of: HashMap<NodeId, usize>,
    pub parent: Vec<Option<usize>>,
    pub children: Vec<Vec<usize>>, // in document order
    pub preorder: Vec<usize>,
    pub depth: Vec<u16>,
    pub subtree_size: Vec<u32>,
    pub text_of: Vec<Option<usize>>, // node index -> index into snap.texts()
}

impl SceneIndex {
    pub fn build(snap: &SceneSnapshot) -> Result<SceneIndex, SnapReject> {
        if snap.n_nodes as usize > MAX_NODES {
            return Err(SnapReject::TooManyNodes);
        }
        if snap.n_texts as usize > MAX_TEXTS {
            return Err(SnapReject::TooManyTexts);
        }
        if snap.n_vars as usize > MAX_VARS {
            return Err(SnapReject::TooManyVars);
        }
        let mut seen_vars = HashSet::new();
        for v in snap.vars() {
            if !seen_vars.insert(v.id) {
                return Err(SnapReject::DuplicateVar(v.id));
            }
        }
        let nodes = snap.nodes();
        let n = nodes.len();
        if n == 0 {
            return Err(SnapReject::NoRoot);
        }

        let mut index_of = HashMap::with_capacity(n);
        for (i, nd) in nodes.iter().enumerate() {
            if nd.id == NO_NODE {
                return Err(SnapReject::ReservedId);
            }
            if nd.kind != NODE_KIND_BOX && nd.kind != NODE_KIND_TEXT {
                return Err(SnapReject::ReservedKind(nd.id));
            }
            if index_of.insert(nd.id, i).is_some() {
                return Err(SnapReject::DuplicateId(nd.id));
            }
        }

        let mut parent = vec![None; n];
        let mut children = vec![Vec::new(); n];
        let mut root = None;
        for (i, nd) in nodes.iter().enumerate() {
            if nd.parent == NO_NODE {
                if root.is_some() {
                    return Err(SnapReject::MultipleRoots);
                }
                root = Some(i);
            } else {
                let p = *index_of.get(&nd.parent).ok_or(SnapReject::MissingParent(nd.id))?;
                parent[i] = Some(p);
                children[p].push(i);
            }
        }
        let root = root.ok_or(SnapReject::NoRoot)?;

        if snap.n_bindings as usize > MAX_BINDINGS {
            return Err(SnapReject::TooManyBindings);
        }
        for b in snap.bindings() {
            if !index_of.contains_key(&b.node)
                || !seen_vars.contains(&b.var)
                || b.target > BIND_RADIUS
                || b.cmp > CMP_GT
            {
                return Err(SnapReject::BadBinding(b.node));
            }
        }

        let mut text_of: Vec<Option<usize>> = vec![None; n];
        for (ti, t) in snap.texts().iter().enumerate() {
            let &i = index_of.get(&t.node).ok_or(SnapReject::TextWithoutNode(t.node))?;
            if nodes[i].kind != NODE_KIND_TEXT {
                return Err(SnapReject::TextOnBox(t.node));
            }
            if text_of[i].replace(ti).is_some() {
                return Err(SnapReject::DuplicateText(t.node));
            }
            if t.len as usize > MAX_TEXT_BYTES || std::str::from_utf8(&t.bytes[..t.len as usize]).is_err() {
                return Err(SnapReject::BadText(t.node));
            }
        }
        for (i, nd) in nodes.iter().enumerate() {
            if nd.kind == NODE_KIND_TEXT {
                if text_of[i].is_none() {
                    return Err(SnapReject::MissingText(nd.id));
                }
                if !children[i].is_empty() {
                    return Err(SnapReject::TextHasChildren(nd.id));
                }
            }
        }

        let mut preorder = Vec::with_capacity(n);
        let mut depth = vec![0u16; n];
        let mut stack = vec![root];
        while let Some(i) = stack.pop() {
            preorder.push(i);
            for &c in children[i].iter().rev() {
                depth[c] = depth[i] + 1;
                if depth[c] as usize > MAX_DEPTH {
                    return Err(SnapReject::TooDeep);
                }
                stack.push(c);
            }
        }
        if preorder.len() != n {
            return Err(SnapReject::Disconnected);
        }

        let mut subtree_size = vec![1u32; n];
        for &i in preorder.iter().rev() {
            if let Some(p) = parent[i] {
                subtree_size[p] += subtree_size[i];
            }
        }
        Ok(SceneIndex { n, root, index_of, parent, children, preorder, depth, subtree_size, text_of })
    }

    /// Is `node` inside the subtree of `ancestor` (or equal to it)?
    pub fn in_subtree(&self, ancestor: usize, node: usize) -> bool {
        let mut cur = Some(node);
        while let Some(c) = cur {
            if c == ancestor {
                return true;
            }
            cur = self.parent[c];
        }
        false
    }
}

// ---------------------------------------------------------------------------------------
// Lease scope: island = subtree minus what the cuts freeze
// ---------------------------------------------------------------------------------------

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
    fn anchor(snap: &SceneSnapshot, root: usize) -> Scope {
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
fn finish_scope(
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
fn expand_scope(idx: &SceneIndex, snap: &SceneSnapshot, root: usize, forced: &[bool], cap: usize) -> (Vec<Cut>, usize) {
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

// ---------------------------------------------------------------------------------------
// Behavior resolution
// ---------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BehaviorReject {
    UnknownTrigger(NodeId),
    NotLayoutDriving,
    Scope(ScopeReject),
    Program(Reject),
}

pub struct ResolvedBehavior {
    pub scope: Scope,
    pub demotion: Option<Demotion>,
    pub fallback_nodes: usize, // nodes that took their freeze fallback because of the budget
}

/// Validate one behavior against the current tree. The program is checked against the
/// *final* scope, so after a demotion a program that writes a now-frozen node is rejected.
pub fn resolve_behavior(b: &WireBehavior, snap: &SceneSnapshot, idx: &SceneIndex) -> Result<ResolvedBehavior, BehaviorReject> {
    if !idx.index_of.contains_key(&b.trigger_node) {
        return Err(BehaviorReject::UnknownTrigger(b.trigger_node));
    }
    let has_var = |id: u32| snap.vars().iter().any(|v| v.id == id);

    if b.scope_root == NO_NODE {
        // No lease: only constant-time properties are allowed, anywhere in the tree.
        let layout_prop = |p: u8| Prop::from_u8(p).is_some_and(|p| p.affects_layout());
        if !b.program.reads().is_empty()
            || b.program.starts().iter().any(|s| layout_prop(s.prop))
            || b.program.outputs().iter().any(|o| layout_prop(o.target.prop))
        {
            return Err(BehaviorReject::NotLayoutDriving);
        }
        program::validate_vars(&b.program, &|id| idx.index_of.contains_key(&id), &has_var)
            .map_err(BehaviorReject::Program)?;
        let root = idx.index_of[&b.trigger_node];
        return Ok(ResolvedBehavior { scope: Scope::anchor(snap, root), demotion: None, fallback_nodes: 0 });
    }

    let root = *idx
        .index_of
        .get(&b.scope_root)
        .ok_or(BehaviorReject::Scope(ScopeReject::UnknownNode(b.scope_root)))?;
    let mut forced = vec![false; idx.n];
    for o in b.program.outputs() {
        if let Some(&t) = idx.index_of.get(&o.target.node) {
            let mut cur = idx.parent[t];
            while let Some(p) = cur {
                if forced[p] {
                    break;
                }
                forced[p] = true;
                cur = idx.parent[p];
            }
        }
    }
    let (cuts, fallback_nodes) = expand_scope(idx, snap, root, &forced, MAX_LEASE_NODES);
    let (scope, demotion) = finish_scope(idx, snap, b.scope_root, &cuts).map_err(BehaviorReject::Scope)?;
    program::validate_vars(&b.program, &|id| scope.contains_writable(id), &has_var).map_err(BehaviorReject::Program)?;
    Ok(ResolvedBehavior { scope, demotion, fallback_nodes })
}

// ---------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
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
}
