//! Input and the behaviour runtime, on the render thread. Events are handled in the order
//! they happened, against the last composed frame. Active behaviours then run once per frame.

mod hit;

use crate::frame::DrawList;
use crate::scene::{Change, Edits, Handle, Reorder, SceneVersion};
use proto::{
    caps::MAX_DEPTH,
    program::{run, Effect, Host, InputKind, NodeId, Phase, Side, Slots, Value, NO_NODE},
    scene::{
        WireBehavior, BEHAVIOR_DELEGATED, BEHAVIOR_INTENTS, DIR_COLUMN, LAYOUT_COLUMN, LAYOUT_FLEX,
        LAYOUT_PLACED, TRIGGER_CLICK, TRIGGER_DRAG, TRIGGER_HOVER, TRIGGER_KEY,
    },
    Drag, EventWriter, Shm,
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

const ESCAPE: char = '\u{1b}';
const MAX_QUEUED: usize = 256;

/// Positions are logical px.
#[derive(Clone, Copy, Debug)]
pub enum Input {
    Move(f32, f32),
    Leave, // the pointer left the window
    Button { button: u8, down: bool }, // 0 left, 1 right, 2 middle
    Key(char),
    FocusLost,
}

/// Queue an event for the next frame. Only the last of consecutive moves is kept.
pub fn queue(list: &mut Vec<Input>, input: Input) {
    if matches!(input, Input::Move(..)) {
        if let Some(last @ Input::Move(..)) = list.last_mut() {
            *last = input;
            return;
        }
    }
    if list.len() < MAX_QUEUED {
        list.push(input);
    }
}

/// What the runtime reads.
pub struct World<'a> {
    pub scene: &'a SceneVersion,
    pub screen: &'a DrawList, // the last composed frame
    pub shm: &'a Shm,
    pub now: Instant,
}

/// A behaviour that is running.
struct Active {
    behavior: Arc<WireBehavior>, // as it was at the start
    pressed: Handle,
    id: u64,
    slots: Slots,
    origin: (f32, f32), // the pointer, at the start or at the press
    started: Instant,
    last: Instant,
    grabs: Vec<(Handle, (f32, f32))>, // where translated nodes were before the first move
    gate: Option<Gate>,
    intents: Option<Intents>,
}

/// A drag of a child of an app-placed container that the app is told about.
struct Intents {
    container: Handle,
    sent: Option<Drag>, // the newest
}

/// After a new order preview, the next one has to wait until it is on screen and the pointer
/// has moved since: otherwise whatever slides under a resting pointer reorders again.
#[derive(Clone, Copy)]
struct Gate {
    rev: u64,
    seen: Option<(f32, f32)>, // the pointer when the preview showed up
}

impl Gate {
    fn shut(&self, pointer: (f32, f32)) -> bool {
        self.seen.is_none_or(|(x, y)| (pointer.0 - x).abs() + (pointer.1 - y).abs() < 1.0)
    }
}

/// The position `node` had when it was first translated.
fn grabbed(grabs: &mut Vec<(Handle, (f32, f32))>, screen: &DrawList, node: Handle) -> Option<(f32, f32)> {
    if let Some(&(_, at)) = grabs.iter().find(|g| g.0 == node) {
        return Some(at);
    }
    let i = screen.nodes.iter().position(|n| n.handle == node)?;
    let at = (screen.rects[i].x, screen.rects[i].y);
    grabs.push((node, at));
    Some(at)
}

/// A button that is held down.
struct Press {
    button: u8,
    at: (f32, f32),
    armed: Option<(Arc<WireBehavior>, Handle)>, // a drag that has not moved far enough
    drag: Option<Active>,
    click: Option<Active>,
}

#[derive(Default)]
pub struct Runtime {
    pointer: (f32, f32),
    inside: bool, // the pointer is in the window
    press: Option<Press>,
    hovers: Vec<Active>,
    gestures: u64, // ids handed out
    drags: u64,    // `Drag::seq` handed out
    newest_drag: u64, // gesture id
    timeouts: Vec<(u64, Instant)>, // event seq of a drop, and when to stop holding the card
    events: EventWriter,
    effects: Vec<Effect>, // scratch
    pub edits: Edits,
}

