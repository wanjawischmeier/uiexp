//! Turns the scaffold solve and the regions' contents into instances, and a list of what to
//! draw. Paint and visibility come from the newest scene, so they don't wait for the worker.
//!
//! The content of each region has its own range of instances, relative to the region's corner.
//! It is written again only if something it is made from changes; moving, easing and dragging
//! only change the position table, and moving the window only its first entry. The boxes the
//! scaffold places, with skeletons and barriers, share one range of the window.
//!
//! What a window may draw is limited by area, so that overlapping boxes cannot keep the GPU
//! busy for longer than a frame.

use super::{cover::{common, size, Extent}, ladder::Rung, RegionCache};
use crate::gfx::{drawn_area, rgba8, Draw, Entry, Instance, Range, Ranges, Rect, Table, Uploads, Write, MAX_RECTS, MAX_SLOTS, NO_CLIP};
use crate::layout::{intersect, Clip, Placed, Scaffold};
use crate::scene::{channels, Change, Edits, Handle, SceneVersion};
use crate::worker::RegionLayout;
use log::warn;
use proto::{
    caps::{MAX_AREA, MAX_NODES, MAX_REGIONS},
    program::NodeId,
    scene::{WireNode, FLAG_EASE, LAYOUT_STACK},
};
use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
    time::Instant,
};

/// Drawn over old content that is clipped to a new box: it can't be interacted with.
const BARRIER: [f32; 4] = [0.45, 0.5, 0.65, 0.3];

/// The time constant of position easing.
const EASE_SECONDS: f32 = 0.05;

/// Stands for the window's own range until that has its place.
const BOXES: u32 = u32::MAX;

const NO_CONTAINER: u32 = u32::MAX;

/// Room in the position table of every window. More is added by doubling.
const MIN_SLOTS: usize = 16;

