//! What the last composed frame showed, for input and the queries of programs: what the user
//! sees is what takes input. It stays as it is until the next compose, whatever the workers
//! deliver meanwhile, so it shares the layouts it refers to with the region cache.
//!
//! Every node is in its slot here, not where it is translated or eased to. Skeletons are left
//! out: input on them goes to their region.

use super::{ladder::Rung, RegionCache};
use crate::layout::{intersect, Clip, LRect, Placed};
use crate::scene::{Edits, Handle, SceneVersion};
use crate::worker::RegionLayout;
use proto::{
    caps::{MAX_DEPTH, MAX_NODES, MAX_REGIONS},
    program::NodeId,
};
use std::{iter, sync::Arc};

/// A visible scaffold node or region.
struct Boxed {
    handle: Handle,
    end: u32, // the boxes from its own index up to here are its subtree
    rect: LRect,
    clip: Clip,
    content: Option<Content>,
}

struct Content {
    layout: Arc<RegionLayout>,
    states: usize, // where those of its nodes start
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Hidden, // with its subtree; also what is below a hidden node
    Inert,  // drawn, but takes no input: old content, and nodes that are gone
    Live,
}

/// A node on screen.
struct Spot {
    boxed: usize,
    node: usize, // in the content of that box, 0 is the box itself
    handle: Handle,
    rect: LRect,
    clip: Clip,
    live: bool,
}

impl Spot {
    fn takes(&self, x: f32, y: f32) -> bool {
        let (r, c) = (self.rect, self.clip);
        self.live
            && x >= r.x.max(c[0]) && x < (r.x + r.w).min(c[2])
            && y >= r.y.max(c[1]) && y < (r.y + r.h).min(c[3])
    }
}

pub struct View {
    boxes: Vec<Boxed>, // in paint order
    states: Vec<State>,
    /// Every region shows the order previews up to this revision.
    pub order: u64,
    open: Vec<(NodeId, usize)>,       // scratch: ancestors of the next box
    replaced: Vec<Arc<RegionLayout>>, // scratch
}

impl View {
    pub fn new() -> View {
        View {
            boxes: Vec::with_capacity(MAX_NODES),
            states: Vec::with_capacity(MAX_NODES),
            order: 0,
            open: Vec::with_capacity(MAX_DEPTH),
            replaced: Vec::with_capacity(MAX_REGIONS),
        }
    }

    /// Take over what `compose` has just shown, called with the same arguments.
    pub fn update(
        &mut self,
        scene: &SceneVersion,
        placed: &[Placed],
        cache: &RegionCache,
        edits: &Edits,
        retire: impl FnMut(Arc<RegionLayout>),
    ) {
        self.replaced.extend(self.boxes.drain(..).filter_map(|b| b.content).map(|c| c.layout));
        self.states.clear();
        let mut stale = false; // some region does not show the newest order previews
        for at in placed.iter().filter(|at| at.visible) {
            let Some(handle) = scene.handle(at.id) else { continue };
            let index = self.boxes.len();
            while self.open.last().is_some_and(|&(id, _)| id != at.parent) {
                self.close_last();
            }
            self.open.push((at.id, index));
            let shown = if at.region { cache.on_screen(handle) } else { None };
            stale |= at.region && shown.map_or(at.order != 0, |(_, layout)| layout.inputs.order != at.order);
            let content = shown.map(|(rung, layout)| {
                let states = self.add_states(scene, edits, layout, rung != Rung::ClipOld);
                Content { layout: layout.clone(), states }
            });
            self.boxes.push(Boxed { handle, end: 0, rect: at.rect, clip: at.clip, content });
        }
        while !self.open.is_empty() {
            self.close_last();
        }
        self.order = if stale { 0 } else { edits.order_rev() };
        // only now, as most are in use again
        self.replaced.drain(..).for_each(retire);
    }

    pub fn clear(&mut self, retire: impl FnMut(Arc<RegionLayout>)) {
        self.boxes.drain(..).filter_map(|b| b.content).map(|c| c.layout).for_each(retire);
    }

    /// End the subtree of the innermost open box.
    fn close_last(&mut self) {
        if let Some((_, i)) = self.open.pop() {
            self.boxes[i].end = self.boxes.len() as u32;
        }
    }