/// What a program can see.
struct Screen<'a> {
    world: &'a World<'a>,
    edits: &'a Edits,
    pressed: Handle,
    pointer: (f32, f32),
    delta: (f32, f32),
    time: f32,
    dt: f32,
}

impl Host for Screen<'_> {
    fn input(&self, kind: InputKind) -> f32 {
        match kind {
            InputKind::PointerX => self.pointer.0,
            InputKind::PointerY => self.pointer.1,
            InputKind::PointerDx => self.delta.0,
            InputKind::PointerDy => self.delta.1,
            InputKind::Time => self.time,
            InputKind::Dt => self.dt,
        }
    }

    fn pressed(&self) -> Option<NodeId> {
        Some(self.pressed.id)
    }

    fn rect(&self, node: NodeId) -> Option<[f32; 4]> {
        let screen = self.world.screen;
        let handle = self.world.scene.handle(node)?;
        let i = screen.nodes.iter().position(|n| n.live && n.handle == handle)?;
        let r = &screen.rects[i];
        Some([r.x, r.y, r.w, r.h])
    }

    fn visible(&self, node: NodeId) -> bool {
        let scene = self.world.scene;
        let mut cur = node;
        for _ in 0..=MAX_DEPTH {
            let (Some(n), Some(handle)) = (scene.node(cur), scene.handle(cur)) else { return false };
            if !self.edits.visible(handle).unwrap_or(n.visible != 0) {
                return false;
            }
            if n.parent == NO_NODE {
                return true;
            }
            cur = n.parent;
        }
        false
    }

    fn prev_sibling(&self, node: NodeId) -> Option<NodeId> {
        let (scene, reorders) = (self.world.scene, self.edits.reorders());
        let siblings = scene.children_with(scene.parent_with(node, reorders)?, reorders);
        let at = siblings.iter().position(|&s| s == node)?;
        siblings.get(at.checked_sub(1)?).copied()
    }

    // The queries below look at slots: translated and raised nodes are where they would be
    // without that.

    fn child_at(&self, container: NodeId, x: f32, y: f32) -> Option<NodeId> {
        let screen = self.world.screen;
        let handle = self.world.scene.handle(container)?;
        let i = screen.nodes.iter().position(|n| n.live && n.handle == handle)?;
        let (mut child, mut found) = (i + 1, None);
        while child < screen.nodes[i].end as usize {
            let n = &screen.nodes[child];
            // the barrier has the region's own handle
            if n.live && n.handle != handle && hit::contains(&screen.rects[child], x, y) {
                found = Some(n.handle.id);
            }
            child = (n.end as usize).max(child + 1);
        }
        found
    }

    fn container_at(&self, x: f32, y: f32, tag: u32) -> Option<NodeId> {
        if tag == 0 {
            return None;
        }
        let screen = self.world.screen;
        (0..screen.nodes.len()).rev().find_map(|i| {
            let n = &screen.nodes[i];
            let tagged = self.world.scene.resolve(n.handle).is_some_and(|w| w.tag == tag);
            (tagged && n.live && hit::contains(&screen.rects[i], x, y)).then_some(n.handle.id)
        })
    }

    fn can_instantiate(&self, template: NodeId) -> bool {
        self.edits.can_instantiate(self.world.scene, template)
    }

    fn over(&self, node: NodeId) -> bool {
        hit::path(self.world.screen, self.pointer.0, self.pointer.1).any(|h| h.id == node)
    }

    /// Among siblings: past `over` in the direction of travel. From elsewhere: the half of
    /// `over` the pointer is in.
    fn side_of(&self, over: NodeId, card: NodeId) -> Side {
        let (scene, reorders) = (self.world.scene, self.edits.reorders());
        let Some(parent) = scene.parent_with(over, reorders) else { return Side::Before };
        let siblings = scene.children_with(parent, reorders);
        let at = |id: NodeId| siblings.iter().position(|&s| s == id);
        if let (Some(a), Some(b)) = (at(card), at(over)) {
            return if a < b { Side::After } else { Side::Before };
        }
        let column = scene.node(parent).is_some_and(|p| {
            p.layout == LAYOUT_COLUMN || (p.layout == LAYOUT_FLEX && p.direction == DIR_COLUMN)
        });
        let past = self.rect(over).is_some_and(|[x, y, w, h]| {
            if column { self.pointer.1 > y + h / 2.0 } else { self.pointer.0 > x + w / 2.0 }
        });
        if past { Side::After } else { Side::Before }
    }
}