fn hash(value: impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

/// On physical pixels, like the glyphs in their slots.
fn snap(v: f32, scale: f32) -> f32 {
    if scale > 0.0 { (v * scale).round() / scale } else { v }
}

// ---------------------------------------------------------------------------------------
// Pending edits, by node
// ---------------------------------------------------------------------------------------

/// What the pending edits change about one node.
#[derive(Clone, Copy, Default)]
struct Look {
    color: Option<[f32; 4]>,
    border_color: Option<[f32; 4]>,
    visible: Option<bool>,
    at: Option<(f32, f32)>,
    raise: bool,
}

#[derive(Default)]
struct Looks {
    nodes: HashMap<Handle, Look>,
    lifting: Vec<Handle>,          // with `at` or `raise`
    visual: Vec<(Handle, Visual)>, // all other edits
    regions: Vec<(Handle, u64)>,   // a hash of those to each region's content
}

type Visual = (u8, [u8; 4]); // what is changed, and to what

impl Looks {
    fn read(&mut self, scene: &SceneVersion, edits: &Edits) {
        self.nodes.clear();
        self.lifting.clear();
        self.visual.clear();
        self.regions.clear();
        for (node, change) in edits.each() {
            if matches!(change, Change::Size(_)) {
                continue;
            }
            let look = self.nodes.entry(node).or_default();
            let visual: Visual = match change {
                Change::Color(c) => {
                    look.color = Some(channels(c));
                    (0, c)
                }
                Change::Border(c) => {
                    look.border_color = Some(channels(c));
                    (1, c)
                }
                Change::Visible(v) => {
                    look.visible = Some(v);
                    (2, [u8::from(v); 4])
                }
                Change::At(..) | Change::Raise | Change::Size(_) => {
                    match change {
                        Change::At(x, y) => look.at = Some((x, y)),
                        _ => look.raise = true,
                    }
                    if !self.lifting.contains(&node) {
                        self.lifting.push(node);
                    }
                    continue;
                }
            };
            self.visual.push((node, visual));
            // a region's own box is not part of its content
            let Some(region) = scene.region_of(node.id).filter(|&r| r != node) else { continue };
            match self.regions.iter_mut().find(|r| r.0 == region) {
                Some((_, key)) => *key = hash((*key, node, visual)),
                None => self.regions.push((region, hash((0u64, node, visual)))),
            }
        }
    }

    fn get(&self, node: Handle) -> Option<&Look> {
        if self.nodes.is_empty() { None } else { self.nodes.get(&node) }
    }

    fn of_region(&self, region: Handle) -> u64 {
        self.regions.iter().find(|r| r.0 == region).map_or(0, |r| r.1)
    }

    /// The same for a layout that may not have the nodes the region has now.
    fn of_layout(&self, layout: &RegionLayout) -> u64 {
        let inside = |node: Handle| layout.nodes.iter().skip(1).any(|n| n.handle == node);
        let visual = self.visual.iter().filter(|e| inside(e.0));
        visual.fold(0, |key, &(node, visual)| hash((key, node, visual)))
    }

    /// Nodes that are gone from the scene are not hidden.
    fn hides(&self, scene: &SceneVersion, node: Handle) -> bool {
        let edited = self.get(node).and_then(|l| l.visible);
        scene.resolve(node).is_some_and(|n| !edited.unwrap_or(n.visible != 0))
    }
}

// ---------------------------------------------------------------------------------------
// Nodes drawn away from their slot
// ---------------------------------------------------------------------------------------

/// How a node and what is in it is drawn away from its slot.
#[derive(Clone, Copy, Default)]
struct Lift {
    dx: f32,
    dy: f32,
    translated: bool, // by a behaviour, which overrides easing
    raised: bool,
    base: Option<Clip>, // clip of the outermost lifted node it belongs to
}

/// An offset from the slot while easing, and whether the node is still drawn on top.
type Eased = (f32, f32, bool);

impl Lift {
    /// That of a node with this slot and clip, in something drawn with `self`.
    fn within(mut self, eased: Option<Eased>, look: Option<&Look>, slot: (f32, f32), clip: Clip) -> Lift {
        if let Some((dx, dy, raised)) = eased {
            self.raised |= raised;
            self.base.get_or_insert(clip);
            if !self.translated {
                (self.dx, self.dy) = (self.dx + dx, self.dy + dy);
            }
        }
        let Some(look) = look.filter(|l| l.at.is_some() || l.raise) else { return self };
        if let Some((x, y)) = look.at {
            (self.dx, self.dy, self.translated) = (x - slot.0, y - slot.1, true);
        }
        self.raised |= look.raise;
        self.base.get_or_insert(clip);
        self
    }

    /// The entry for what has its origin and its clip here.
    fn entry(&self, origin: (f32, f32), clip: Clip, scale: f32) -> Entry {
        let lift = Lift { dx: snap(self.dx, scale), dy: snap(self.dy, scale), ..*self };
        Entry::new([origin.0 + lift.dx, origin.1 + lift.dy], moved(clip, &lift))
    }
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

// ---------------------------------------------------------------------------------------
// What a window keeps
// ---------------------------------------------------------------------------------------

/// What decides how a region's content looks, apart from lifted nodes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Key {
    layout: u64, // serial
    exact: bool, // the layout is of the region as it is now
    paint: u64,
    edits: u64,
    instances: Option<u64>, // copies of templates follow those, which have no revision
}

/// While all of this stays the same, so does the look of a region's content, whether the
/// layout is up to date or not. Text that changes makes it outdated, but not different.
#[derive(Clone, Copy, PartialEq)]
struct Calm {
    layout: u64, // serial
    paint_seq: u64,
    edits: u64,
    instances: Option<u64>,
}

struct Region {
    slot: u32, // of the position table
    calm: Option<Calm>, // as of the last compose
    range: Option<Range>,
    written: Option<(Key, u64)>, // what is in the range; the second one is for lifted nodes
    scanned: Option<Key>,        // what `eased` is for
    eased: Vec<(u32, u32)>,      // easing containers in the content, each with its visible children
    area: f32, // covered by the instances, px², as far as they are within the region's box
    pass: u64,
}

/// The first part of the position table. The first entry is the window's own.
struct Slots {
    entries: Vec<Entry>,
    free: Vec<u32>,
}

impl Default for Slots {
    fn default() -> Slots {
        Slots { entries: vec![Entry::FIXED], free: Vec::new() }
    }
}

impl Slots {
    fn take(&mut self) -> Option<u32> {
        if let Some(slot) = self.free.pop() {
            return Some(slot);
        }
        if self.entries.len() >= MAX_SLOTS {
            return None;
        }
        self.entries.push(Entry::FIXED);
        Some(self.entries.len() as u32 - 1)
    }
}

/// What a window has on the GPU, and what of it to draw.
#[derive(Default)]
pub struct Painted {
    regions: HashMap<Handle, Region>, // hidden ones too
    slots: Slots,
    table: Option<Range>, // the position table: room for the slots, then the entries of the boxes
    boxes_at: u32,        // how much room that is; it only grows
    lifted: HashMap<(Handle, Handle), (u32, u64)>, // region and node in it -> slot, pass
    boxes: Option<Range>,
    boxes_written: u64, // hash
    draws: Vec<(Draw, Extent)>, // in paint order
    eases: HashMap<Handle, Ease>,
    now: Option<Instant>,   // of this compose
    eased: Option<Instant>, // of the last one
    moving: bool,           // something is on its way to its slot
    starved: bool,          // something had no room in any page
    warned: bool,           // that it draws too much
    pass: u64,
}

impl Painted {
    /// What to draw, in order.
    pub fn draws(&self) -> &[(Draw, Extent)] {
        &self.draws
    }

    /// Where the window is on the surface.
    pub fn at(&self) -> &Entry {
        &self.slots.entries[0]
    }

    /// None if nothing has been composed, or if there was no room.
    pub fn table(&self) -> Option<Table<'_>> {
        let range = self.table.as_ref()?;
        Some(Table { page: range.page, start: range.start, slots: &self.slots.entries, boxes_at: self.boxes_at })
    }

    /// Put the window here on the surface. Its corner has to be on physical pixels.
    pub fn place(&mut self, (x, y): (f32, f32), (w, h): (f32, f32)) {
        self.slots.entries[0] = Entry::new([x, y], [x, y, x + w, y + h]);
    }

    /// The time the next `compose` is for. Without one, nothing moves on.
    pub fn set_time(&mut self, now: Instant) {
        self.now = Some(now);
    }

    /// Whether the next frame will look different by itself.
    pub fn moving(&self) -> bool {
        self.moving || self.starved
    }

    /// Changes whenever a region's content looks different, apart from lifted nodes.
    pub fn key(&self, region: Handle) -> Option<Key> {
        self.regions.get(&region)?.scanned
    }

    /// What the window has on the GPU, in instances.
    pub fn instances(&self) -> usize {
        let regions = self.regions.values().map(|r| &r.range);
        regions.chain([&self.boxes, &self.table]).flatten().map(Range::size).sum()
    }

    /// Give back everything on the GPU. The next compose writes it again: the slots stay, so
    /// that is all it takes.
    pub fn clear(&mut self, ranges: &mut Ranges) {
        for region in self.regions.values_mut() {
            ranges.free(region.range.take());
            region.written = None;
        }
        ranges.free(self.boxes.take());
        ranges.free(self.table.take());
        self.boxes_written = 0;
        self.draws.clear();
    }

    /// Keep the regions that are in `placed`, and only those.
    fn retain(&mut self, scene: &SceneVersion, placed: &[Placed], ranges: &mut Ranges) {
        let (slots, pass) = (&mut self.slots, self.pass);
        for at in placed.iter().filter(|at| at.region) {
            let Some(handle) = scene.handle(at.id) else { continue };
            if let Some(region) = self.regions.get_mut(&handle) {
                region.pass = pass;
            } else if let Some(slot) = slots.take() {
                let (calm, range, written, scanned) = (None, None, None, None);
                let region = Region { slot, calm, range, written, scanned, eased: Vec::new(), area: 0.0, pass };
                self.regions.insert(handle, region);
            }
        }
        self.regions.retain(|_, region| {
            let keep = region.pass == pass;
            if !keep {
                ranges.free(region.range.take());
                slots.free.push(region.slot);
            }
            keep
        });
    }

    /// The slot for a lifted node in the content of `region`. It keeps it while it is lifted.
    fn lifted_slot(&mut self, region: Handle, node: Handle) -> Option<u32> {
        if let Some((slot, pass)) = self.lifted.get_mut(&(region, node)) {
            *pass = self.pass;
            return Some(*slot);
        }
        // the rest is for the window and its regions
        if self.lifted.len() >= MAX_SLOTS - 1 - MAX_REGIONS {
            return None;
        }
        let slot = self.slots.take()?;
        self.lifted.insert((region, node), (slot, self.pass));
        Some(slot)
    }

    /// Offset a child of an easing container from its slot, towards where it was. None if it
    /// is there, or dragged. `keep` is the part of the last offset that is left.
    fn ease(
        &mut self,
        (container, origin): (Handle, (f32, f32)),
        (node, slot): (Handle, (f32, f32)),
        look: Option<&Look>,
        keep: f32,
    ) -> Option<Eased> {
        let rel = (slot.0 - origin.0, slot.1 - origin.1);
        let dragged = look.and_then(|l| l.at);
        let last = self.eases.get(&node).copied();
        let mut offset = match (dragged, last) {
            (Some((x, y)), _) => (x - slot.0, y - slot.1),
            (None, Some(e)) => {
                // relative to the container, so that moving it as a whole is not eased
                let was = if e.container == container {
                    (e.slot.0 - rel.0, e.slot.1 - rel.1)
                } else {
                    (e.at.0 - slot.0, e.at.1 - slot.1)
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
            Some(_) => look.is_some_and(|l| l.raise),
            None => offset != (0.0, 0.0) && last.is_some_and(|e| e.raised),
        };
        let (dragged, pass) = (dragged.is_some(), self.pass);
        self.eases.insert(node, Ease { container, slot: rel, at: slot, offset, raised, dragged, pass });
        if dragged || offset == (0.0, 0.0) {
            return None;
        }
        self.moving = true;
        Some((offset.0, offset.1, raised))
    }
}

// ---------------------------------------------------------------------------------------
// Composing
// ---------------------------------------------------------------------------------------

/// A scaffold container whose subtree is not done yet.
#[derive(Clone, Copy)]
struct Open {
    id: NodeId,
    handle: Handle,
    at: (f32, f32),
    lift: Lift,
    eases: bool,
}

/// A lifted node in a region's content, with its subtree.
#[derive(Clone, Copy)]
struct Span {
    node: u32,
    end: u32,
    slot: u32,
    lift: Lift,
}

/// Something to draw, all of it or nothing.
#[derive(Clone, Copy)]
struct Piece {
    draw: Draw,
    extent: Extent,
}

#[derive(Default)]
struct Work {
    uploads: Uploads,
    boxes: Vec<Instance>,
    grain: f32, // pieces cover at most this, if they can be divided
    normal: Vec<Piece>,
    raised: Vec<Piece>, // drawn after all others of their layer
    layers: Vec<[usize; 2]>, // where each but the first starts in those two
    open: Vec<Open>,
    roots: Vec<(u32, u32)>, // nodes that may be lifted, with the easing container they are in
    spans: Vec<Span>,       // in paint order; they nest
    inside: Vec<usize>,     // spans around the current node, innermost last
}

impl Work {
    fn clear(&mut self) {
        self.uploads.instances.clear();
        self.uploads.writes.clear();
        self.uploads.boxes.clear();
        self.boxes.clear();
        self.normal.clear();
        self.raised.clear();
        self.layers.clear();
        self.open.clear();
        self.spans.clear();
    }

    fn draw(&mut self, raised: bool, draw: Draw, extent: Extent) {
        let list = if raised { &mut self.raised } else { &mut self.normal };
        let new_layer = self.layers.last().is_some_and(|l| l[usize::from(raised)] == list.len());
        match list.last_mut() {
            Some(last) if !new_layer && last.draw.joins(&draw) && last.extent.area + extent.area <= self.grain => {
                last.draw.end = draw.end;
                last.extent.join(&extent);
            }
            _ => list.push(Piece { draw, extent }),
        }
    }
}

/// Everything composing needs besides its input and output. Shared by all windows.
pub struct Scratch {
    pub solver: Scaffold,
    looks: Looks,
    work: Work,
}

impl Scratch {
    pub fn new() -> Scratch {
        Scratch { solver: Scaffold::new(), looks: Looks::default(), work: Work::default() }
    }

    /// What the last compose changed.
    pub fn uploads(&self) -> &Uploads {
        &self.work.uploads
    }
}

struct Composer<'a> {
    scene: &'a SceneVersion,
    looks: &'a Looks,
    scale: f32,
    surface: (f32, f32), // the size of the window
    keep: f32,           // of ease offsets
    instances: Option<u64>,
    work: &'a mut Work,
    ranges: &'a mut Ranges,
    out: &'a mut Painted,
}

/// `placed` must be the scaffold solve of `scene`.
#[allow(clippy::too_many_arguments)]
pub fn compose(
    scene: &SceneVersion,
    placed: &[Placed],
    cache: &mut RegionCache,
    edits: &Edits,
    scale: f32,
    settled: bool, // input has settled: regions may leave their fallback
    scratch: &mut Scratch,
    ranges: &mut Ranges,
    out: &mut Painted,
) {
    let Scratch { solver, looks, work } = scratch;
    looks.read(scene, edits);
    let looks: &Looks = looks;
    work.clear();
    let surface = placed.first().map_or((0.0, 0.0), |root| (root.rect.w, root.rect.h));
    work.grain = surface.0 * surface.1;
    let dt = match (out.eased, out.now) {
        (Some(last), Some(now)) => now.saturating_duration_since(last).as_secs_f32(),
        _ => 0.0,
    };
    out.eased = out.now;
    out.pass += 1;
    (out.moving, out.starved) = (false, false);
    out.retain(scene, placed, ranges);
    let mut c = Composer {
        scene,
        looks,
        scale,
        surface,
        keep: (-dt / EASE_SECONDS).exp(),
        instances: (edits.instances().len() > 0).then(|| scene.seq()),
        work,
        ranges,
        out,
    };
    // what is raised stays below the later children of a stack at the root, such as dialogs
    let layered = scene.root().filter(|&root| scene.node(root).is_some_and(|n| n.layout == LAYOUT_STACK));
    for at in placed.iter().filter(|at| at.visible) {
        let (Some(node), Some(handle)) = (scene.node(at.id), scene.handle(at.id)) else { continue };
        if layered == Some(at.parent) {
            c.work.layers.push([c.work.normal.len(), c.work.raised.len()]);
        }
        let lift = c.enter(at, node, handle);
        let rect = paint(node, at, looks.get(handle));
        c.add_box(&rect, &lift);
        if !at.region {
            continue;
        }
        let skeleton = scene.skeleton(at.id);
        let (rung, content) = cache.choose(handle, node.fallback, skeleton.is_some(), settled);
        if let Some(content) = content {
            c.add_content(at, handle, content, rung == Rung::Final, &lift);
            if rung == Rung::ClipOld {
                c.add_box(&Rect { color: BARRIER, border_width: 0.0, border_color: [0.0; 4], ..rect }, &lift);
            }
        } else if let (Rung::Skeleton, Some(id)) = (rung, skeleton) {
            solver.solve_skeleton(scene, at, id, scale, edits);
            for boxed in solver.placed().iter().filter(|b| b.visible) {
                let (Some(node), Some(handle)) = (scene.node(boxed.id), scene.handle(boxed.id)) else { continue };
                c.add_box(&paint(node, boxed, looks.get(handle)), &lift);
            }
        }
    }
    c.finish();
}

/// A scaffold-placed box in the paint of the newest scene and the pending edits.
fn paint(node: &WireNode, at: &Placed, look: Option<&Look>) -> Rect {
    Rect {
        x: at.rect.x,
        y: at.rect.y,
        w: at.rect.w,
        h: at.rect.h,
        color: look.and_then(|l| l.color).unwrap_or(node.color),
        radius: node.radius,
        border_width: node.border_width,
        border_color: look.and_then(|l| l.border_color).unwrap_or(node.border_color),
        clip: at.clip,
    }
}

impl Composer<'_> {
    /// Go on to the next box in paint order. Returns how it is drawn away from its slot.
    fn enter(&mut self, at: &Placed, node: &WireNode, handle: Handle) -> Lift {
        while self.work.open.last().is_some_and(|o| o.id != at.parent) {
            self.work.open.pop();
        }
        let parent = self.work.open.last().copied();
        let (slot, look) = ((at.rect.x, at.rect.y), self.looks.get(handle));
        let eased = match parent {
            Some(p) if p.eases => self.out.ease((p.handle, p.at), (handle, slot), look, self.keep),
            _ => None,
        };
        let lift = parent.map_or(Lift::default(), |p| p.lift).within(eased, look, slot, at.clip);
        if !at.region {
            let eases = node.flags & FLAG_EASE != 0;
            self.work.open.push(Open { id: at.id, handle, at: slot, lift, eases });
        }
        lift
    }

    fn add_box(&mut self, rect: &Rect, lift: &Lift) {
        let index = self.work.boxes.len() as u32;
        if !rect.shows() || index as usize >= MAX_RECTS {
            return;
        }
        let entry = lift.entry((0.0, 0.0), rect.clip, self.scale);
        let entries = &mut self.work.uploads.boxes;
        if entries.last() != Some(&entry) {
            entries.push(entry); // neighbours mostly share one
        }
        // counted from the first box; `finish` knows where that is
        self.work.boxes.push(Instance::rect(rect, entries.len() - 1));
        let bounds = seen(&[rect.x, rect.y, rect.w, rect.h], &entry, self.surface);
        let cover = if rect.opaque() { bounds } else { [0.0; 4] };
        let draw = Draw { page: BOXES, start: index, end: index + 1 };
        self.work.draw(lift.raised, draw, Extent { bounds, cover, area: size(bounds) });
    }

    /// The content of the region whose box was added last. `exact`: it is laid out as the
    /// region is now. It may be older: nodes that are gone since keep the paint they were laid
    /// out with.
    fn add_content(&mut self, at: &Placed, region: Handle, layout: &RegionLayout, exact: bool, lift: &Lift) {
        // taken out while it is worked on
        let Some(mut r) = self.out.regions.remove(&region) else { return };
        let (paint_seq, instances) = (self.scene.paint_seq(), self.instances);
        let edits = if exact { self.looks.of_region(region) } else { self.looks.of_layout(layout) };
        let calm = Some(Calm { layout: layout.serial, paint_seq, edits, instances });
        if r.calm != calm {
            r.calm = calm;
            // nodes of an older layout may be elsewhere now, so any change can matter
            let paint = if exact { self.scene.paint_revision(at.id).unwrap_or(0) } else { paint_seq };
            let key = Some(Key { layout: layout.serial, exact, paint, edits, instances });
            if r.scanned != key {
                self.find_eased(layout, &mut r.eased);
                r.scanned = key;
            }
        }
        let clip = intersect(at.clip, at.rect);
        self.find_spans(at, region, layout, &r.eased, lift, clip);
        self.out.slots.entries[r.slot as usize] = lift.entry((at.rect.x, at.rect.y), clip, self.scale);

        let len = layout.nodes.len().saturating_sub(1) + layout.glyphs.glyphs.len();
        let lifted = self.work.spans.iter().fold(0, |key, s| hash((key, s.node, s.slot)));
        let wanted = r.scanned.map(|key| (key, lifted));
        if r.written != wanted {
            r.written = None;
            if self.ranges.fit(&mut r.range, len) {
                r.area = self.write(layout, &r);
                r.written = wanted;
            } else {
                self.out.starved = true;
            }
        }
        if let (Some(_), Some(range)) = (r.written, &r.range) {
            let (page, start) = (range.page, range.start);
            if self.work.spans.is_empty() && r.area <= self.work.grain {
                let draw = Draw { page, start, end: start + len as u32 };
                let bounds = common(self.out.slots.entries[r.slot as usize].clip, [0.0, 0.0, self.surface.0, self.surface.1]);
                self.work.draw(lift.raised, draw, Extent { bounds, cover: [0.0; 4], area: r.area });
            } else {
                self.draw_apart(layout, range, r.slot, lift.raised);
            }
        }
        self.out.regions.insert(region, r);
    }

    /// Draw content in pieces: with lifted nodes, some of it is raised and may be anywhere,
    /// and what covers a lot may have to be cut off.
    fn draw_apart(&mut self, layout: &RegionLayout, range: &Range, slot: u32, raised: bool) {
        let (page, mut start) = (range.page, range.start);
        let (entries, surface) = (&self.out.slots.entries, self.surface);
        each(self.scene, self.looks, self.work, layout, slot, raised, |work, raised, instance| {
            let bounds = seen(&instance.rect, &entries[instance.entry()], surface);
            let extent = Extent { bounds, cover: [0.0; 4], area: size(bounds) };
            work.draw(raised, Draw { page, start, end: start + 1 }, extent);
            start += 1;
        });
    }

    /// The visible children of easing containers.
    fn find_eased(&self, layout: &RegionLayout, out: &mut Vec<(u32, u32)>) {
        out.clear();
        let hidden = |i: usize| self.looks.hides(self.scene, layout.nodes[i].handle);
        let mut i = 0;
        while i < layout.nodes.len() {
            if i > 0 && hidden(i) {
                i = layout.after(i);
                continue;
            }
            if self.scene.resolve(layout.nodes[i].handle).is_some_and(|n| n.flags & FLAG_EASE != 0) {
                let mut child = i + 1;
                while child < layout.after(i) {
                    if !hidden(child) {
                        out.push((i as u32, child as u32));
                    }
                    child = layout.after(child);
                }
            }
            i += 1;
        }
    }

    /// Find the nodes drawn away from their slot, and set their entries.
    fn find_spans(
        &mut self,
        at: &Placed,
        region: Handle,
        layout: &RegionLayout,
        eased: &[(u32, u32)],
        lift: &Lift,
        clip: Clip,
    ) {
        self.work.spans.clear();
        self.work.inside.clear();
        self.work.roots.clear();
        self.work.roots.extend(eased.iter().map(|&(container, child)| (child, container)));
        for &node in &self.looks.lifting {
            if let Some(i) = layout.nodes.iter().skip(1).position(|n| n.handle == node) {
                self.work.roots.push((i as u32 + 1, NO_CONTAINER));
            }
        }
        self.work.roots.sort_unstable();
        self.work.roots.dedup_by_key(|r| r.0); // the one with a container is first
        let corner = |i: usize| (at.rect.x + layout.rects[i].x, at.rect.y + layout.rects[i].y);
        for n in 0..self.work.roots.len() {
            let (node, container) = self.work.roots[n];
            let (i, handle) = (node as usize, layout.nodes[node as usize].handle);
            let (slot, look) = (corner(i), self.looks.get(handle));
            let eased = if container == NO_CONTAINER {
                None
            } else {
                let c = container as usize;
                let origin = if c == 0 { (at.rect.x, at.rect.y) } else { corner(c) };
                self.out.ease((layout.nodes[c].handle, origin), (handle, slot), look, self.keep)
            };
            if eased.is_none() && !look.is_some_and(|l| l.at.is_some() || l.raise) {
                continue;
            }
            let outer = self.work.around(node).map_or(*lift, |s| s.lift);
            let own = outer.within(eased, look, slot, clip);
            let Some(slot) = self.out.lifted_slot(region, handle) else { continue };
            self.out.slots.entries[slot as usize] = own.entry((at.rect.x, at.rect.y), clip, self.scale);
            self.work.inside.push(self.work.spans.len());
            self.work.spans.push(Span { node, end: layout.after(i) as u32, slot, lift: own });
        }
    }

    /// Write a region's instances. Returns the area they cover within its box.
    fn write(&mut self, layout: &RegionLayout, r: &Region) -> f32 {
        let Some(range) = &r.range else { return 0.0 };
        let size = (layout.inputs.w, layout.inputs.h);
        let first = self.work.uploads.instances.len();
        let mut area = 0.0;
        each(self.scene, self.looks, self.work, layout, r.slot, false, |work, _, instance| {
            area += drawn_area(instance.rect, NO_CLIP, size);
            work.uploads.instances.push(instance);
        });
        let instances = first..self.work.uploads.instances.len();
        self.work.uploads.writes.push(Write { page: range.page, start: range.start, instances });
        area
    }

    /// Place the window's own range and put the draws together, up to the area limit.
    fn finish(self) {
        let Composer { work, ranges, out, .. } = self;
        let pass = out.pass;
        out.eases.retain(|_, e| e.pass == pass);
        let free = &mut out.slots.free;
        out.lifted.retain(|_, &mut (slot, last)| {
            if last != pass {
                free.push(slot);
            }
            last == pass
        });

        let slots = out.slots.entries.len();
        if slots > out.boxes_at as usize {
            out.boxes_at = slots.next_power_of_two().clamp(MIN_SLOTS, MAX_SLOTS) as u32;
        }
        let boxes_at = out.boxes_at as usize;
        work.boxes.iter_mut().for_each(|b| b.shift_entry(boxes_at));
        out.starved |= !ranges.fit(&mut out.table, boxes_at + work.uploads.boxes.len());
        out.starved |= !ranges.fit(&mut out.boxes, work.boxes.len());
        if let Some(range) = &out.boxes {
            let bytes: &[u8] = bytemuck::cast_slice(&work.boxes);
            let written = hash((range.page, range.start, bytes));
            if written != out.boxes_written {
                out.boxes_written = written;
                let first = work.uploads.instances.len();
                work.uploads.instances.extend_from_slice(&work.boxes);
                let instances = first..work.uploads.instances.len();
                work.uploads.writes.push(Write { page: range.page, start: range.start, instances });
            }
        }
        // what is on top is what the user is holding, so it comes first here
        let mut left = MAX_AREA * work.grain;
        let raised = take(&work.raised, &mut left);
        let normal = take(&work.normal, &mut left);
        if normal.len() + raised.len() < work.normal.len() + work.raised.len() && !out.warned {
            out.warned = true;
            warn!("a window draws more than {MAX_AREA} times its area; the rest is left out");
        }
        out.draws.clear();
        if out.table.is_none() {
            return;
        }
        let ends = work.layers.iter().copied().chain([[work.normal.len(), work.raised.len()]]);
        let mut from = [0; 2];
        for to in ends {
            for (i, list) in [normal, raised].into_iter().enumerate() {
                for piece in &list[from[i].min(list.len())..to[i].min(list.len())] {
                    out.show(piece);
                }
            }
            from = to;
        }
    }
}

