//! Builds the draw list: scaffold boxes, with each region's content moved into its box and
//! clipped to it, or the region's fallback. Paint and visibility come from the newest scene,
//! so they don't wait for the worker. Cost is bounded by MAX_RECTS rects and MAX_GLYPHS glyphs.

use super::{ladder::Rung, RegionCache};
use crate::gfx::{rgba8, Entry, Instance, Rect, MAX_ENTRIES, MAX_QUADS, MAX_RECTS, NO_CLIP};
use crate::layout::{intersect, Clip, Placed, Scaffold};
use crate::scene::{Edits, Handle, SceneVersion};
use crate::text::{Glyph, GlyphList, TextRun, MAX_GLYPHS};
use crate::worker::RegionLayout;
use proto::{
    caps::{MAX_DEPTH, MAX_NODES, MAX_TEXTS},
    program::NodeId,
    scene::{WireNode, FLAG_EASE},
};
use std::{collections::HashMap, time::Instant};

/// Drawn over old content that is clipped to a new box: it can't be interacted with.
const BARRIER: [f32; 4] = [0.45, 0.5, 0.65, 0.3];

/// What a rect of the draw list stands for. Hidden nodes are not in the list.
#[derive(Clone, Copy, Debug)]
pub struct Shown {
    pub handle: Handle,
    pub end: u32,   // the node and its subtree are the rects from its own index up to here
    pub live: bool, // false for old or placeholder content, which takes no input
}

/// How a node is drawn away from its slot.
#[derive(Clone, Copy, Default)]
struct Lift {
    dx: f32,
    dy: f32,
    raised: bool,
    base: Option<Clip>, // clip of the lifted subtree it belongs to
}

/// The time constant of position easing.
const EASE_SECONDS: f32 = 0.05;

/// Where a child of an easing container was drawn at the last compose.
#[derive(Clone, Copy)]
struct Ease {
    container: Handle,
    slot: (f32, f32),   // relative to the container
    at: (f32, f32),     // the slot, on screen
    offset: (f32, f32), // from the slot to where the node was drawn
    raised: bool,
    dragged: bool,      // by a translate, which decides where it is drawn
    pass: u64,
}

/// The composed frame: every node in its slot, which is what input and queries see, and the
/// instances to draw, some of them elsewhere. Reused, so composing does not allocate.
pub struct DrawList {
    pub rects: Vec<Rect>,
    pub nodes: Vec<Shown>, // parallel to `rects`
    pub glyphs: GlyphList,
    pub order: u64, // every region shows the order previews up to this revision
    instances: Vec<Instance>, // in paint order
    entries: Vec<Entry>,      // the position table they refer to
    lifts: Vec<Lift>,         // parallel to `rects`
    open: Vec<(NodeId, usize)>, // ancestors of the next node, with their index
    skeleton: Scaffold,         // scratch for solving skeletons
    eases: HashMap<Handle, Ease>,
    now: Option<Instant>,   // of this compose
    eased: Option<Instant>, // of the last one
    moving: bool,           // something is on its way to its slot
    pass: u64,
}

impl DrawList {
    pub fn new() -> DrawList {
        DrawList {
            skeleton: Scaffold::new(),
            eases: HashMap::with_capacity(MAX_NODES),
            now: None,
            eased: None,
            moving: false,
            pass: 0,
            open: Vec::with_capacity(2 * MAX_DEPTH),
            rects: Vec::with_capacity(MAX_RECTS),
            nodes: Vec::with_capacity(MAX_RECTS),
            glyphs: GlyphList {
                glyphs: Vec::with_capacity(MAX_GLYPHS),
                runs: Vec::with_capacity(MAX_TEXTS),
            },
            order: 0,
            instances: Vec::with_capacity(MAX_QUADS),
            entries: Vec::with_capacity(MAX_ENTRIES),
            lifts: Vec::with_capacity(MAX_RECTS),
        }
    }