/// The innermost node on the path that a behaviour of this trigger listens to, and the
/// first such behaviour.
fn find(world: &World, path: &[Handle], wanted: impl Fn(&WireBehavior) -> bool) -> Option<(Arc<WireBehavior>, Handle)> {
    path.iter().find_map(|&h| {
        let b = world.scene.behaviors().iter().find(|b| wanted(b) && listens(world, b, h))?;
        Some((b.clone(), h))
    })
}

/// Whether `node` is what the behaviour is on: its node, or for a delegated one, a child.
fn listens(world: &World, b: &WireBehavior, node: Handle) -> bool {
    if b.flags & BEHAVIOR_DELEGATED != 0 {
        world.scene.resolve(node).is_some_and(|n| n.parent == b.node)
    } else {
        node.id == b.node
    }
}

/// Whether an active behaviour can go on.
fn exists(world: &World, a: &Active) -> bool {
    world.scene.resolve(a.pressed).is_some() && world.scene.behaviors().iter().any(|b| b.id == a.behavior.id)
}

impl Runtime {
    /// Set where the pointer is, without an event.
    pub fn place(&mut self, pointer: (f32, f32), inside: bool) {
        (self.pointer, self.inside) = (pointer, inside);
    }

    pub fn dragging(&self) -> bool {
        self.press.as_ref().is_some_and(|p| p.drag.is_some())
    }

    /// What the app is to be told about the running drag.
    pub fn drag(&self) -> Option<Drag> {
        self.press.as_ref()?.drag.as_ref()?.intents.as_ref()?.sent
    }

    /// The gesture of the newest drag the app was told about, 0 without one.
    pub fn newest_drag(&self) -> u64 {
        self.newest_drag
    }

    /// Handle the events of one frame, then run what is active.
    pub fn step(&mut self, inputs: &[Input], world: &World) {
        self.edits.begin_frame();
        for &input in inputs {
            self.handle(input, world);
        }
        self.tick(world);
    }

    /// Track the pointer while there is no scene to run anything on.
    pub fn idle(&mut self, inputs: &[Input]) {
        for &input in inputs {
            match input {
                Input::Move(x, y) => (self.pointer, self.inside) = ((x, y), true),
                Input::Leave => self.inside = false,
                _ => {}
            }
        }
    }

    fn handle(&mut self, input: Input, world: &World) {
        match input {
            Input::Move(x, y) => {
                (self.pointer, self.inside) = ((x, y), true);
                self.start_drag(world);
            }
            Input::Leave => self.inside = false,
            Input::Button { button, down: true } => self.button_down(button, world),
            Input::Button { button, down: false } => self.button_up(button, world),
            Input::Key(ESCAPE) if self.press.as_ref().is_some_and(|p| p.drag.is_some() || p.click.is_some()) => {
                self.abort(world);
            }
            Input::Key(key) => self.key(key, world),
            Input::FocusLost => self.abort(world),
        }
    }

