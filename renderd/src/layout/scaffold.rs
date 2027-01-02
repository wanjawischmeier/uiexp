//! Scaffold solve: a box for every scaffold node and region, on the render thread. One pass in
//! paint order. Sizes only flow downwards: no text, no measuring, and no allocation after
//! `Scaffold::new`. One solver serves all windows; they copy the result.

use super::{style::sane, LRect};
use crate::scene::{Edits, SceneVersion};
use proto::{
    caps::MAX_NODES,
    program::{NodeId, NO_NODE},
    scene::{WireNode, LAYOUT_COLUMN, LAYOUT_GRID, LAYOUT_ROW, LAYOUT_STACK},
};

/// Clip bounds: min x, min y, max x, max y.
pub type Clip = [f32; 4];

/// One child of a row or column. Fixed size: weight 0 and `min` is the size.
#[derive(Clone, Copy, Debug)]
pub struct Item {
    pub weight: f32,
    pub min: f32,
    pub max: f32,
}

impl Item {
    fn of(n: &WireNode) -> Item {
        Item { weight: n.weight, min: n.min_size, max: n.max_size }
    }

    fn size(&self, unit: f32) -> f32 {
        (self.weight * unit).min(self.max).max(self.min)
    }
}

/// Assumes validated items (see `apply`). `avail` is the parent size minus padding and gaps,
/// clamped to >= 0. Minimum sizes win over `avail`; the overflow is clipped.
pub fn distribute(avail: f32, items: &[Item], out: &mut [f32]) {
    let smallest = items.iter().map(|i| i.weight).filter(|w| *w > 0.0).fold(f32::INFINITY, f32::min);
    let (mut lo, mut hi) = (0.0, if smallest.is_finite() { avail / smallest } else { 0.0 });
    for _ in 0..32 {
        let mid = 0.5 * (lo + hi);
        if items.iter().map(|i| i.size(mid)).sum::<f32>() > avail {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    for (o, i) in out.iter_mut().zip(items) {
        *o = i.size(lo);
    }
}

/// A scaffold node or region on screen.
#[derive(Clone, Copy, Debug)]
pub struct Placed {
    pub id: NodeId,
    pub parent: NodeId, // with order previews applied
    pub order: u64,     // regions: of the order previews in the content
    pub rect: LRect,   // absolute, logical px
    pub clip: Clip,    // what `rect` is clipped to: the boxes of all ancestors
    pub visible: bool, // false if this node or an ancestor is hidden
    pub region: bool,
}

pub struct Scaffold {
    placed: Vec<Placed>,
    pending: Vec<Placed>,
    items: Vec<Item>,
    sizes: Vec<f32>,
}

impl Scaffold {
    pub fn new() -> Scaffold {
        Scaffold {
            placed: Vec::with_capacity(MAX_NODES),
            pending: Vec::with_capacity(MAX_NODES),
            items: Vec::with_capacity(MAX_NODES),
            sizes: Vec::with_capacity(MAX_NODES),
        }
    }

    /// The last solve, in paint order (preorder).
    pub fn placed(&self) -> &[Placed] {
        &self.placed
    }

    pub fn clear(&mut self) {
        self.placed.clear();
        self.pending.clear();
    }

    /// The root fills the window. Hidden subtrees are solved too, so showing them is instant.
    pub fn solve(&mut self, scene: &SceneVersion, window: (f32, f32), scale: f32, edits: &Edits) {
        self.clear();
        let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
        let Some((id, root)) = scene.root().and_then(|id| Some((id, scene.node(id)?))) else { return };
        let rect = snap(LRect { x: 0.0, y: 0.0, w: sane(window.0), h: sane(window.1) }, scale);
        self.pending.push(Placed {
            id,
            parent: NO_NODE,
            order: order_of(scene, edits, id, root),
            rect,
            clip: [0.0, 0.0, rect.w, rect.h],
            visible: shows(scene, edits, id, root),
            region: !root.is_scaffold(),
        });
        self.run(scene, scale, edits);
    }

    /// Solve the skeleton `id` inside the box of its region, within the region's padding.
    pub fn solve_skeleton(&mut self, scene: &SceneVersion, region: &Placed, id: NodeId, scale: f32, edits: &Edits) {
        self.clear();
        let (Some(parent), Some(node)) = (scene.node(region.id), scene.node(id)) else { return };
        self.pending.push(Placed {
            id,
            parent: region.id,
            order: 0,
            rect: snap(shrink(region.rect, parent.padding), scale),
            clip: intersect(region.clip, region.rect),
            visible: region.visible && shows(scene, edits, id, node),
            region: false,
        });
        self.run(scene, scale, edits);
    }

    fn run(&mut self, scene: &SceneVersion, scale: f32, edits: &Edits) {
        while let Some(next) = self.pending.pop() {
            if self.placed.len() >= MAX_NODES {
                break;
            }
            self.placed.push(next);
            if !next.region {
                self.place_children(scene, &next, scale, edits);
            }
        }
    }

    fn place_children(&mut self, scene: &SceneVersion, parent: &Placed, scale: f32, edits: &Edits) {
        let Some(node) = scene.node(parent.id) else { return };
        let ids = scene.children_with(parent.id, edits.reorders());
        let children = ids.iter().filter_map(|&id| Some((id, scene.node(id)?)));
        let inner = shrink(parent.rect, node.padding);
        let gap = sane(node.gap);
        let clip = intersect(parent.clip, parent.rect);
        let (visible, parent) = (parent.visible, parent.id);
        let place = |id: NodeId, child: &WireNode, rect: LRect| Placed {
            id,
            parent,
            order: order_of(scene, edits, id, child),
            rect: snap(rect, scale),
            clip,
            visible: visible && shows(scene, edits, id, child),
            region: !child.is_scaffold(),
        };
        let first = self.pending.len();
        match node.layout {
            LAYOUT_ROW | LAYOUT_COLUMN => {
                let row = node.layout == LAYOUT_ROW;
                self.items.clear();
                self.items.extend(children.clone().map(|(id, n)| {
                    match scene.handle(id).and_then(|h| edits.size(h)) {
                        Some(size) => Item { weight: 0.0, min: sane(size), max: sane(size) },
                        None => Item::of(n),
                    }
                }));
                self.sizes.clear();
                self.sizes.resize(self.items.len(), 0.0);
                let total = if row { inner.w } else { inner.h };
                let gaps = gap * self.items.len().saturating_sub(1) as f32;
                distribute((total - gaps).max(0.0), &self.items, &mut self.sizes);
                let mut at = if row { inner.x } else { inner.y };
                for ((id, child), &size) in children.zip(&self.sizes) {
                    let rect = if row {
                        LRect { x: at, w: size, ..inner }
                    } else {
                        LRect { y: at, h: size, ..inner }
                    };
                    self.pending.push(place(id, child, rect));
                    at += size + gap;
                }
            }
            LAYOUT_GRID => {
                let (min_w, h) = (sane(node.cell_min_width).max(1.0), sane(node.cell_height));
                let cols = (((inner.w + gap) / (min_w + gap)) as usize).max(1);
                let w = ((inner.w - gap * (cols - 1) as f32) / cols as f32).max(0.0);
                for (i, (id, child)) in children.enumerate() {
                    let rect = LRect {
                        x: inner.x + (i % cols) as f32 * (w + gap),
                        y: inner.y + (i / cols) as f32 * (h + gap),
                        w,
                        h,
                    };
                    self.pending.push(place(id, child, rect));
                }
            }
            LAYOUT_STACK => {
                for (id, child) in children {
                    self.pending.push(place(id, child, shrink(inner, child.inset)));
                }
            }
            _ => {}
        }
        self.pending[first..].reverse(); // popped from the back: first child first
    }
}

fn shows(scene: &SceneVersion, edits: &Edits, id: NodeId, node: &WireNode) -> bool {
    scene.handle(id).and_then(|h| edits.visible(h)).unwrap_or(node.visible != 0)
}

fn order_of(scene: &SceneVersion, edits: &Edits, id: NodeId, node: &WireNode) -> u64 {
    match scene.handle(id) {
        Some(handle) if !node.is_scaffold() => edits.order_key(handle),
        _ => 0,
    }
}

fn shrink(r: LRect, edges: [f32; 4]) -> LRect {
    let [left, top, right, bottom] = edges.map(sane);
    LRect {
        x: r.x + left,
        y: r.y + top,
        w: (r.w - left - right).max(0.0),
        h: (r.h - top - bottom).max(0.0),
    }
}

pub fn intersect(c: Clip, r: LRect) -> Clip {
    let (x0, y0) = (c[0].max(r.x), c[1].max(r.y));
    [x0, y0, c[2].min(r.x + r.w).max(x0), c[3].min(r.y + r.h).max(y0)]
}

/// Round the edges to physical pixels, so neighbours stay adjacent and text stays crisp.
fn snap(r: LRect, scale: f32) -> LRect {
    let s = |v: f32| (v * scale).round() / scale;
    let (x, y) = (s(r.x), s(r.y));
    LRect { x, y, w: s(r.x + r.w) - x, h: s(r.y + r.h) - y }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::scene::{Commit, Patch};

    fn scene(nodes: Vec<WireNode>) -> SceneVersion {
        let patches = nodes.into_iter().map(|node| Patch::Insert { node, before: None, text: None }).collect();
        SceneVersion::default().apply(&Commit { seq: 1, ack_seq: 0, patches }).unwrap()
    }

    fn node(id: NodeId, parent: NodeId, edit: fn(&mut WireNode)) -> WireNode {
        let mut n = WireNode::new(id, parent);
        edit(&mut n);
        n
    }

    fn fixed(n: &mut WireNode, size: f32) {
        (n.weight, n.min_size, n.max_size) = (0.0, size, size);
    }

    fn check(items: &[Item], avail: f32, want: &[f32]) {
        let mut out = vec![0.0; items.len()];
        distribute(avail, items, &mut out);
        assert!(out.iter().zip(want).all(|(a, b)| (a - b).abs() < 0.01), "{out:?} != {want:?}");
    }

    #[test]
    fn distributes_fixed_weighted_and_bounded_items() {
        let fix = |v| Item { weight: 0.0, min: v, max: v };
        let fill = |weight| Item { weight, min: 0.0, max: 1.0e6 };
        check(&[fix(100.0), fill(1.0), fill(3.0)], 500.0, &[100.0, 100.0, 300.0]);
        check(&[Item { max: 50.0, ..fill(1.0) }, fill(1.0)], 200.0, &[50.0, 150.0]);
        check(&[Item { min: 150.0, ..fill(1.0) }, fill(1.0)], 200.0, &[150.0, 50.0]);
        check(&[fix(100.0), fix(100.0)], 50.0, &[100.0, 100.0]);
        check(&[fill(1.0)], 0.0, &[0.0]);
    }

    #[test]
    fn solves_nested_scaffolds() {
        let s = scene(vec![
            node(1, NO_NODE, |n| n.layout = LAYOUT_COLUMN),
            node(2, 1, |n| fixed(n, 48.0)),
            node(3, 1, |n| n.layout = LAYOUT_ROW),
            node(4, 3, |n| {
                fixed(n, 200.0);
                n.visible = 0;
            }),
            node(5, 3, |n| n.layout = LAYOUT_STACK),
            node(6, 5, |n| n.inset = [10.0; 4]),
            node(7, 5, |n| {
                n.layout = LAYOUT_GRID;
                (n.cell_min_width, n.cell_height, n.gap) = (200.0, 40.0, 10.0);
            }),
            node(8, 7, |_| {}),
            node(9, 7, |_| {}),
            node(10, 7, |_| {}),
            node(11, 7, |_| {}),
        ]);
        let mut solver = Scaffold::new();
        solver.solve(&s, (800.0, 600.0), 1.0, &Edits::default());
        let placed = solver.placed();
        assert_eq!(placed.iter().map(|p| p.id).collect::<Vec<_>>(), (1..=11).collect::<Vec<_>>());
        let rect = |id: NodeId| {
            let r = placed[id as usize - 1].rect;
            (r.x, r.y, r.w, r.h)
        };
        assert_eq!(rect(2), (0.0, 0.0, 800.0, 48.0));
        assert_eq!(rect(3), (0.0, 48.0, 800.0, 552.0));
        assert_eq!(rect(4), (0.0, 48.0, 200.0, 552.0));
        assert_eq!(rect(5), (200.0, 48.0, 600.0, 552.0));
        assert_eq!(rect(6), (210.0, 58.0, 580.0, 532.0));
        assert_eq!(rect(8), (200.0, 48.0, 295.0, 40.0));
        assert_eq!(rect(9), (505.0, 48.0, 295.0, 40.0));
        assert_eq!(rect(11), (505.0, 98.0, 295.0, 40.0));
        assert_eq!(placed.iter().filter(|p| p.region).map(|p| p.id).collect::<Vec<_>>(), [2, 4, 6, 8, 9, 10, 11]);
        assert!(!placed[3].visible && placed[4].visible);
    }

    #[test]
    fn overflow_is_clipped_to_the_parent() {
        let s = scene(vec![
            node(1, NO_NODE, |n| n.layout = LAYOUT_ROW),
            node(2, 1, |n| fixed(n, 100.0)),
            node(3, 1, |n| fixed(n, 100.0)),
        ]);
        let mut solver = Scaffold::new();
        solver.solve(&s, (150.0, 50.0), 1.0, &Edits::default());
        let last = solver.placed()[2];
        assert_eq!((last.rect.x, last.rect.w), (100.0, 100.0));
        assert_eq!(intersect(last.clip, last.rect), [100.0, 0.0, 150.0, 50.0]);
    }
}