    fn add_states(&mut self, scene: &SceneVersion, edits: &Edits, layout: &RegionLayout, live: bool) -> usize {
        let first = self.states.len();
        self.states.resize(first + layout.nodes.len(), State::Hidden);
        let mut i = 1; // the state of the region itself is not used
        while i < layout.nodes.len() {
            let meta = layout.nodes[i];
            let current = scene.resolve(meta.handle);
            if current.is_some_and(|n| !edits.visible(meta.handle).unwrap_or(n.visible != 0)) {
                i = after(layout, i);
                continue;
            }
            self.states[first + i] = if live && current.is_some() { State::Live } else { State::Inert };
            i += 1;
        }
        first
    }

    fn spot(&self, boxed: usize, node: usize) -> Spot {
        let b = &self.boxes[boxed];
        match &b.content {
            Some(c) if node > 0 => {
                let r = &c.layout.rects[node];
                Spot {
                    boxed,
                    node,
                    handle: c.layout.nodes[node].handle,
                    rect: LRect { x: b.rect.x + r.x, y: b.rect.y + r.y, w: r.w, h: r.h },
                    clip: intersect(b.clip, b.rect),
                    live: self.states[c.states + node] == State::Live,
                }
            }
            _ => Spot { boxed, node: 0, handle: b.handle, rect: b.rect, clip: b.clip, live: true },
        }
    }

    /// The box and what is shown of its content, in paint order.
    fn spots_of(&self, boxed: usize) -> impl Iterator<Item = Spot> + '_ {
        let content = self.boxes[boxed].content.as_ref();
        let inside = content.into_iter().flat_map(move |c| {
            let shown = move |&i: &usize| self.states[c.states + i] != State::Hidden;
            (1..c.layout.nodes.len()).filter(shown)
        });
        iter::once(0).chain(inside).map(move |i| self.spot(boxed, i))
    }

    fn spots(&self) -> impl Iterator<Item = Spot> + '_ {
        (0..self.boxes.len()).flat_map(move |b| self.spots_of(b))
    }

    /// All nodes at the point that take input, in paint order.
    fn hits(&self, x: f32, y: f32) -> impl Iterator<Item = Spot> + '_ {
        // content is clipped to its box
        let boxes = (0..self.boxes.len()).filter(move |&b| self.spot(b, 0).takes(x, y));
        boxes.flat_map(move |b| self.spots_of(b)).filter(move |s| s.takes(x, y))
    }

    /// The topmost node at the point that takes input, then its ancestors, innermost first.
    pub fn path(&self, x: f32, y: f32) -> impl Iterator<Item = Handle> + '_ {
        self.hits(x, y).last().into_iter().flat_map(move |hit| {
            let (boxed, node) = (hit.boxed, hit.node);
            let inside = (1..=node).rev().filter_map(move |i| {
                let layout = &self.boxes[boxed].content.as_ref()?.layout;
                (after(layout, i) > node).then(|| layout.nodes[i].handle)
            });
            let boxes = (0..=boxed).rev().filter(move |&b| self.boxes[b].end as usize > boxed);
            inside.chain(boxes.map(move |b| self.boxes[b].handle))
        })
    }

    /// The topmost node at the point that takes input and is `wanted`.
    pub fn topmost(&self, x: f32, y: f32, wanted: impl Fn(Handle) -> bool) -> Option<Handle> {
        self.hits(x, y).map(|s| s.handle).filter(|&h| wanted(h)).last()
    }

    /// The topmost direct child of `container` at the point.
    pub fn child_at(&self, container: Handle, x: f32, y: f32) -> Option<Handle> {
        let Spot { boxed, node, .. } = self.spots().find(|s| s.live && s.handle == container)?;
        let b = &self.boxes[boxed];
        let mut found = None;
        if let Some(c) = &b.content {
            let end = after(&c.layout, node).min(c.layout.nodes.len());
            let mut i = node + 1;
            while i < end {
                let child = self.spot(boxed, i);
                if child.takes(x, y) {
                    found = Some(child.handle);
                }
                i = after(&c.layout, i);
            }
            return found;
        }
        let mut i = boxed + 1;
        while i < b.end as usize {
            let child = self.spot(i, 0);
            if child.takes(x, y) {
                found = Some(child.handle);
            }
            i = self.boxes[i].end as usize;
        }
        found
    }

    /// The slot of a node that takes input.
    pub fn rect(&self, node: Handle) -> Option<LRect> {
        self.spots().find(|s| s.live && s.handle == node).map(|s| s.rect)
    }

    /// The top left corner of a node's slot, also of one in old content.
    pub fn corner(&self, node: Handle) -> Option<(f32, f32)> {
        self.spots().find(|s| s.handle == node).map(|s| (s.rect.x, s.rect.y))
    }
}