    fn button_down(&mut self, button: u8, world: &World) {
        if self.press.is_some() || !self.inside {
            return;
        }
        let path: Vec<Handle> = hit::path(world.screen, self.pointer.0, self.pointer.1).collect();
        let armed = find(world, &path, |b| b.trigger == TRIGGER_DRAG && b.button == button);
        let click = find(world, &path, |b| b.trigger == TRIGGER_CLICK && b.button == button);
        if armed.is_none() && click.is_none() {
            return;
        }
        let click = click.and_then(|(b, h)| self.start(b, h, self.pointer, world));
        self.press = Some(Press { button, at: self.pointer, armed, drag: None, click });
    }

    fn start_drag(&mut self, world: &World) {
        let Some(press) = self.press.as_mut() else { return };
        let (dx, dy) = (self.pointer.0 - press.at.0, self.pointer.1 - press.at.1);
        let at = press.at;
        let Some((behavior, pressed)) = press.armed.take_if(|(b, _)| dx * dx + dy * dy > b.slop_px * b.slop_px) else {
            return;
        };
        // the press became a drag, so it is no click
        if let Some(click) = press.click.take() {
            self.end(click, Phase::Cancel, world);
        }
        if world.scene.resolve(pressed).is_some() {
            let drag = self.start(behavior, pressed, at, world);
            if let Some(press) = self.press.as_mut() {
                press.drag = drag;
            }
        }
    }

    fn button_up(&mut self, button: u8, world: &World) {
        let Some(press) = self.press.take_if(|p| p.button == button) else { return };
        if let Some(mut drag) = press.drag {
            if exists(world, &drag) {
                self.run(&mut drag, Phase::Move, world); // at the final pointer
                self.end(drag, Phase::Release, world);
            } else {
                self.end(drag, Phase::Cancel, world);
            }
        }
        if let Some(click) = press.click {
            let over = hit::path(world.screen, self.pointer.0, self.pointer.1).any(|h| h == click.pressed);
            let phase = if over && exists(world, &click) { Phase::Release } else { Phase::Cancel };
            self.end(click, phase, world);
        }
    }

    /// Abandon whatever the held button was doing.
    fn abort(&mut self, world: &World) {
        let Some(press) = self.press.take() else { return };
        for active in [press.drag, press.click].into_iter().flatten() {
            self.end(active, Phase::Cancel, world);
        }
    }

    fn key(&mut self, key: char, world: &World) {
        let bound: Vec<_> = world.scene.behaviors().iter()
            .filter(|b| b.trigger == TRIGGER_KEY && b.key == key as u32)
            .cloned()
            .collect();
        for b in bound {
            let Some(node) = world.scene.handle(b.node) else { continue };
            if let Some(active) = self.start(b, node, self.pointer, world) {
                self.end(active, Phase::Release, world);
            }
        }
    }

    fn tick(&mut self, world: &World) {
        self.timeouts.retain(|&(seq, until)| {
            let waiting = world.now < until;
            if !waiting {
                self.edits.give_up(seq);
            }
            waiting
        });
        self.tick_hovers(world);
        let Some(mut press) = self.press.take() else { return };
        // later edits win: a click over a hover, a drag over both
        for slot in [&mut press.click, &mut press.drag] {
            let Some(mut active) = slot.take() else { continue };
            if exists(world, &active) {
                if let Some(gate) = active.gate.as_mut() {
                    if gate.seen.is_none() && world.screen.order >= gate.rev {
                        gate.seen = Some(self.pointer);
                    }
                }
                self.run(&mut active, Phase::Move, world);
                self.track(&mut active, world);
                *slot = Some(active);
            } else {
                self.end(active, Phase::Cancel, world);
            }
        }
        self.press = Some(press);
    }