impl Painted {
    /// Draw this after what is already in the list.
    fn show(&mut self, piece: &Piece) {
        let mut draw = piece.draw;
        if draw.page == BOXES {
            let Some(range) = &self.boxes else { return };
            draw = Draw { page: range.page, start: range.start + draw.start, end: range.start + draw.end };
        }
        match self.draws.last_mut() {
            Some((last, extent)) if last.joins(&draw) => {
                last.end = draw.end;
                extent.join(&piece.extent);
            }
            _ => self.draws.push((draw, piece.extent)),
        }
    }
}

/// The first pieces, as far as `left` goes.
fn take<'a>(pieces: &'a [Piece], left: &mut f32) -> &'a [Piece] {
    let fits = pieces.iter().take_while(|p| {
        let fits = p.extent.area <= *left;
        if fits {
            *left -= p.extent.area;
        }
        fits
    });
    let n = fits.count();
    &pieces[..n]
}

/// Which part of the window a rect with this entry covers.
fn seen(&[x, y, w, h]: &[f32; 4], entry: &Entry, surface: (f32, f32)) -> Clip {
    let (x, y) = (x + entry.offset[0], y + entry.offset[1]);
    common(common([x, y, x + w, y + h], entry.clip), [0.0, 0.0, surface.0, surface.1])
}