/// The index after the subtree of node `i`.
fn after(layout: &RegionLayout, i: usize) -> usize {
    layout.nodes.get(i).map_or(0, |n| n.end as usize).max(i + 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{compose, DrawList};
    use crate::gfx::Rect;
    use crate::layout::Scaffold;
    use crate::scene::Change;
    use crate::worker::{ContentNode, Inputs};
    use proto::{
        program::NO_NODE,
        scene::{Commit, Patch, WireNode, FLAG_SKELETON, LAYOUT_COLUMN, LAYOUT_ROW},
    };

    fn fixed(id: NodeId, size: f32) -> WireNode {
        let mut node = WireNode::new(id, 1);
        (node.weight, node.min_size, node.max_size) = (0.0, size, size);
        node
    }

    /// A row of the regions 2 and 3, each 100 wide. 4 and 5 overlap in region 2, and 6 is in
    /// 4 but sticks out of it, and of the region.
    fn scene() -> SceneVersion {
        let mut root = WireNode::new(1, NO_NODE);
        root.layout = LAYOUT_ROW;
        let nodes =
            [root, fixed(2, 100.0), fixed(3, 100.0), WireNode::new(4, 2), WireNode::new(5, 2), WireNode::new(6, 4)];
        next(&SceneVersion::default(), nodes.map(|node| Patch::Insert { node, before: None, text: None }).to_vec())
    }

    fn next(scene: &SceneVersion, patches: Vec<Patch>) -> SceneVersion {
        scene.apply(&Commit { seq: scene.seq() + 1, ack_seq: 0, patches }).unwrap()
    }

    /// The layout of region 2, with 5 at `x`.
    fn content(scene: &SceneVersion, x: f32) -> Arc<RegionLayout> {
        let nodes = [(2, 4), (4, 3), (6, 3), (5, 4)].map(|(id, end)| ContentNode {
            handle: scene.handle(id).unwrap(),
            parent: scene.node(id).unwrap().parent,
            end,
        });
        let rects = [[0.0, 0.0, 100.0, 50.0], [10.0, 10.0, 50.0, 20.0], [20.0, 15.0, 100.0, 10.0], [x, 10.0, 30.0, 20.0]]
            .map(|[x, y, w, h]| Rect { x, y, w, h, ..Rect::default() });
        Arc::new(RegionLayout {
            handle: scene.handle(2).unwrap(),
            inputs: Inputs { rev: scene.revision(2).unwrap(), order: 0, w: 100.0, h: 50.0, scale: 1.0 },
            epoch: 0,
            nodes: nodes.to_vec(),
            rects: rects.to_vec(),
            glyphs: Default::default(),
        })
    }

    struct Frame {
        cache: RegionCache,
        view: View,
    }

    impl Frame {
        fn show(&mut self, scene: &SceneVersion, h: f32, edits: &Edits) {
            let mut solver = Scaffold::new();
            solver.solve(scene, (300.0, h), 1.0, edits);
            self.cache.update(scene, solver.placed(), 1.0, |_| {});
            compose(scene, solver.placed(), &mut self.cache, edits, 1.0, true, &mut DrawList::new());
            self.view.update(scene, solver.placed(), &self.cache, edits, |_| {});
        }

        fn path(&self, x: f32, y: f32) -> Vec<NodeId> {
            self.view.path(x, y).map(|h| h.id).collect()
        }
    }

    fn shown(scene: &SceneVersion) -> Frame {
        let mut frame = Frame { cache: RegionCache::new(), view: View::new() };
        frame.show(scene, 50.0, &Edits::default());
        frame.cache.accept(content(scene, 40.0), |_| {});
        frame.show(scene, 50.0, &Edits::default());
        frame
    }

    #[test]
    fn the_topmost_node_and_its_ancestors_take_input() {
        let scene = scene();
        let frame = shown(&scene);
        assert_eq!(frame.path(15.0, 12.0), [4, 2, 1]);
        assert_eq!(frame.path(25.0, 18.0), [6, 4, 2, 1]);
        assert_eq!(frame.path(45.0, 18.0), [5, 2, 1]); // later in paint order than 6
        assert_eq!(frame.path(90.0, 18.0), [6, 4, 2, 1]); // outside of 4, which does not clip
        assert_eq!(frame.path(110.0, 18.0), [3, 1]); // 6 is clipped to its region
        assert_eq!(frame.path(250.0, 18.0), [1]);
        assert!(frame.path(300.0, 18.0).is_empty());

        let id = |h: Option<Handle>| h.map(|h| h.id);
        let child = |container, x| id(frame.view.child_at(scene.handle(container).unwrap(), x, 18.0));
        assert_eq!([child(1, 45.0), child(1, 110.0), child(1, 250.0)], [Some(2), Some(3), None]);
        assert_eq!([child(2, 45.0), child(2, 25.0), child(2, 90.0)], [Some(5), Some(4), None]);
        assert_eq!([child(4, 45.0), child(6, 45.0), child(3, 110.0)], [Some(6), None, None]);
        assert_eq!(id(frame.view.topmost(45.0, 18.0, |h| h.id != 5)), Some(6));
        assert_eq!(id(frame.view.topmost(45.0, 18.0, |h| h.id == 3)), None);
        let rect = frame.view.rect(scene.handle(5).unwrap());
        assert_eq!(rect, Some(LRect { x: 40.0, y: 10.0, w: 30.0, h: 20.0 }));
    }

    #[test]
    fn hidden_nodes_and_nodes_that_are_gone_take_no_input() {
        let scene = scene();
        let mut frame = shown(&scene);
        let hide = |id, visible| {
            let mut edits = Edits::default();
            edits.frame(scene.handle(id).unwrap(), Change::Visible(visible));
            edits
        };
        frame.show(&scene, 50.0, &hide(5, false));
        assert_eq!(frame.path(45.0, 18.0), [6, 4, 2, 1]);
        frame.show(&scene, 50.0, &hide(4, false)); // with what is in it
        assert_eq!(frame.path(25.0, 18.0), [2, 1]);

        let mut node = *scene.node(5).unwrap();
        node.visible = 0;
        let hidden = next(&scene, vec![Patch::SetNode { node }]);
        frame.show(&hidden, 50.0, &Edits::default());
        assert_eq!(frame.path(45.0, 18.0), [6, 4, 2, 1]);
        frame.show(&hidden, 50.0, &hide(5, true)); // an edit shows it again
        assert_eq!(frame.path(45.0, 18.0), [5, 2, 1]);

        let gone = next(&scene, vec![Patch::Remove { node: 5 }]);
        frame.show(&gone, 50.0, &Edits::default()); // the previous layout still has it
        assert_eq!(frame.path(45.0, 18.0), [6, 4, 2, 1]);
    }

    #[test]
    fn old_content_and_skeletons_leave_input_to_the_region() {
        let scene = scene();
        let mut frame = shown(&scene);
        frame.show(&scene, 60.0, &Edits::default()); // another box: the old content, clipped
        assert_eq!(frame.path(45.0, 18.0), [2, 1]);
        let (region, card) = (scene.handle(2).unwrap(), scene.handle(5).unwrap());
        assert_eq!((frame.view.rect(card), frame.view.corner(card)), (None, Some((40.0, 10.0))));
        assert_eq!(frame.view.child_at(region, 45.0, 18.0), None);

        let mut skeleton = WireNode::new(7, 3);
        (skeleton.flags, skeleton.layout) = (FLAG_SKELETON, LAYOUT_COLUMN);
        let scene = next(&scene, vec![Patch::Insert { node: skeleton, before: None, text: None }]);
        frame.show(&scene, 50.0, &Edits::default());
        assert_eq!(frame.path(110.0, 18.0), [3, 1]);
    }

    #[test]
    fn translated_nodes_take_input_in_their_slot() {
        let scene = scene();
        let mut frame = shown(&scene);
        let mut edits = Edits::default();
        let card = scene.handle(4).unwrap();
        edits.frame(card, Change::At(150.0, 10.0));
        edits.frame(card, Change::Raise);
        frame.show(&scene, 50.0, &edits);
        assert_eq!(frame.path(15.0, 12.0), [4, 2, 1]);
        assert_eq!(frame.path(155.0, 12.0), [3, 1]);
        assert_eq!(frame.view.corner(card), Some((10.0, 10.0)));
    }

    #[test]
    fn new_layouts_count_from_the_next_frame_on() {
        let scene = scene();
        let mut frame = shown(&scene);
        let mut freed = 0;
        frame.cache.accept(content(&scene, 0.0), |old| freed += usize::from(Arc::into_inner(old).is_some()));
        assert_eq!(freed, 0); // still in use
        assert_eq!(frame.path(45.0, 18.0), [5, 2, 1]);
        frame.show(&scene, 50.0, &Edits::default());
        assert_eq!(frame.path(45.0, 18.0), [6, 4, 2, 1]);
        assert_eq!(frame.path(5.0, 18.0), [5, 2, 1]);
    }
}
