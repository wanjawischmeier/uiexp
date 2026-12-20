//! Layout via Taffy: a full-tree pass (used by the worker) and the gesture "island":
//! the leased subtree copied into a private tree, frozen boxes as fixed-size leaves.
//!
//! Everything read from the snapshot is untrusted, so numbers are sanitized before they
//! reach Taffy.

#![allow(dead_code)] // wired up in the next part

use crate::text::{self, Avail, Shaped};
use proto::program::{NodeId, Prop};
use proto::scene::{Len, SceneIndex, SceneSnapshot, Scope, WireNode, DIR_COLUMN};
use std::{collections::HashMap, sync::Arc};
use taffy::prelude::*;
use taffy::tree::NodeId as TNode;

/// Taffy context of a text leaf: its shaped run.
type Tree = TaffyTree<Arc<Shaped>>;

fn measure_cb(known: Size<Option<f32>>, avail: Size<AvailableSpace>, ctx: Option<&mut Arc<Shaped>>) -> Size<f32> {
    let Some(sh) = ctx else { return Size::ZERO };
    let a = match avail.width {
        AvailableSpace::Definite(w) => Avail::Definite(w),
        AvailableSpace::MinContent => Avail::MinContent,
        AvailableSpace::MaxContent => Avail::MaxContent,
    };
    let (width, height) = text::measure(sh, known.width, known.height, a);
    Size { width, height }
}

/// (node id, Prop as u8) -> value. Written by gestures, sticky until the app acknowledges.
pub type Overrides = HashMap<(NodeId, u8), f32>;

/// A rect relative to its parent.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// Solved layout, parallel to the snapshot's node array.
#[derive(Clone, Debug, Default)]
pub struct Solved {
    pub rects: Vec<LRect>,
    /// The shaped runs this layout was measured with (parallel to nodes; None = not text).
    pub texts: Vec<Option<Arc<Shaped>>>,
}

#[derive(Debug)]
pub enum LayoutError {
    Taffy(String),
}

fn te<E: std::fmt::Debug>(e: E) -> LayoutError {
    LayoutError::Taffy(format!("{e:?}"))
}

/// Absolute rect of node `i`: its own rect plus all ancestors' offsets.
pub fn abs_rect(idx: &SceneIndex, solved: &Solved, i: usize) -> LRect {
    let mut r = solved.rects[i];
    let mut cur = idx.parent[i];
    while let Some(p) = cur {
        r.x += solved.rects[p].x;
        r.y += solved.rects[p].y;
        cur = idx.parent[p];
    }
    r
}

// ---------------------------------------------------------------------------------------
// Style conversion
// ---------------------------------------------------------------------------------------

fn sane(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, 1.0e6)
    } else {
        0.0
    }
}

fn dim(l: Len) -> Dimension {
    match l.kind {
        1 => Dimension::length(sane(l.value)),
        2 => Dimension::percent(sane(l.value)),
        _ => Dimension::auto(),
    }
}

fn lpa(l: Len) -> LengthPercentageAuto {
    match l.kind {
        1 => LengthPercentageAuto::length(sane(l.value)),
        2 => LengthPercentageAuto::percent(sane(l.value)),
        _ => LengthPercentageAuto::auto(),
    }
}

fn lp(v: f32) -> LengthPercentage {
    LengthPercentage::length(sane(v))
}

fn ovr(ov: &Overrides, id: NodeId, p: Prop) -> Option<f32> {
    ov.get(&(id, p as u8)).copied()
}

/// What the shader needs to draw a node's box, with visual overrides applied. Constant
/// time per node; sanitized because overrides come from untrusted programs.
#[derive(Clone, Copy, Debug)]
pub struct Look {
    pub color: [f32; 4],
    pub border_color: [f32; 4],
    pub border_width: f32,
    pub radius: f32,
}