/// Call `f` for every instance of a region's content: each node and then its glyphs, in paint
/// order, with whether it is raised. Hidden ones take their place too. `slot` and `raised` are
/// for what is in none of the spans in `work`.
fn each(
    scene: &SceneVersion,
    looks: &Looks,
    work: &mut Work,
    layout: &RegionLayout,
    slot: u32,
    raised: bool,
    mut f: impl FnMut(&mut Work, bool, Instance),
) {
    let mut runs = layout.glyphs.runs.iter().peekable();
    let (mut shown_from, mut next) = (0, 0);
    work.inside.clear();
    for (i, meta) in layout.nodes.iter().enumerate() {
        let mut span = work.around(i as u32);
        if work.spans.get(next).is_some_and(|s| s.node as usize == i) {
            work.inside.push(next);
            span = Some(work.spans[next]);
            next += 1;
        }
        let (slot, raised) = span.map_or((slot, raised), |s| (s.slot, s.lift.raised));
        // the region's own box is not in here, but its text is
        if i > 0 && i >= shown_from && looks.hides(scene, meta.handle) {
            shown_from = layout.after(i);
        }
        let hidden = i < shown_from;
        let current = scene.resolve(meta.handle);
        if i > 0 {
            let mut rect = layout.rects[i];
            if let Some(n) = current {
                let look = looks.get(meta.handle);
                rect.color = look.and_then(|l| l.color).unwrap_or(n.color);
                rect.border_color = look.and_then(|l| l.border_color).unwrap_or(n.border_color);
                (rect.radius, rect.border_width) = (n.radius, n.border_width);
            }
            let shows = !hidden && rect.shows();
            f(work, raised, if shows { Instance::rect(&rect, slot as usize) } else { Instance::EMPTY });
        }
        let Some(run) = runs.next_if(|run| run.node as usize == i) else { continue };
        let color = current.and_then(|_| scene.text(meta.handle.id)).map_or(run.color, |t| t.color);
        let color = rgba8(color);
        for glyph in &layout.glyphs.glyphs[run.start as usize..run.end as usize] {
            let instance = if hidden { Instance::EMPTY } else { Instance::glyph(glyph, color, slot as usize) };
            f(work, raised, instance);
        }
    }
}