    pub fn clear(&mut self) {
        self.rects.clear();
        self.nodes.clear();
        self.open.clear();
        self.glyphs.glyphs.clear();
        self.glyphs.runs.clear();
        self.order = 0;
    }

    /// The time the next `compose` is for. Without one, nothing moves on.
    pub fn set_time(&mut self, now: Instant) {
        self.now = Some(now);
    }

    /// Whether the next frame will look different by itself.
    pub fn moving(&self) -> bool {
        self.moving
    }

    /// What to draw, and the position table for it.
    pub fn output(&self) -> (&[Instance], &[Entry]) {
        (&self.instances, &self.entries)
    }

    /// Offset the children of easing containers from their slots, towards where they were.
    fn ease(&mut self, scene: &SceneVersion, edits: &Edits) {
        let dt = match (self.eased, self.now) {
            (Some(last), Some(now)) => now.saturating_duration_since(last).as_secs_f32(),
            _ => 0.0,
        };
        self.eased = self.now;
        let keep = (-dt / EASE_SECONDS).exp();
        self.pass += 1;
        self.moving = false;
        for i in 0..self.nodes.len() {
            let container = self.nodes[i].handle;
            if !scene.resolve(container).is_some_and(|n| n.flags & FLAG_EASE != 0) {
                continue;
            }
            let mut c = i + 1;
            while c < self.nodes[i].end as usize {
                let end = (self.nodes[c].end as usize).max(c + 1);
                // the barrier has the region's own handle
                if self.nodes[c].handle != container {
                    self.ease_child(i, c, end, keep, edits);
                }
                c = end;
            }
        }
        let pass = self.pass;
        self.eases.retain(|_, e| e.pass == pass);
    }

    /// The child at `c` of the container at `i`. Its subtree ends at `end`.
    fn ease_child(&mut self, i: usize, c: usize, end: usize, keep: f32, edits: &Edits) {
        let (slot, origin) = (self.rects[c], self.rects[i]);
        let (handle, container) = (self.nodes[c].handle, self.nodes[i].handle);
        let rel = (slot.x - origin.x, slot.y - origin.y);
        let dragged = edits.position(handle);
        let last = self.eases.get(&handle).copied();
        let mut offset = match (dragged, last) {
            (Some((x, y)), _) => (x - slot.x, y - slot.y),
            (None, Some(e)) => {
                // relative to the container, so that moving it as a whole is not eased
                let was = if e.container == container {
                    (e.slot.0 - rel.0, e.slot.1 - rel.1)
                } else {
                    (e.at.0 - slot.x, e.at.1 - slot.y)
                };
                // a drag may have rested for a while: the way back starts now
                let keep = if e.dragged { 1.0 } else { keep };
                (was.0 + e.offset.0 * keep, was.1 + e.offset.1 * keep)
            }
            (None, None) => (0.0, 0.0),
        };
        if dragged.is_none() && offset.0.abs() < 0.5 && offset.1.abs() < 0.5 {
            offset = (0.0, 0.0);
        }
        let raised = match dragged {
            Some(_) => edits.raised(handle),
            None => offset != (0.0, 0.0) && last.is_some_and(|e| e.raised),
        };
        let at = (slot.x, slot.y);
        let pass = self.pass;
        let ease = Ease { container, slot: rel, at, offset, raised, dragged: dragged.is_some(), pass };
        self.eases.insert(handle, ease);
        if dragged.is_none() && offset != (0.0, 0.0) {
            self.moving = true;
            for lift in &mut self.lifts[c..end] {
                lift.dx += offset.0;
                lift.dy += offset.1;
                lift.raised |= raised;
                lift.base.get_or_insert(slot.clip);
            }
        }
    }