pub fn look(nd: &WireNode, ov: &Overrides) -> Look {
    let get = |p: Prop, d: f32, lo: f32, hi: f32| -> f32 {
        match ov.get(&(nd.id, p as u8)) {
            Some(v) if v.is_finite() => v.clamp(lo, hi),
            _ => d,
        }
    };
    let c = nd.color;
    let b = nd.border_color;
    Look {
        color: [
            get(Prop::ColorR, c[0], 0.0, 1.0),
            get(Prop::ColorG, c[1], 0.0, 1.0),
            get(Prop::ColorB, c[2], 0.0, 1.0),
            get(Prop::ColorA, c[3], 0.0, 1.0),
        ],
        border_color: [
            get(Prop::BorderR, b[0], 0.0, 1.0),
            get(Prop::BorderG, b[1], 0.0, 1.0),
            get(Prop::BorderB, b[2], 0.0, 1.0),
            get(Prop::BorderA, b[3], 0.0, 1.0),
        ],
        border_width: get(Prop::BorderWidth, nd.border_width, 0.0, 1.0e4),
        radius: get(Prop::Radius, nd.radius, 0.0, 1.0e4),
    }
}

fn s01(v: f32) -> f32 {
    if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 }
}

/// Apply the snapshot's bindings on top of an already-built draw list (parallel to the nodes).
/// Cost: one compare per binding plus a linear scan of at most MAX_VARS variables.
/// A channel that has an explicit override (a behavior wrote it) is left alone.
/// `ov` also supplies the sticky variable values, which win over the snapshot's.
pub fn apply_bindings(
    snap: &SceneSnapshot,
    idx: &SceneIndex,
    ov: &Overrides,
    hidden: &[bool],
    draw: &mut [proto::Rect],
) {
    use proto::scene::{BIND_BORDER, BIND_BORDER_WIDTH, BIND_FILL, BIND_RADIUS, CMP_EQ, CMP_GT, CMP_LT, CMP_NE};
    let vars = snap.vars();
    let var = |id: u32| -> f32 {
        ov.get(&(id, Prop::Var as u8))
            .copied()
            .or_else(|| vars.iter().find(|v| v.id == id).map(|v| v.value))
            .unwrap_or(0.0)
    };
    for b in snap.bindings() {
        let Some(&i) = idx.index_of.get(&b.node) else { continue };
        let Some(r) = draw.get_mut(i) else { continue };
        let x = var(b.var);
        let on = match b.cmp {
            CMP_EQ => x == b.rhs,
            CMP_NE => x != b.rhs,
            CMP_LT => x < b.rhs,
            CMP_GT => x > b.rhs,
            _ => continue,
        };
        let v = if on { b.then_v } else { b.else_v };
        let free = |code: u8| !ov.contains_key(&(b.node, code));
        match b.target {
            BIND_FILL => {
                for c in 0..4 {
                    if free(Prop::ColorR as u8 + c as u8) {
                        r.color[c] = s01(v[c]);
                    }
                }
            }
            BIND_BORDER => {
                for c in 0..4 {
                    if free(Prop::BorderR as u8 + c as u8) {
                        r.border_color[c] = s01(v[c]);
                    }
                }
            }
            BIND_BORDER_WIDTH if free(Prop::BorderWidth as u8) => r.border_width = sane(v[0]).min(1.0e4),
            BIND_RADIUS if free(Prop::Radius as u8) => r.radius = sane(v[0]).min(1.0e4),
            _ => {}
        }
        if hidden.get(i).copied().unwrap_or(false) {
            r.color[3] = 0.0;
            r.border_color[3] = 0.0;
        }
    }
}

