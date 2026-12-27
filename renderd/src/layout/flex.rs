use super::*;
use super::style::*;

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

#[allow(dead_code)] // the message is read through Debug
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

#[cfg(test)]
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

#[cfg(test)]
mod tests {
    use super::*;
    use sdk::{Len, NodeSpec, SceneBuilder, NO_NODE};

    fn close(a: f32, b: f32) {
        assert!((a - b).abs() < 0.01, "{a} != {b}");
    }

    // window(1) 800x600 -> row(2) -> [left(3) 300px, divider(4) 8px, right(5) fills -> cards 6, 7]
    fn divider_scene() -> Box<SceneSnapshot> {
        let mut s = SceneBuilder::new();
        s.node(NodeSpec::new(1, NO_NODE).size(Len::px(800.0), Len::px(600.0)))
            .node(NodeSpec::new(2, 1).size(Len::px(800.0), Len::px(600.0)))
            .node(NodeSpec::new(3, 2).width(Len::px(300.0)).shrink(0.0))
            .node(NodeSpec::new(4, 2).width(Len::px(8.0)).shrink(0.0))
            .node(NodeSpec::new(5, 2).grow(1.0).basis(Len::px(0.0)))
            .node(NodeSpec::new(6, 5).size(Len::px(50.0), Len::px(50.0)))
            .node(NodeSpec::new(7, 5).size(Len::px(50.0), Len::px(50.0)));
        s.finish().unwrap()
    }

    #[test]
    fn full_layout_of_the_divider_scene() {
        let snap = divider_scene();
        let idx = SceneIndex::build(&snap).unwrap();
        let s = full_layout(&snap, &idx, &Overrides::new(), (800.0, 600.0)).unwrap();
        let r = |id: u32| s.rects[idx.index_of[&id]];
        assert_eq!((r(3).x, r(3).w, r(3).h), (0.0, 300.0, 600.0));
        assert_eq!((r(4).x, r(4).w), (300.0, 8.0));
        close(r(5).x, 308.0);
        close(r(5).w, 492.0);
    }

    #[test]
    fn layout_survives_hostile_values() {
        let mut snap = divider_scene();
        snap.nodes[2].width = Len::px(f32::NAN);
        snap.nodes[3].height = Len::percent(1.0e30);
        snap.nodes[4].flex_grow = -5.0;
        snap.nodes[4].padding = [f32::INFINITY; 4];
        let idx = SceneIndex::build(&snap).unwrap();
        let s = full_layout(&snap, &idx, &Overrides::new(), (800.0, 600.0)).unwrap();
        assert!(s.rects.iter().all(|r| r.x.is_finite() && r.y.is_finite() && r.w.is_finite() && r.h.is_finite()));
    }
}