    /// Work out where easing, translate and raise have nodes drawn. Slots stay as they are.
    fn lift(&mut self, scene: &SceneVersion, edits: &Edits) {
        self.lifts.clear();
        self.lifts.resize(self.nodes.len(), Lift::default());
        self.ease(scene, edits);
        if !edits.lifts() {
            return;
        }
        // outer subtrees come first, so inner ones override them
        for (i, shown) in self.nodes.iter().enumerate() {
            let (to, raised) = (edits.position(shown.handle), edits.raised(shown.handle));
            if to.is_none() && !raised {
                continue;
            }
            let slot = self.rects[i];
            for lift in &mut self.lifts[i..shown.end as usize] {
                if let Some((x, y)) = to {
                    (lift.dx, lift.dy) = (x - slot.x, y - slot.y);
                }
                lift.raised |= raised;
                lift.base.get_or_insert(slot.clip);
            }
        }
    }

    /// Write the instances: every node and then its glyphs, in paint order, raised ones last.
    fn emit(&mut self, scale: f32) {
        // on physical pixels, like the glyphs in their slots
        let snap = |v: f32| if scale > 0.0 { (v * scale).round() / scale } else { v };
        self.instances.clear();
        self.entries.clear();
        for raised in [false, true] {
            let mut runs = self.glyphs.runs.iter().peekable();
            for (i, (rect, lift)) in self.rects.iter().zip(&self.lifts).enumerate() {
                let run = runs.next_if(|run| run.node as usize == i);
                if lift.raised != raised {
                    continue;
                }
                let lift = Lift { dx: snap(lift.dx), dy: snap(lift.dy), ..*lift };
                let entry = enter(&mut self.entries, rect.clip, &lift);
                self.instances.push(Instance::rect(rect, entry));
                let Some(run) = run else { continue };
                let entry = enter(&mut self.entries, run.clip, &lift);
                let color = rgba8(run.color);
                let glyphs = &self.glyphs.glyphs[run.start as usize..run.end as usize];
                self.instances.extend(glyphs.iter().map(|g| Instance::glyph(g, color, entry)));
            }
        }
    }

    /// Append a node in paint order (preorder). False if the list is full.
    fn push(&mut self, handle: Handle, parent: NodeId, rect: Rect, live: bool) -> bool {
        if self.rects.len() >= MAX_RECTS {
            return false;
        }
        while self.open.last().is_some_and(|&(id, _)| id != parent) {
            self.close(self.open.len() - 1);
        }
        self.open.push((handle.id, self.rects.len()));
        self.rects.push(rect);
        self.nodes.push(Shown { handle, end: 0, live });
        true
    }

    /// End the subtrees of all open nodes above `depth`.
    fn close(&mut self, depth: usize) {
        let end = self.rects.len() as u32;
        for (_, i) in self.open.drain(depth.min(self.open.len())..) {
            self.nodes[i].end = end;
        }
    }
}

/// The index of the entry for something with this lift and clip. Neighbours mostly share one.
fn enter(entries: &mut Vec<Entry>, clip: Clip, lift: &Lift) -> usize {
    let entry = Entry::new([lift.dx, lift.dy], moved(clip, lift));
    if entries.last() != Some(&entry) {
        entries.push(entry);
    }
    entries.len() - 1
}

/// The clip of a lifted rect. What clipped the whole subtree stays where it is, or goes if
/// the subtree is raised; clips inside the subtree move along.
fn moved(clip: Clip, lift: &Lift) -> Clip {
    let Some(base) = lift.base else { return clip };
    let outer = if lift.raised { NO_CLIP } else { base };
    if clip == base {
        return outer;
    }
    let (x0, y0) = ((clip[0] + lift.dx).max(outer[0]), (clip[1] + lift.dy).max(outer[1]));
    [x0, y0, (clip[2] + lift.dx).min(outer[2]).max(x0), (clip[3] + lift.dy).min(outer[3]).max(y0)]
}

/// A scaffold-placed box in the paint of the newest scene and the pending edits.
fn paint(node: &WireNode, at: &Placed, edits: &Edits, handle: Handle) -> Rect {
    let mut rect = Rect {
        x: at.rect.x, y: at.rect.y, w: at.rect.w, h: at.rect.h,
        color: node.color,
        radius: node.radius,
        border_width: node.border_width,
        border_color: node.border_color,
        clip: at.clip,
    };
    repaint(&mut rect, edits, handle);
    rect
}

