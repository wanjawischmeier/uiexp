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

/// A rect relative to its parent.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// Solved layout, parallel to the flattened scene.
#[derive(Clone, Debug, Default)]
pub struct Solved {
    pub rects: Vec<LRect>,
    /// The shaped runs this layout was measured with (None = not text).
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

fn read_rect(tree: &Tree, n: TNode) -> Result<LRect, LayoutError> {
    let l = tree.layout(n).map_err(te)?;
    Ok(LRect { x: l.location.x, y: l.location.y, w: l.size.width, h: l.size.height })
}

fn definite(w: f32, h: f32) -> Size<AvailableSpace> {
    Size { width: AvailableSpace::Definite(w), height: AvailableSpace::Definite(h) }
}

/// Lay out one region. `size` is the box of the root and is binding. `texts` is parallel to
/// the nodes (shorter or empty = no text).
pub fn layout_region(
    scene: &FlatScene,
    size: (f32, f32),
    texts: &[Option<Arc<Shaped>>],
) -> Result<Solved, LayoutError> {
    let n = scene.nodes.len();
    if n == 0 {
        return Ok(Solved::default());
    }
    let (rw, rh) = (sane(size.0), sane(size.1));
    let mut tree: Tree = TaffyTree::new();
    tree.disable_rounding();

    let mut tn: Vec<Option<TNode>> = vec![None; n];
    for i in (0..n).rev() {
        let nd = scene.nodes[i];
        let mut style = base_style(nd);
        if i == 0 {
            style.size = Size { width: Dimension::length(rw), height: Dimension::length(rh) };
            style.min_size = Size { width: LengthPercentageAuto::auto(), height: LengthPercentageAuto::auto() };
            style.max_size = Size { width: LengthPercentageAuto::auto(), height: LengthPercentageAuto::auto() };
        } else if scene.parent[i].is_some_and(|p| scene.nodes[p].layout == LAYOUT_PLACED) {
            placed_style(&mut style, nd.place);
        }
        tn[i] = Some(match texts.get(i).and_then(|t| t.clone()) {
            Some(sh) if scene.children[i].is_empty() => tree.new_leaf_with_context(style, sh).map_err(te)?,
            _ => {
                let kids: Vec<TNode> =
                    scene.children[i].iter().map(|&c| tn[c].expect("children are built first")).collect();
                tree.new_with_children(style, &kids).map_err(te)?
            }
        });
    }

    let root = tn[0].expect("root built");
    tree.compute_layout_with_measure(root, definite(rw, rh), |inputs, _, ctx, style| {
        taffy::compute_leaf_layout(inputs, style, |_, _| 0.0, |k, a| measure_cb(k, a, ctx))
    })
    .map_err(te)?;

    let mut out = Solved { rects: vec![LRect::default(); n], texts: texts.to_vec() };
    out.texts.resize(n, None);
    for i in 0..n {
        out.rects[i] = read_rect(&tree, tn[i].expect("all built"))?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::SceneVersion;
    use proto::program::{NodeId, NO_NODE};
    use proto::scene::{Commit, Patch};

    fn close(a: f32, b: f32) {
        assert!((a - b).abs() < 0.01, "{a} != {b}");
    }

    // window(1) 800x600 -> row(2) -> [left(3) 300px, divider(4) 8px, right(5) fills -> cards 6, 7]
    fn divider_scene(hostile: bool) -> SceneVersion {
        let spec: [(NodeId, NodeId); 7] = [(1, NO_NODE), (2, 1), (3, 2), (4, 2), (5, 2), (6, 5), (7, 5)];
        let patches = spec.iter().map(|&(id, parent)| {
            let mut n = WireNode::new(id, parent);
            match id {
                1 | 2 => (n.width, n.height) = (Len::px(800.0), Len::px(600.0)),
                3 => (n.width, n.flex_shrink) = (Len::px(300.0), 0.0),
                4 => (n.width, n.flex_shrink) = (Len::px(8.0), 0.0),
                5 => (n.flex_grow, n.flex_basis) = (1.0, Len::px(0.0)),
                _ => (n.width, n.height) = (Len::px(50.0), Len::px(50.0)),
            }
            if hostile {
                match id {
                    3 => n.width = Len::px(f32::NAN),
                    4 => n.height = Len::percent(1.0e30),
                    5 => (n.flex_grow, n.padding) = (-5.0, [f32::INFINITY; 4]),
                    _ => {}
                }
            }
            Patch::Insert { node: n, before: None, text: None }
        }).collect();
        SceneVersion::default().apply(&Commit { seq: 1, ack_seq: 0, patches }).unwrap()
    }

    #[test]
    fn full_layout_of_the_divider_scene() {
        let scene = divider_scene(false);
        let flat = scene.flatten_from(1);
        let s = layout_region(&flat, (800.0, 600.0), &[]).unwrap();
        let r = |id: NodeId| s.rects[flat.nodes.iter().position(|n| n.id == id).unwrap()];
        assert_eq!((r(3).x, r(3).w, r(3).h), (0.0, 300.0, 600.0));
        assert_eq!((r(4).x, r(4).w), (300.0, 8.0));
        close(r(5).x, 308.0);
        close(r(5).w, 492.0);
    }

    #[test]
    fn layout_survives_hostile_values() {
        let scene = divider_scene(true);
        let s = layout_region(&scene.flatten_from(1), (800.0, 600.0), &[]).unwrap();
        assert!(s.rects.iter().all(|r| r.x.is_finite() && r.y.is_finite() && r.w.is_finite() && r.h.is_finite()));
    }
}