impl Work {
    /// The innermost span around `node`. Nodes must be asked for in paint order.
    fn around(&mut self, node: u32) -> Option<Span> {
        while let Some(&i) = self.inside.last() {
            if node < self.spans[i].end {
                return Some(self.spans[i]);
            }
            self.inside.pop();
        }
        None
    }
}

const _: () = assert!(MAX_SLOTS >= 1 + MAX_NODES + MAX_REGIONS);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::stage::Stage;
    use crate::text::{Glyph, GlyphList, TextRun};
    use crate::worker::{ContentNode, Inputs};
    use proto::{
        program::NO_NODE,
        scene::{Commit, Patch, WireText, LAYOUT_ROW, NODE_KIND_TEXT},
    };
    use std::time::Duration;

    const WHITE: [f32; 4] = [1.0; 4];

    /// Visible, so that it is drawn.
    fn node(id: NodeId, parent: NodeId) -> WireNode {
        let mut node = WireNode::new(id, parent);
        node.color = WHITE;
        node
    }

    fn fixed(id: NodeId, parent: NodeId, size: f32) -> WireNode {
        let mut node = node(id, parent);
        (node.weight, node.min_size, node.max_size) = (0.0, size, size);
        node
    }

    fn row_root() -> WireNode {
        let mut root = node(1, NO_NODE);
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
        let inputs = Inputs { rev: scene.revision(region).unwrap(), order: 0, w, h: 50.0, scale: 1.0 };
        let nodes = ids
            .iter()
            .map(|&(id, end)| ContentNode {
                handle: scene.handle(id).unwrap(),
                parent: scene.node(id).unwrap().parent,
                end,
            })
            .collect();
        let rects = ids.iter().map(|_| Rect { w: 10.0, h: 10.0, ..Rect::default() }).collect();
        RegionLayout::new(scene.handle(region).unwrap(), inputs, 0, nodes, rects, GlyphList::default())
    }

    fn text_of(out: &mut GlyphList, node: u32) {
        let start = out.glyphs.len() as u32;
        out.glyphs.push(Glyph { rect: [12.0, 12.0, 5.0, 5.0], ..Default::default() });
        out.runs.push(TextRun { node, start, end: start + 1, color: [1.0; 4], clip: NO_CLIP });
    }

    fn composed(scene: &SceneVersion, width: f32, contents: Vec<RegionLayout>) -> Stage {
        let mut stage = Stage::new();
        stage.show(scene, (width, 50.0), &Edits::default());
        for c in contents {
            stage.cache.accept(c.into(), |_| {});
        }
        stage.show(scene, (width, 50.0), &Edits::default());
        stage
    }

    #[test]
    fn a_region_without_content_shows_its_skeleton() {
        let mut skeleton = node(3, 2);
        (skeleton.flags, skeleton.layout) = (proto::scene::FLAG_SKELETON, proto::scene::LAYOUT_COLUMN);
        let scene = scene_of(&[row_root(), node(2, 1), skeleton, fixed(4, 3, 24.0)]);
        let drawn = composed(&scene, 150.0, Vec::new()).drawn();
        assert_eq!(drawn.len(), 4); // root, region, skeleton, bar
        assert_eq!(drawn[3].size, (150.0, 24.0));
    }

    #[test]
    fn children_of_an_easing_container_approach_their_new_place() {
        let mut root = row_root();
        root.flags = FLAG_EASE;
        let scene = scene_of(&[root, fixed(2, 1, 100.0), fixed(3, 1, 100.0)]);
        let mut stage = Stage::new();
        let mut edits = Edits::default();
        let start = Instant::now();
        // (width of the left node, milliseconds, where the right one is drawn)
        for (width, ms, x) in [(100.0, 0, 100.0), (20.0, 0, 100.0), (20.0, 35, 60.0), (20.0, 1000, 20.0)] {
            edits.begin_frame();
            edits.frame(scene.handle(2).unwrap(), Change::Size(width));
            stage.painted.set_time(start + Duration::from_millis(ms));
            stage.show(&scene, (300.0, 50.0), &edits);
            assert_eq!(stage.drawn()[2].at.0, x);
        }
        assert!(!stage.painted.moving());
    }

    #[test]
    fn region_content_moves_into_its_box_and_is_clipped() {
        let scene = scene_of(&[row_root(), fixed(2, 1, 100.0), fixed(3, 1, 100.0), node(4, 3)]);
        let mut inside = content(&scene, &[(3, 2), (4, 2)], 100.0);
        (inside.rects[1].x, inside.rects[1].y) = (10.0, 10.0);
        text_of(&mut inside.glyphs, 1);
        let drawn = composed(&scene, 150.0, vec![inside]).drawn();
        assert_eq!(drawn.len(), 5); // root, left, right, right's child and its glyph
        assert_eq!((drawn[3].at, drawn[3].clip), ((110.0, 10.0), [100.0, 0.0, 150.0, 50.0]));
        assert_eq!((drawn[4].at, drawn[4].clip), ((112.0, 12.0), drawn[3].clip));
        assert!(drawn[4].glyph && !drawn[3].glyph);
    }

    #[test]
    fn hidden_and_repainted_content_follows_the_newest_scene() {
        let (region, card, label) = (node(2, 1), node(3, 2), node(4, 3));
        let mut text = node(5, 2);
        text.kind = NODE_KIND_TEXT;
        let words = WireText::new(5, "hi", 14.0).0;
        let mut patches: Vec<_> = [row_root(), region, card, label]
            .map(|node| Patch::Insert { node, before: None, text: None })
            .to_vec();
        patches.push(Patch::Insert { node: text, before: None, text: Some(words) });
        let first = SceneVersion::default().apply(&Commit { seq: 1, ack_seq: 0, patches }).unwrap();
        let mut laid_out = content(&first, &[(2, 4), (3, 3), (4, 3), (5, 4)], 150.0);
        text_of(&mut laid_out.glyphs, 2);
        text_of(&mut laid_out.glyphs, 3);
        let mut stage = composed(&first, 150.0, vec![laid_out]);
        assert_eq!(stage.drawn().len(), 7);

        // new words need a new layout; until it is there, nothing looks different
        let patches = vec![Patch::SetText { node: 5, text: Some(WireText::new(5, "ho", 14.0).0) }];
        let reworded = first.apply(&Commit { seq: 2, ack_seq: 0, patches }).unwrap();
        stage.show(&reworded, (150.0, 50.0), &Edits::default());
        assert_eq!((stage.written(), stage.drawn().len()), (0, 7));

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
        stage.show(&next, (150.0, 50.0), &Edits::default());
        let drawn = stage.drawn();
        assert_eq!(drawn.len(), 4); // root, region, text and its glyph: the hidden label's is gone too
        assert_eq!((drawn[2].color, drawn[3].color), (rgba8(red.color), rgba8(lit.color)));

        // an edit shows the card again, in the same range
        let mut edits = Edits::default();
        edits.frame(next.handle(3).unwrap(), Change::Visible(true));
        stage.show(&next, (150.0, 50.0), &edits);
        assert_eq!(stage.drawn().len(), 7);
    }

    #[test]
    fn lifted_boxes_are_drawn_on_top_and_unclipped() {
        let scene = scene_of(&[row_root(), node(2, 1), node(3, 1)]);
        let mut edits = Edits::default();
        let card = scene.handle(2).unwrap();
        edits.frame(card, Change::At(100.0, 5.0));
        edits.frame(card, Change::Raise);
        let mut stage = Stage::new();
        stage.show(&scene, (150.0, 50.0), &edits);
        let drawn = stage.drawn();
        assert_eq!(drawn.len(), 3);
        assert_eq!((drawn[2].at, drawn[2].clip), ((100.0, 5.0), NO_CLIP));
    }

    #[test]
    fn what_is_raised_stays_in_its_layer() {
        let mut root = row_root();
        root.layout = LAYOUT_STACK;
        let mut page = node(2, 1);
        page.layout = LAYOUT_ROW;
        let blue = |mut node: WireNode| {
            node.color = [0.0, 0.0, node.id as f32 / 255.0, 1.0];
            node
        };
        let scene = scene_of(&[root, page, node(5, 1), node(3, 2), node(4, 2)].map(blue));
        let mut edits = Edits::default();
        edits.frame(scene.handle(3).unwrap(), Change::Raise);
        let mut stage = Stage::new();
        stage.show(&scene, (150.0, 50.0), &edits);
        assert_eq!(stage.drawn().iter().map(|d| d.color[2]).collect::<Vec<_>>(), [1, 2, 4, 3, 5]);
    }

    #[test]
    fn what_was_given_back_is_written_again() {
        let (scene, mut stage) = cards(false);
        let (size, before) = ((300.0, 50.0), stage.drawn());
        assert!(stage.painted.instances() > 0);
        stage.painted.clear(&mut stage.ranges);
        assert!(stage.ranges.unused() && stage.painted.instances() == 0);
        stage.show(&scene, size, &Edits::default());
        assert_eq!(stage.drawn(), before);
        assert_eq!(stage.written(), stage.painted.draws().iter().map(|(d, _)| (d.end - d.start) as usize).sum::<usize>());
    }

    #[test]
    fn clipped_old_content_is_covered() {
        let scene = scene_of(&[row_root(), node(2, 1), node(3, 2)]);
        let old = content(&scene, &[(2, 2), (3, 2)], 80.0); // laid out for another width
        let drawn = composed(&scene, 150.0, vec![old]).drawn();
        assert_eq!(drawn.len(), 4); // root, region, child, barrier
        assert_eq!((drawn[3].color, drawn[3].size), (rgba8(BARRIER), (150.0, 50.0)));
    }

    /// Two regions, the left one with the cards 4, with 5 in it, and 6, each with a glyph.
    fn cards(ease: bool) -> (SceneVersion, Stage) {
        let mut list = fixed(2, 1, 100.0);
        list.flags = if ease { FLAG_EASE } else { 0 };
        let scene = scene_of(&[row_root(), list, fixed(3, 1, 100.0), node(4, 2), node(5, 4), node(6, 2), node(7, 3)]);
        let (mut left, right) =
            (content(&scene, &[(2, 4), (4, 3), (5, 3), (6, 4)], 100.0), content(&scene, &[(3, 2), (7, 2)], 100.0));
        for (i, x) in [(1, 10.0), (2, 12.0), (3, 30.0)] {
            left.rects[i].x = x;
            text_of(&mut left.glyphs, i as u32);
        }
        let stage = composed(&scene, 300.0, vec![left, right]);
        (scene, stage)
    }

    #[test]
    fn only_what_changes_is_written() {
        let (scene, mut stage) = cards(false);
        let size = (300.0, 50.0);
        stage.show(&scene, size, &Edits::default());
        assert_eq!(stage.written(), 0);

        let mut edits = Edits::default();
        edits.frame(scene.handle(7).unwrap(), Change::Color([9; 4]));
        stage.show(&scene, size, &edits);
        assert_eq!(stage.written(), 1); // the right region
        assert!(stage.drawn().iter().any(|d| d.color == [9; 4]));
        stage.show(&scene, size, &edits);
        assert_eq!(stage.written(), 0); // still hovered
        stage.show(&scene, size, &Edits::default());
        assert_eq!(stage.written(), 1);

        let mut lit = node(6, 2);
        lit.color = [0.0, 0.0, 1.0, 1.0];
        let next = scene.apply(&Commit { seq: 2, ack_seq: 0, patches: vec![Patch::SetNode { node: lit }] }).unwrap();
        stage.show(&next, size, &Edits::default());
        assert_eq!(stage.written(), 6); // the left region
    }

    #[test]
    fn a_dragged_card_only_moves_in_the_position_table() {
        let (scene, mut stage) = cards(false);
        let card = scene.handle(4).unwrap();
        let mut drag = |x| {
            let mut edits = Edits::default();
            edits.frame(card, Change::At(x, 20.0));
            edits.frame(card, Change::Raise);
            stage.show(&scene, (300.0, 50.0), &edits);
            (stage.written(), stage.drawn())
        };
        let (written, first) = drag(150.0);
        assert_eq!((written, first.len()), (6, 10));
        let (written, drawn) = drag(160.0);
        assert_eq!(written, 0);
        // the card, its glyph, its child and the child's glyph come last, not clipped
        let last: Vec<_> = drawn[6..].iter().map(|d| (d.at, d.glyph)).collect();
        assert_eq!(last, [((160.0, 20.0), false), ((162.0, 32.0), true), ((162.0, 20.0), false), ((162.0, 32.0), true)]);
        assert!(drawn[6..].iter().all(|d| d.clip == NO_CLIP));
        assert_eq!(drawn[2].at, (30.0, 0.0)); // the other card stays

        stage.show(&scene, (300.0, 50.0), &Edits::default());
        assert_eq!((stage.written(), stage.drawn()[2].at), (6, (10.0, 0.0)));
    }

    #[test]
    fn more_slots_move_the_boxes_but_rewrite_no_region() {
        let regions = (2..42).map(|id| fixed(id, 1, 5.0));
        let few = scene_of(&[row_root(), fixed(50, 1, 5.0), node(51, 50)]);
        let inside = content(&few, &[(50, 2), (51, 2)], 5.0);
        let mut stage = composed(&few, 300.0, vec![inside]);
        let before = stage.drawn();

        let patches = regions.map(|node| Patch::Insert { node, before: None, text: None }).collect();
        let many = few.apply(&Commit { seq: 2, ack_seq: 0, patches }).unwrap();
        let table = |stage: &Stage| stage.painted.table().map(|t| (t.start, t.boxes_at)).unwrap();
        let first = table(&stage);
        stage.show(&many, (300.0, 50.0), &Edits::default());
        assert!(first.1 == 16 && table(&stage).1 == 64 && table(&stage).0 != first.0);
        assert_eq!(stage.written_to_regions(), 0);
        let drawn = stage.drawn();
        assert_eq!(drawn.len(), before.len() + 40);
        assert_eq!(drawn[..3], before[..]); // root, region and what is in it
    }

    #[test]
    fn cards_ease_back_without_being_written_again() {
        let (scene, mut stage) = cards(true);
        let start = Instant::now();
        let mut edits = Edits::default();
        edits.frame(scene.handle(4).unwrap(), Change::At(50.0, 0.0));
        let mut show = |ms, edits: &Edits| {
            stage.painted.set_time(start + Duration::from_millis(ms));
            stage.show(&scene, (300.0, 50.0), edits);
            (stage.drawn()[2].at.0, stage.written(), stage.painted.moving())
        };
        assert_eq!(show(0, &edits), (50.0, 6, false));
        // from where it was dropped; it was written for its own entry and keeps that
        assert_eq!(show(10, &Edits::default()), (50.0, 0, true));
        assert_eq!(show(45, &Edits::default()), (30.0, 0, true));
        assert_eq!(show(1000, &Edits::default()), (10.0, 6, false));
    }

    #[test]
    fn a_window_draws_only_a_few_times_its_area() {
        let size = (100.0, 50.0);
        let mut root = row_root();
        root.layout = proto::scene::LAYOUT_STACK;
        let layers = (2..14).map(|id| {
            let mut layer = node(id, 1);
            layer.layout = proto::scene::LAYOUT_STACK;
            layer.color = [0.0, 0.0, id as f32 / 255.0, 0.5];
            layer
        });
        let scene = scene_of(&std::iter::once(root).chain(layers).collect::<Vec<_>>());
        let mut stage = Stage::new();
        stage.show(&scene, size, &Edits::default());
        let blue = |stage: &Stage| stage.drawn().iter().map(|d| d.color[2]).collect::<Vec<_>>();
        assert_eq!(blue(&stage), [255, 2, 3, 4, 5, 6, 7, 8]);
        // the one being dragged is not what is left out
        let mut edits = Edits::default();
        edits.frame(scene.handle(13).unwrap(), Change::Raise);
        stage.show(&scene, size, &edits);
        assert_eq!(blue(&stage), [255, 2, 3, 4, 5, 6, 7, 13]);

        // the same within one region
        let nodes: Vec<_> = [row_root(), node(2, 1)].into_iter().chain((3..15).map(|id| node(id, 2))).collect();
        let scene = scene_of(&nodes);
        let ids: Vec<_> = std::iter::once((2, 13)).chain((3..15).map(|id| (id, id - 1))).collect();
        let mut full = content(&scene, &ids, 100.0);
        for rect in &mut full.rects {
            (rect.w, rect.h) = size;
        }
        assert_eq!(composed(&scene, 100.0, vec![full]).drawn().len(), 8);
    }

    #[test]
    fn what_an_opaque_box_covers_is_not_drawn() {
        let drawn = |alpha: f32, radius: f32| {
            let mut root = row_root();
            root.layout = proto::scene::LAYOUT_STACK;
            let mut top = node(3, 1);
            (top.color[3], top.radius) = (alpha, radius);
            let scene = scene_of(&[root, node(2, 1), top, node(4, 2)]);
            let stage = composed(&scene, 150.0, vec![content(&scene, &[(2, 2), (4, 2)], 150.0)]);
            let mut visible = crate::frame::Visible::default();
            let entry = Entry::new([20.0, 20.0], [20.0, 20.0, 170.0, 70.0]);
            assert!(visible.add(0, entry.clip, &[(&entry, stage.painted.draws())], (300.0, 300.0)));
            let count = visible.lists().map(|(_, _, draws)| draws.len()).sum::<usize>();
            count
        };
        assert_eq!(drawn(0.5, 0.0), 3); // root and region, its content, the box on top
        assert_eq!(drawn(1.0, 4.0), 3);
        assert_eq!(drawn(1.0, 0.0), 1);
    }

    #[test]
    fn hidden_regions_keep_their_range_and_removed_ones_give_it_back() {
        let (scene, mut stage) = cards(false);
        let size = (300.0, 50.0);
        let mut edits = Edits::default();
        edits.frame(scene.handle(2).unwrap(), Change::Visible(false));
        stage.show(&scene, size, &edits);
        assert_eq!(stage.drawn().len(), 3); // root, the right region and what is in it
        stage.show(&scene, size, &Edits::default());
        assert_eq!(stage.written_to_regions(), 0);
        assert_eq!(stage.drawn().len(), 10);

        let patches = vec![Patch::Remove { node: 2 }];
        let next = scene.apply(&Commit { seq: 2, ack_seq: 0, patches }).unwrap();
        stage.show(&next, size, &Edits::default());
        assert!(!stage.ranges.unused());
        stage.painted.clear(&mut stage.ranges);
        assert!(stage.ranges.unused());
    }
}