fn repaint(rect: &mut Rect, edits: &Edits, handle: Handle) {
    if let Some(color) = edits.color(handle) {
        rect.color = color;
    }
    if let Some(color) = edits.border_color(handle) {
        rect.border_color = color;
    }
}

/// `placed` must be the scaffold solve of `scene`.
pub fn compose(
    scene: &SceneVersion,
    placed: &[Placed],
    cache: &mut RegionCache,
    edits: &Edits,
    scale: f32,
    settled: bool, // input has settled: regions may leave their fallback
    out: &mut DrawList,
) {
    out.clear();
    let mut stale = false; // some region does not show the newest order previews
    for at in placed {
        if !at.visible {
            continue;
        }
        let (Some(node), Some(handle)) = (scene.node(at.id), scene.handle(at.id)) else { continue };
        if !out.push(handle, at.parent, paint(node, at, edits, handle), true) {
            break;
        }
        if !at.region {
            continue;
        }
        let skeleton = scene.skeleton(at.id);
        // what a region adds must not stay open: old content can name nodes that have moved
        let depth = out.open.len();
        let (rung, content) = cache.choose(handle, node.fallback, skeleton.is_some(), settled);
        stale |= content.map_or(at.order != 0, |c| c.inputs.order != at.order);
        match (rung, content) {
            (rung, Some(content)) => {
                let old = rung == Rung::ClipOld;
                append(scene, content, at, !old, edits, out);
                if old {
                    out.close(depth);
                    // carries the region's handle: input on it goes to the region itself
                    let barrier = Rect {
                        color: BARRIER,
                        border_width: 0.0,
                        border_color: [0.0; 4],
                        ..paint(node, at, edits, handle)
                    };
                    out.push(handle, at.id, barrier, true);
                }
            }
            (Rung::Skeleton, None) => {
                let Some(id) = skeleton else { continue };
                out.skeleton.solve_skeleton(scene, at, id, scale, edits);
                for i in 0..out.skeleton.placed().len() {
                    let boxed = out.skeleton.placed()[i];
                    if !boxed.visible {
                        continue;
                    }
                    let (Some(node), Some(handle)) = (scene.node(boxed.id), scene.handle(boxed.id)) else {
                        continue;
                    };
                    if !out.push(handle, boxed.parent, paint(node, &boxed, edits, handle), false) {
                        break;
                    }
                }
            }
            _ => {}
        }
        out.close(depth);
    }
    out.close(0);
    if !stale {
        out.order = edits.order_rev();
    }
    out.lift(scene, edits);
    out.emit(scale);
}