fn base_style(nd: &WireNode, ov: &Overrides) -> Style {
    let mut s = Style {
        display: Display::Flex,
        flex_direction: if nd.direction == DIR_COLUMN { FlexDirection::Column } else { FlexDirection::Row },
        flex_wrap: if nd.wrap == 1 { FlexWrap::Wrap } else { FlexWrap::NoWrap },
        size: Size { width: dim(nd.width), height: dim(nd.height) },
        min_size: Size { width: lpa(nd.min_width), height: LengthPercentageAuto::auto() },
        max_size: Size { width: lpa(nd.max_width), height: LengthPercentageAuto::auto() },
        flex_basis: dim(nd.flex_basis),
        flex_grow: sane(nd.flex_grow),
        flex_shrink: sane(nd.flex_shrink),
        gap: Size { width: lp(nd.gap), height: lp(nd.gap) },
        padding: Rect {
            left: lp(nd.padding[0]),
            top: lp(nd.padding[1]),
            right: lp(nd.padding[2]),
            bottom: lp(nd.padding[3]),
        },
        ..Default::default()
    };
    s.align_items = match nd.align_items {
        1 => AlignItems::START,
        2 => AlignItems::CENTER,
        3 => AlignItems::END,
        _ => AlignItems::STRETCH,
    };
    s.justify_content = match nd.justify {
        1 => JustifyContent::CENTER,
        2 => JustifyContent::END,
        3 => JustifyContent::SPACE_BETWEEN,
        _ => JustifyContent::START,
    };
    if let Some(v) = ovr(ov, nd.id, Prop::Width) {
        s.size.width = Dimension::length(sane(v));
    }
    if let Some(v) = ovr(ov, nd.id, Prop::MinWidth) {
        s.min_size.width = LengthPercentageAuto::length(sane(v));
    }
    if let Some(v) = ovr(ov, nd.id, Prop::MaxWidth) {
        s.max_size.width = LengthPercentageAuto::length(sane(v));
    }
    if let Some(v) = ovr(ov, nd.id, Prop::Height) {
        s.size.height = Dimension::length(sane(v));
    }
    if let Some(v) = ovr(ov, nd.id, Prop::FlexBasis) {
        s.flex_basis = Dimension::length(sane(v));
    }
    if let Some(v) = ovr(ov, nd.id, Prop::FlexGrow) {
        s.flex_grow = sane(v);
    }
    if let Some(v) = ovr(ov, nd.id, Prop::Gap) {
        s.gap = Size { width: lp(v), height: lp(v) };
    }
    if let Some(v) = ovr(ov, nd.id, Prop::Padding) {
        s.padding = Rect { left: lp(v), top: lp(v), right: lp(v), bottom: lp(v) };
    }
    s
}

fn read_rect(tree: &Tree, n: TNode) -> Result<LRect, LayoutError> {
    let l = tree.layout(n).map_err(te)?;
    Ok(LRect { x: l.location.x, y: l.location.y, w: l.size.width, h: l.size.height })
}

fn definite(w: f32, h: f32) -> Size<AvailableSpace> {
    Size { width: AvailableSpace::Definite(w), height: AvailableSpace::Definite(h) }
}

// ---------------------------------------------------------------------------------------
// Full layout (worker)
// ---------------------------------------------------------------------------------------

/// Lay out the whole snapshot. The root fills `root_size` unless it declares a size.
pub fn full_layout(
    snap: &SceneSnapshot,
    idx: &SceneIndex,
    ov: &Overrides,
    root_size: (f32, f32),
) -> Result<Solved, LayoutError> {
    full_layout_text(snap, idx, ov, root_size, &[])
}