    fn tick_hovers(&mut self, world: &World) {
        // nothing hovers during a drag
        let path: Vec<Handle> = if self.inside && !self.dragging() {
            hit::path(world.screen, self.pointer.0, self.pointer.1).collect()
        } else {
            Vec::new()
        };
        let wanted: Vec<(Arc<WireBehavior>, Handle)> = world.scene.behaviors().iter()
            .filter(|b| b.trigger == TRIGGER_HOVER)
            .filter_map(|b| Some((b.clone(), *path.iter().find(|&&h| listens(world, b, h))?)))
            .collect();

        for mut active in std::mem::take(&mut self.hovers) {
            let id = active.behavior.id;
            if !exists(world, &active) {
                self.end(active, Phase::Cancel, world);
            } else if wanted.iter().any(|(b, h)| b.id == id && *h == active.pressed) {
                self.run(&mut active, Phase::Move, world);
                self.hovers.push(active);
            } else {
                self.end(active, Phase::Release, world);
            }
        }
        for (b, h) in wanted {
            if self.hovers.iter().any(|a| a.behavior.id == b.id) {
                continue;
            }
            if let Some(mut active) = self.start(b, h, self.pointer, world) {
                self.run(&mut active, Phase::Move, world);
                self.hovers.push(active);
            }
        }
    }

    /// None if the app is so far behind that the end could not be reported.
    fn start(&mut self, behavior: Arc<WireBehavior>, pressed: Handle, origin: (f32, f32), world: &World) -> Option<Active> {
        if !self.events.reserve(world.shm) {
            return None;
        }
        self.gestures += 1;
        let slots = Slots::new(&behavior.program);
        let (id, started, last) = (self.gestures, world.now, world.now);
        let (grabs, gate) = (Vec::new(), None);
        let container = (behavior.trigger == TRIGGER_DRAG && behavior.flags & BEHAVIOR_INTENTS != 0)
            .then(|| world.scene.handle(world.scene.resolve(pressed)?.parent))
            .flatten()
            .filter(|&c| world.scene.resolve(c).is_some_and(|n| n.layout == LAYOUT_PLACED));
        let intents = container.map(|container| Intents { container, sent: None });
        let mut active = Active { behavior, pressed, id, slots, origin, started, last, grabs, gate, intents };
        // a card that is still held from an earlier drop goes on from there
        if let Some(at) = self.edits.held(pressed) {
            active.grabs.push((pressed, at));
        }
        // before any preview can move its slot
        grabbed(&mut active.grabs, world.screen, pressed);
        self.run(&mut active, Phase::Start, world);
        Some(active)
    }

    /// Bring what the app is told about a drag up to date.
    fn track(&mut self, active: &mut Active, world: &World) {
        let Some(intents) = active.intents.as_mut() else { return };
        let screen = world.screen;
        let corner_of = |handle: Handle| {
            let i = screen.nodes.iter().position(|n| n.live && n.handle == handle)?;
            Some((screen.rects[i].x, screen.rects[i].y))
        };
        let (Some(origin), Some(slot)) = (corner_of(intents.container), corner_of(active.pressed)) else { return };
        let at = self.edits.position(active.pressed).unwrap_or(slot);
        let pointer = [self.pointer.0 - origin.0, self.pointer.1 - origin.1];
        let card_at = [at.0 - origin.0, at.1 - origin.1];
        if intents.sent.is_some_and(|s| (s.pointer, s.card_at) == (pointer, card_at)) {
            return;
        }
        self.drags += 1;
        self.newest_drag = active.id;
        intents.sent = Some(Drag {
            gesture: active.id,
            seq: self.drags,
            container: intents.container.id,
            card: active.pressed.id,
            pointer,
            card_at,
        });
    }

    /// Run the last phase, and report the end if the app has to know.
    fn end(&mut self, mut active: Active, phase: Phase, world: &World) {
        let emit = self.run(&mut active, phase, world);
        let cancelled = phase == Phase::Cancel;
        if cancelled {
            self.edits.cancel(active.id);
        } else {
            self.track(&mut active, world);
        }
        // a drop is always reported, with a value of its own
        let mut drop = active.intents.as_ref().and_then(|i| i.sent);
        if let Some(drop) = drop.as_mut() {
            self.drags += 1;
            drop.seq = self.drags;
        }
        // the card stays where it was released until the app has answered
        if drop.is_some() && !cancelled {
            if let Some((x, y)) = self.edits.position(active.pressed) {
                self.edits.keep(active.pressed, Change::At(x, y), active.id);
                if self.edits.raised(active.pressed) {
                    self.edits.keep(active.pressed, Change::Raise, active.id);
                }
            }
        }
        let instance = self.edits.instance_of(active.id);
        if emit.is_none() && drop.is_none() && !self.edits.holds(active.id) {
            self.events.release();
        } else if let Some(seq) =
            self.events.publish(world.shm, active.behavior.id, cancelled, emit, instance, drop)
        {
            self.edits.seal(active.id, seq);
            let wait = active.behavior.drop_timeout_ms;
            if drop.is_some() && !cancelled && wait != 0 {
                self.timeouts.push((seq, world.now + Duration::from_millis(wait.into())));
            }
        }
    }