/// Add the content of the region whose own box was pushed last. It may be older than
/// `scene`: nodes that are gone since keep the paint they were laid out with.
fn append(
    scene: &SceneVersion,
    content: &RegionLayout,
    at: &Placed,
    live: bool,
    edits: &Edits,
    out: &mut DrawList,
) {
    let clip = intersect(at.clip, at.rect);
    let (x, y) = (at.rect.x, at.rect.y);
    let mut runs = content.glyphs.runs.iter().peekable();
    let mut i = 0;
    while i < content.nodes.len() {
        let meta = content.nodes[i];
        let current = scene.resolve(meta.handle);
        // the region node itself is already there, with its scaffold box
        if i > 0 {
            if current.is_some_and(|n| !edits.visible(meta.handle).unwrap_or(n.visible != 0)) {
                i = meta.end as usize;
                continue;
            }
            let mut rect = content.rects[i];
            (rect.x, rect.y, rect.clip) = (rect.x + x, rect.y + y, clip);
            if let Some(n) = current {
                (rect.color, rect.border_color) = (n.color, n.border_color);
                (rect.radius, rect.border_width) = (n.radius, n.border_width);
                repaint(&mut rect, edits, meta.handle);
            }
            if !out.push(meta.handle, meta.parent, rect, live && current.is_some()) {
                return;
            }
        }
        // the node's text is painted right after its rect; skipped nodes drop theirs
        while let Some(run) = runs.next_if(|run| run.node as usize <= i) {
            if (run.node as usize) < i || out.glyphs.runs.len() >= MAX_TEXTS {
                continue;
            }
            let color = current.and_then(|_| scene.text(meta.handle.id)).map(|t| t.color);
            let start = out.glyphs.glyphs.len();
            let glyphs = &content.glyphs.glyphs[run.start as usize..run.end as usize];
            out.glyphs.glyphs.extend(
                glyphs
                    .iter()
                    .take(MAX_GLYPHS - start)
                    .map(|g| Glyph { rect: [g.rect[0] + x, g.rect[1] + y, g.rect[2], g.rect[3]], ..*g }),
            );
            out.glyphs.runs.push(TextRun {
                node: out.rects.len() as u32 - 1,
                start: start as u32,
                end: out.glyphs.glyphs.len() as u32,
                color: color.unwrap_or(run.color),
                clip,
            });
        }
        i += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::{ContentNode, Inputs};
    use proto::{
        program::NO_NODE,
        scene::{Commit, Patch, WireText, LAYOUT_ROW, NODE_KIND_TEXT},
    };

    fn row_root() -> WireNode {
        let mut root = WireNode::new(1, NO_NODE);
        root.layout = LAYOUT_ROW;
        root
    }

    fn scene_of(nodes: &[WireNode]) -> SceneVersion {
        let patches = nodes.iter().map(|&node| Patch::Insert { node, before: None, text: None }).collect();
        SceneVersion::default().apply(&Commit { seq: 1, ack_seq: 0, patches }).unwrap()
    }

    /// Content of the region `ids[0]`: one rect per id, `end` given per node.
    fn content(scene: &SceneVersion, ids: &[(NodeId, u32)], w: f32) -> RegionLayout {
        let region = ids[0].0;
        RegionLayout {
            handle: scene.handle(region).unwrap(),
            inputs: Inputs { rev: scene.revision(region).unwrap(), order: 0, w, h: 50.0, scale: 1.0 },
            epoch: 0,
            nodes: ids
                .iter()
                .map(|&(id, end)| ContentNode {
                    handle: scene.handle(id).unwrap(),
                    parent: scene.node(id).unwrap().parent,
                    end,
                })
                .collect(),
            rects: ids.iter().map(|_| Rect { w: 10.0, h: 10.0, ..Rect::default() }).collect(),
            glyphs: GlyphList::default(),
        }
    }

    fn text_of(out: &mut GlyphList, node: u32) {
        let start = out.glyphs.len() as u32;
        out.glyphs.push(Glyph { rect: [12.0, 12.0, 5.0, 5.0], ..Default::default() });
        out.runs.push(TextRun { node, start, end: start + 1, color: [1.0; 4], clip: NO_CLIP });
    }

    /// Where an instance is drawn, and its clip.
    fn drawn(out: &DrawList, i: usize) -> ((f32, f32), Clip) {
        let (instances, entries) = out.output();
        let (rect, entry) = (instances[i].rect, entries[instances[i].entry()]);
        ((rect[0] + entry.offset[0], rect[1] + entry.offset[1]), entry.clip)
    }

    fn composed(scene: &SceneVersion, width: f32, contents: Vec<RegionLayout>) -> DrawList {
        let mut solver = Scaffold::new();
        solver.solve(scene, (width, 50.0), 1.0, &Edits::default());
        let (mut cache, mut out) = (RegionCache::new(), DrawList::new());
        cache.update(scene, solver.placed(), 1.0, |_| {});
        for c in contents {
            cache.accept(c, |_| {});
        }
        compose(scene, solver.placed(), &mut cache, &Edits::default(), 1.0, true, &mut out);
        out
    }

    #[test]
    fn a_region_without_content_shows_its_skeleton() {
        let region = WireNode::new(2, 1);
        let mut skeleton = WireNode::new(3, 2);
        (skeleton.flags, skeleton.layout) = (proto::scene::FLAG_SKELETON, proto::scene::LAYOUT_COLUMN);
        let mut bar = WireNode::new(4, 3);
        (bar.weight, bar.min_size, bar.max_size) = (0.0, 24.0, 24.0);
        let scene = scene_of(&[row_root(), region, skeleton, bar]);
        let out = composed(&scene, 150.0, Vec::new());
        assert_eq!(out.rects.len(), 4); // root, region, skeleton, bar
        assert_eq!((out.rects[3].w, out.rects[3].h), (150.0, 24.0));
        assert_eq!(out.nodes.iter().map(|n| n.live).collect::<Vec<_>>(), [true, true, false, false]);
        assert_eq!(out.nodes.iter().map(|n| n.end).collect::<Vec<_>>(), [4, 4, 4, 4]);
    }

    #[test]
    fn children_of_an_easing_container_approach_their_new_place() {
        use crate::scene::Change;
        use std::time::Duration;

        let mut root = row_root();
        root.flags = FLAG_EASE;
        let mut left = WireNode::new(2, 1);
        (left.weight, left.min_size, left.max_size) = (0.0, 100.0, 100.0);
        let mut right = left;
        right.id = 3;
        let scene = scene_of(&[root, left, right]);
        let (mut solver, mut cache, mut out) = (Scaffold::new(), RegionCache::new(), DrawList::new());
        let mut edits = Edits::default();
        let start = Instant::now();
        // (width of the left node, milliseconds, where the right one is drawn)
        for (width, ms, x) in [(100.0, 0, 100.0), (20.0, 0, 100.0), (20.0, 35, 60.0), (20.0, 1000, 20.0)] {
            edits.begin_frame();
            edits.frame(scene.handle(2).unwrap(), Change::Size(width));
            solver.solve(&scene, (300.0, 50.0), 1.0, &edits);
            cache.update(&scene, solver.placed(), 1.0, |_| {});
            out.set_time(start + Duration::from_millis(ms));
            compose(&scene, solver.placed(), &mut cache, &edits, 1.0, true, &mut out);
            assert_eq!(out.rects[2].x, width); // the slot
            assert_eq!(drawn(&out, 2).0 .0, x);
        }
        assert!(!out.moving());
    }

    #[test]
    fn region_content_moves_into_its_box_and_is_clipped() {
        let mut left = WireNode::new(2, 1);
        (left.weight, left.min_size, left.max_size) = (0.0, 100.0, 100.0);
        let mut right = left;
        right.id = 3;
        let scene = scene_of(&[row_root(), left, right, WireNode::new(4, 3)]);

        let mut inside = content(&scene, &[(3, 2), (4, 2)], 100.0);
        (inside.rects[1].x, inside.rects[1].y) = (10.0, 10.0);
        text_of(&mut inside.glyphs, 1);
        let out = composed(&scene, 150.0, vec![inside]);
        assert_eq!(out.rects.len(), 4); // root, left, right, right's child
        assert_eq!((out.rects[3].x, out.rects[3].y), (110.0, 10.0));
        assert_eq!(out.rects[3].clip, [100.0, 0.0, 150.0, 50.0]);
        // drawn after its node, with the same clip
        assert_eq!(out.output().0.iter().map(|i| i.is_glyph()).collect::<Vec<_>>(), [false, false, false, false, true]);
        assert_eq!(drawn(&out, 4), ((112.0, 12.0), [100.0, 0.0, 150.0, 50.0]));
        assert_eq!(drawn(&out, 3).1, drawn(&out, 4).1);
        assert_eq!(out.nodes.iter().map(|n| n.end).collect::<Vec<_>>(), [4, 2, 4, 4]);
    }

    #[test]
    fn hidden_and_repainted_content_follows_the_newest_scene() {
        let (region, card, label) = (WireNode::new(2, 1), WireNode::new(3, 2), WireNode::new(4, 3));
        let mut text = WireNode::new(5, 2);
        text.kind = NODE_KIND_TEXT;
        let words = WireText::new(5, "hi", 14.0).0;
        let mut patches: Vec<_> = [row_root(), region, card, label]
            .map(|node| Patch::Insert { node, before: None, text: None })
            .to_vec();
        patches.push(Patch::Insert { node: text, before: None, text: Some(words) });
        let first = SceneVersion::default().apply(&Commit { seq: 1, ack_seq: 0, patches }).unwrap();
        let mut old = content(&first, &[(2, 4), (3, 3), (4, 3), (5, 4)], 150.0);
        text_of(&mut old.glyphs, 2);
        text_of(&mut old.glyphs, 3);

        let mut hidden = card;
        hidden.visible = 0;
        let mut red = text;
        red.color = [1.0, 0.0, 0.0, 1.0];
        let mut lit = words;
        lit.color = [0.0, 1.0, 0.0, 1.0];
        let patches = vec![
            Patch::SetNode { node: hidden },
            Patch::SetNode { node: red },
            Patch::SetText { node: 5, text: Some(lit) },
        ];
        let next = first.apply(&Commit { seq: 2, ack_seq: 0, patches }).unwrap();
        assert_eq!(next.revision(2), first.revision(2)); // no new layout needed

        let out = composed(&next, 150.0, vec![old]);
        assert_eq!(out.nodes.iter().map(|n| n.handle.id).collect::<Vec<_>>(), [1, 2, 5]);
        assert_eq!(out.rects[2].color, red.color);
        let (instances, _) = out.output();
        assert_eq!(instances.len(), 4); // the hidden label's text is gone too
        assert!(instances[3].is_glyph());
        assert_eq!(instances[3].color, rgba8(lit.color));
    }

    #[test]
    fn lifted_nodes_are_drawn_elsewhere_and_keep_their_slot() {
        let patches = [row_root(), WireNode::new(2, 1), WireNode::new(3, 1)]
            .map(|node| Patch::Insert { node, before: None, text: None })
            .to_vec();
        let scene = SceneVersion::default().apply(&Commit { seq: 1, ack_seq: 0, patches }).unwrap();
        let mut edits = Edits::default();
        let card = scene.handle(2).unwrap();
        edits.frame(card, crate::scene::Change::At(100.0, 5.0));
        edits.frame(card, crate::scene::Change::Raise);
        let mut solver = Scaffold::new();
        solver.solve(&scene, (150.0, 50.0), 1.0, &edits);
        let (mut cache, mut out) = (RegionCache::new(), DrawList::new());
        cache.update(&scene, solver.placed(), 1.0, |_| {});
        compose(&scene, solver.placed(), &mut cache, &edits, 1.0, true, &mut out);

        // on top, and no longer clipped by its parent
        assert_eq!(out.output().0.len(), 3);
        assert_eq!(drawn(&out, 2), ((100.0, 5.0), NO_CLIP));
        assert_eq!(out.nodes[1].handle, card);
        assert_ne!((out.rects[1].x, out.rects[1].y), (100.0, 5.0));
    }

    #[test]
    fn clipped_old_content_is_covered_and_takes_no_input() {
        let scene = scene_of(&[row_root(), WireNode::new(2, 1), WireNode::new(3, 2)]);
        let old = content(&scene, &[(2, 2), (3, 2)], 80.0); // laid out for another width
        let out = composed(&scene, 150.0, vec![old]);
        assert_eq!(out.rects.len(), 4); // root, region, child, barrier
        assert_eq!((out.rects[3].color, out.rects[3].w), (BARRIER, 150.0));
        assert_eq!(out.nodes.iter().map(|n| n.live).collect::<Vec<_>>(), [true, true, false, true]);
        assert_eq!(out.nodes[3].handle.id, 2);
        assert_eq!(out.nodes[1].end, 4);
    }
}