/// Lay out the whole snapshot. `texts` is parallel to the nodes (shorter or empty = no text).
pub fn full_layout_text(
    snap: &SceneSnapshot,
    idx: &SceneIndex,
    ov: &Overrides,
    root_size: (f32, f32),
    texts: &[Option<Arc<Shaped>>],
) -> Result<Solved, LayoutError> {
    let nodes = snap.nodes();
    let (rw, rh) = (sane(root_size.0), sane(root_size.1));
    let mut tree: Tree = TaffyTree::new();
    tree.disable_rounding();

    let mut tn: Vec<Option<TNode>> = vec![None; idx.n];
    for &i in idx.preorder.iter().rev() {
        let nd = &nodes[i];
        let mut style = base_style(nd, ov);
        if i == idx.root {
            if nd.width.kind == 0 && ovr(ov, nd.id, Prop::Width).is_none() {
                style.size.width = Dimension::length(rw);
            }
            if nd.height.kind == 0 && ovr(ov, nd.id, Prop::Height).is_none() {
                style.size.height = Dimension::length(rh);
            }
        }
        tn[i] = Some(match texts.get(i).and_then(|t| t.clone()) {
            Some(sh) if idx.children[i].is_empty() => tree.new_leaf_with_context(style, sh).map_err(te)?,
            _ => {
                let kids: Vec<TNode> =
                    idx.children[i].iter().map(|&c| tn[c].expect("children are built first")).collect();
                tree.new_with_children(style, &kids).map_err(te)?
            }
        });
    }

    let root = tn[idx.root].expect("root built");
    tree.compute_layout_with_measure(root, definite(rw, rh), |inputs, _, ctx, style| {
        taffy::compute_leaf_layout(inputs, style, |_, _| 0.0, |k, a| measure_cb(k, a, ctx))
    })
    .map_err(te)?;

    let mut out = Solved { rects: vec![LRect::default(); idx.n], texts: texts.to_vec() };
    out.texts.resize(idx.n, None);
    for i in 0..idx.n {
        out.rects[i] = read_rect(&tree, tn[i].expect("all built"))?;
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------
// Island (gesture relayout)
// ---------------------------------------------------------------------------------------

/// Style of an island node.
/// - fixed: size frozen at the last-solved value, no grow or shrink.
/// - frozen (interior only): the box keeps its own style and still flexes. Its content is no
///   longer in the tree, so an axis that would be sized from content (auto size, auto basis,
///   no grow, and it is the parent's main axis) is pinned to the last-solved size instead of
///   collapsing to 0. The parent's cross axis stretches, so it needs no pin.
/// - island root: keeps its last-solved size unless a program writes it, so while a lease is
///   active nothing inside can push siblings or ancestors around.
fn island_style(
    nd: &WireNode,
    frozen: bool,
    fixed: bool,
    is_root: bool,
    solved: LRect,
    parent_column: Option<bool>,
    ov: &Overrides,
) -> Style {
    let mut s = base_style(nd, ov);
    if fixed {
        s.size = Size { width: Dimension::length(sane(solved.w)), height: Dimension::length(sane(solved.h)) };
        s.flex_basis = Dimension::auto();
        s.flex_grow = 0.0;
        s.flex_shrink = 0.0;
    } else if is_root {
        if ovr(ov, nd.id, Prop::Width).is_none() {
            s.size.width = Dimension::length(sane(solved.w));
        }
        if ovr(ov, nd.id, Prop::Height).is_none() {
            s.size.height = Dimension::length(sane(solved.h));
        }
    } else if frozen {
        if let Some(col) = parent_column {
            let content_sized = nd.flex_basis.kind == 0 && sane(nd.flex_grow) == 0.0;
            if !col && nd.width.kind == 0 && content_sized && ovr(ov, nd.id, Prop::Width).is_none() {
                s.size.width = Dimension::length(sane(solved.w));
            }
            if col && nd.height.kind == 0 && content_sized && ovr(ov, nd.id, Prop::Height).is_none() {
                s.size.height = Dimension::length(sane(solved.h));
            }
        }
    }
    s
}

pub struct Island {
    tree: Tree,
    tn: Vec<TNode>,       // parallel to the scope's nodes (index 0 = root)
    wire: Vec<WireNode>,  // copies of the island's nodes
    frozen: Vec<bool>,
    fixed: Vec<bool>,
    parent_col: Vec<Option<bool>>, // is the parent a column container (None for the root)
    solved: Vec<LRect>,   // rects at lease start
    pos_of: HashMap<NodeId, usize>,
    base: Overrides,      // sticky overrides from earlier gestures
    overrides: Overrides, // base + what the running program wrote
    /// A layout-affecting property was written since the last `layout()`.
    dirty: bool,
    /// Current rects, relative to the parent, parallel to the scope's nodes.
    pub rects: Vec<LRect>,
}

impl Island {
    pub fn new(
        snap: &SceneSnapshot,
        idx: &SceneIndex,
        scope: &Scope,
        solved: &Solved,
        base: &Overrides,
    ) -> Result<Island, LayoutError> {
        let nodes = snap.nodes();
        let n = scope.nodes.len();
        let mut island_pos = vec![usize::MAX; idx.n];
        for (k, &i) in scope.nodes.iter().enumerate() {
            island_pos[i] = k;
        }
        let parent_col: Vec<Option<bool>> = scope
            .nodes
            .iter()
            .enumerate()
            .map(|(k, &i)| if k == 0 { None } else { idx.parent[i].map(|p| nodes[p].direction == DIR_COLUMN) })
            .collect();

        let mut tree: Tree = TaffyTree::new();
        tree.disable_rounding();
        let mut tn: Vec<Option<TNode>> = vec![None; n];
        for k in (0..n).rev() {
            let i = scope.nodes[k];
            let frozen = scope.frozen[k];
            let style = island_style(&nodes[i], frozen, scope.fixed_size[k], k == 0, solved.rects[i], parent_col[k], base);
            let kids: Vec<TNode> = if frozen {
                Vec::new()
            } else {
                idx.children[i].iter().map(|&c| tn[island_pos[c]].expect("children are built first")).collect()
            };
            tn[k] = Some(match solved.texts.get(i).and_then(|t| t.clone()) {
                Some(sh) if kids.is_empty() => tree.new_leaf_with_context(style, sh).map_err(te)?,
                _ => tree.new_with_children(style, &kids).map_err(te)?,
            });
        }

        let mut island = Island {
            tree,
            tn: tn.into_iter().map(|t| t.expect("all built")).collect(),
            wire: scope.nodes.iter().map(|&i| nodes[i]).collect(),
            frozen: scope.frozen.clone(),
            fixed: scope.fixed_size.clone(),
            parent_col,
            solved: scope.nodes.iter().map(|&i| solved.rects[i]).collect(),
            pos_of: scope.nodes.iter().enumerate().map(|(k, &i)| (nodes[i].id, k)).collect(),
            base: base.clone(),
            overrides: base.clone(),
            dirty: false,
            rects: vec![LRect::default(); n],
        };
        island.layout()?;
        Ok(island)
    }

    fn restyle(&mut self, k: usize) -> Result<(), LayoutError> {
        let style = island_style(
            &self.wire[k],
            self.frozen[k],
            self.fixed[k],
            k == 0,
            self.solved[k],
            self.parent_col[k],
            &self.overrides,
        );
        self.tree.set_style(self.tn[k], style).map_err(te)?;
        self.tree.mark_dirty(self.tn[k]).map_err(te)
    }

    /// Write a property. Unknown or frozen nodes are ignored (the validator already keeps
    /// programs away from them). Only layout properties restyle the Taffy node.
    pub fn needs_layout(&self) -> bool {
        self.dirty
    }

    pub fn set(&mut self, id: NodeId, prop: Prop, value: f32) -> Result<(), LayoutError> {
        let Some(&k) = self.pos_of.get(&id) else { return Ok(()) };
        if self.fixed[k] {
            return Ok(());
        }
        self.overrides.insert((id, prop as u8), if value.is_finite() { value } else { 0.0 });
        if prop.affects_layout() {
            self.dirty = true;
            self.restyle(k)
        } else {
            Ok(())
        }
    }

    /// Visual state of an island node (base overrides plus what the program wrote).
    pub fn look(&self, id: NodeId) -> Option<Look> {
        self.pos_of.get(&id).map(|&k| look(&self.wire[k], &self.overrides))
    }

    /// Drop everything the program wrote, back to the sticky base overrides.
    pub fn reset(&mut self) -> Result<(), LayoutError> {
        self.overrides = self.base.clone();
        for k in 0..self.tn.len() {
            self.restyle(k)?;
        }
        self.layout()
    }

    pub fn layout(&mut self) -> Result<(), LayoutError> {
        let root = self.solved[0];
        let id = self.wire[0].id;
        let w = sane(ovr(&self.overrides, id, Prop::Width).unwrap_or(root.w));
        let h = sane(ovr(&self.overrides, id, Prop::Height).unwrap_or(root.h));
        self.tree
            .compute_layout_with_measure(self.tn[0], definite(w, h), |inputs, _, ctx, style| {
                taffy::compute_leaf_layout(inputs, style, |_, _| 0.0, |k, a| measure_cb(k, a, ctx))
            })
            .map_err(te)?;
        for k in 0..self.tn.len() {
            self.rects[k] = read_rect(&self.tree, self.tn[k])?;
        }
        // the root stays where it was inside its parent
        self.rects[0].x = root.x;
        self.rects[0].y = root.y;
        self.dirty = false;
        Ok(())
    }

    pub fn rect(&self, id: NodeId) -> Option<LRect> {
        self.pos_of.get(&id).map(|&k| self.rects[k])
    }

    pub fn node_count(&self) -> usize {
        self.tn.len()
    }

    /// Visibility written by the running program or left by an earlier gesture, if any.
    pub fn visibility(&self, id: NodeId) -> Option<f32> {
        self.overrides.get(&(id, Prop::Visibility as u8)).copied()
    }
}