    /// Run one phase and apply its effects. Returns what it emitted.
    fn run(&mut self, active: &mut Active, phase: Phase, world: &World) -> Option<(u32, [Value; 3])> {
        let dt = world.now.saturating_duration_since(active.last).as_secs_f32();
        active.last = world.now;
        let screen = Screen {
            world,
            edits: &self.edits,
            pressed: active.pressed,
            pointer: self.pointer,
            delta: (self.pointer.0 - active.origin.0, self.pointer.1 - active.origin.1),
            time: world.now.saturating_duration_since(active.started).as_secs_f32(),
            dt,
        };
        let before = active.slots;
        let effects = &mut self.effects;
        run(&active.behavior.program, phase, &screen, &mut active.slots, |e| effects.push(e));

        let mut emitted = None;
        let mut reorder = None;
        let mut instance = None;
        for effect in self.effects.drain(..) {
            let (node, change) = match effect {
                Effect::SetColor { node, rgba } => (node, Change::Color(rgba)),
                Effect::SetBorderColor { node, rgba } => (node, Change::Border(rgba)),
                Effect::SetVisible { node, visible } => (node, Change::Visible(visible)),
                Effect::SetSize { node, size } => (node, Change::Size(size)),
                Effect::Raise { node } => (node, Change::Raise),
                Effect::Translate { node, dx, dy } => {
                    if let Some(node) = world.scene.handle(node) {
                        if let Some((x, y)) = grabbed(&mut active.grabs, world.screen, node) {
                            self.edits.frame(node, Change::At(x + dx, y + dy));
                        }
                    }
                    continue;
                }
                Effect::PreviewMove { node, anchor, side } => {
                    let handles = world.scene.handle(node).zip(world.scene.handle(anchor));
                    reorder = handles.map(|(node, anchor)| Reorder::Move { node, anchor, side }).or(reorder);
                    continue;
                }
                Effect::PreviewSwap { a, b } => {
                    let handles = world.scene.handle(a).zip(world.scene.handle(b));
                    reorder = handles.map(|(a, b)| Reorder::Swap { a, b }).or(reorder);
                    continue;
                }
                Effect::PreviewRemove { node } => {
                    reorder = world.scene.handle(node).map(|node| Reorder::Remove { node }).or(reorder);
                    continue;
                }
                Effect::Emit { tag, args } => {
                    emitted = Some((tag, args));
                    continue;
                }
                Effect::Instantiate { template, parent, before } => {
                    instance = Some((template, parent, before));
                    continue;
                }
            };
            let Some(node) = world.scene.handle(node) else { continue };
            // paint lasts a frame while the gesture does; sizes are kept
            if phase == Phase::Move && !matches!(change, Change::Size(_)) {
                self.edits.frame(node, change);
            } else {
                self.edits.keep(node, change, active.id);
            }
        }
        if let Some((template, parent, before)) = instance {
            self.edits.instantiate(active.id, world.scene, template, parent, before);
        }
        if let Some(reorder) = reorder.filter(|&r| self.edits.reorder_of(active.id) != Some(r)) {
            if let Some(region) = world.scene.reorder_region(&reorder) {
                if phase == Phase::Move && active.gate.is_some_and(|g| g.shut(self.pointer)) {
                    // not yet: forget what the program noted, so that it asks again
                    active.slots = before;
                } else {
                    self.edits.reorder(active.id, reorder, region);
                    active.gate = Some(Gate { rev: self.edits.order_rev(), seen: None });
                }
            }
        }
        emitted
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{self, RegionCache};
    use crate::gfx::Rect;
    use crate::layout::Scaffold;
    use crate::worker::{ContentNode, Inputs, RegionLayout};
    use proto::{
        program::{Instr, Op, WireProgram, NO_NODE},
        scene::{Commit, Patch, WireNode, LAYOUT_ROW},
    };

    #[test]
    fn a_drag_resizes_until_the_app_acks() {
        let mut root = WireNode::new(1, NO_NODE);
        root.layout = LAYOUT_ROW;
        let mut side = WireNode::new(2, 1);
        (side.weight, side.min_size, side.max_size) = (0.0, 100.0, 100.0);
        // the width follows the pointer's movement
        let moving = [
            Instr::new(Op::ConstNode, 0, 0, 0, 2),
            Instr::new(Op::Input, InputKind::PointerDx as u16, 0, 0, 0),
            Instr::new(Op::SetSize, 0, 1, 0, 0),
        ];
        let program = WireProgram::from_parts([&[], &moving, &[], &[]], &[]).unwrap();
        let mut patches: Vec<_> = [root, side, WireNode::new(3, 1)]
            .map(|node| Patch::Insert { node, before: None, text: None })
            .to_vec();
        patches.push(Patch::SetBehavior(Box::new(WireBehavior::new(7, 2, TRIGGER_DRAG, program))));
        let scene = SceneVersion::default().apply(&Commit { seq: 1, ack_seq: 0, patches }).unwrap();

        let (mut solver, mut cache, mut screen) = (Scaffold::new(), RegionCache::new(), DrawList::new());
        solver.solve(&scene, (300.0, 50.0), 1.0, &Edits::default());
        cache.update(&scene, solver.placed(), 1.0, |_| {});
        frame::compose(&scene, solver.placed(), &mut cache, &Edits::default(), 1.0, true, &mut screen);

        let (shm, _fd) = Shm::create().unwrap();
        let world = World { scene: &scene, screen: &screen, shm: &shm, now: Instant::now() };
        let mut runtime = Runtime::default();
        let node = scene.handle(2).unwrap();
        let press = Input::Button { button: 0, down: true };
        let release = Input::Button { button: 0, down: false };

        runtime.step(&[Input::Move(10.0, 10.0), press, Input::Move(60.0, 10.0)], &world);
        assert!(runtime.dragging());
        assert_eq!(runtime.edits.size(node), Some(50.0));
        runtime.step(&[Input::Key(ESCAPE)], &world);
        assert!(!runtime.dragging() && runtime.edits.size(node).is_none());
        assert!(shm.take_events().is_empty());

        runtime.step(&[release, Input::Move(10.0, 10.0), press, Input::Move(90.0, 10.0), release], &world);
        assert_eq!(runtime.edits.size(node), Some(80.0));
        let events = shm.take_events();
        assert_eq!((events.len(), events[0].behavior, events[0].cancelled, events[0].emit), (1, 7, false, None));

        runtime.edits.settle(&scene, |_| None);
        assert_eq!(runtime.edits.size(node), Some(80.0)); // not acked yet
        let acked = scene.apply(&Commit { seq: 2, ack_seq: events[0].seq, patches: vec![] }).unwrap();
        runtime.edits.settle(&acked, |_| None);
        assert_eq!(runtime.edits.size(node), None);
    }

    #[test]
    fn a_dropped_card_stays_until_the_app_acks_or_gives_up_waiting() {
        let mut root = WireNode::new(1, NO_NODE);
        root.layout = LAYOUT_ROW;
        let mut container = WireNode::new(2, 1);
        container.layout = LAYOUT_PLACED;
        let mut card = WireNode::new(3, 2);
        card.place = [10.0, 10.0, 50.0, 20.0];
        let moving = [
            Instr::new(Op::Pressed, 0, 0, 0, 0),
            Instr::new(Op::Input, InputKind::PointerDx as u16, 0, 0, 0),
            Instr::new(Op::Input, InputKind::PointerDy as u16, 0, 0, 0),
            Instr::new(Op::Translate, 0, 1, 2, 0),
        ];
        let program = WireProgram::from_parts([&[], &moving, &[], &[]], &[]).unwrap();
        let mut behavior = WireBehavior::new(7, 3, TRIGGER_DRAG, program);
        (behavior.flags, behavior.drop_timeout_ms) = (BEHAVIOR_INTENTS, 100);
        let mut patches: Vec<_> = [root, container, card]
            .map(|node| Patch::Insert { node, before: None, text: None })
            .to_vec();
        patches.push(Patch::SetBehavior(Box::new(behavior)));
        let scene = SceneVersion::default().apply(&Commit { seq: 1, ack_seq: 0, patches }).unwrap();

        let (mut solver, mut cache, mut screen) = (Scaffold::new(), RegionCache::new(), DrawList::new());
        solver.solve(&scene, (300.0, 50.0), 1.0, &Edits::default());
        cache.update(&scene, solver.placed(), 1.0, |_| {});
        let inputs = Inputs { rev: scene.revision(2).unwrap(), order: 0, w: 300.0, h: 50.0, scale: 1.0 };
        let nodes = [2, 3].map(|id| ContentNode {
            handle: scene.handle(id).unwrap(),
            parent: scene.node(id).unwrap().parent,
            end: 2,
        });
        let rects = vec![
            Rect { w: 300.0, h: 50.0, ..Rect::default() },
            Rect { x: 10.0, y: 10.0, w: 50.0, h: 20.0, ..Rect::default() },
        ];
        let handle = scene.handle(2).unwrap();
        let content = RegionLayout { handle, inputs, epoch: 0, nodes: nodes.to_vec(), rects, glyphs: Default::default() };
        cache.accept(content, |_| {});
        frame::compose(&scene, solver.placed(), &mut cache, &Edits::default(), 1.0, true, &mut screen);

        let (shm, _fd) = Shm::create().unwrap();
        let now = Instant::now();
        let world = World { scene: &scene, screen: &screen, shm: &shm, now };
        let mut runtime = Runtime::default();
        let node = scene.handle(3).unwrap();
        let press = Input::Button { button: 0, down: true };
        let release = Input::Button { button: 0, down: false };

        runtime.step(&[Input::Move(15.0, 15.0), press, Input::Move(115.0, 25.0)], &world);
        let drag = Drag { gesture: 1, seq: 1, container: 2, card: 3, pointer: [115.0, 25.0], card_at: [110.0, 20.0] };
        assert_eq!((runtime.drag(), runtime.newest_drag()), (Some(drag), 1));
        runtime.step(&[], &world);
        assert_eq!(runtime.drag(), Some(drag)); // nothing moved: the same value

        runtime.step(&[release], &world);
        assert_eq!(runtime.drag(), None);
        let events = shm.take_events();
        assert_eq!(events[0].drag, Some(Drag { seq: 2, ..drag }));
        runtime.step(&[], &world);
        assert_eq!(runtime.edits.position(node), Some((110.0, 20.0)));

        let acked = scene.apply(&Commit { seq: 2, ack_seq: events[0].seq, patches: vec![] }).unwrap();
        runtime.edits.settle(&acked, |_| None);
        assert_eq!(runtime.edits.position(node), None);

        // dropped again, and never acked
        runtime.step(&[Input::Move(15.0, 15.0), press, Input::Move(115.0, 25.0), release], &world);
        let later = World { scene: &scene, screen: &screen, shm: &shm, now: now + Duration::from_millis(99) };
        runtime.step(&[], &later);
        assert!(runtime.edits.position(node).is_some());
        let later = World { now: now + Duration::from_millis(100), ..later };
        runtime.step(&[], &later);
        assert_eq!(runtime.edits.position(node), None);
    }
}
