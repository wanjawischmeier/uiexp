//! Everything renderd keeps for one client. All coordinates in here are logical px relative
//! to the top-left corner of the window's content, which is inside its decorations: input, behaviours, the scaffold solve and what is shown.
//! The IPC thread builds a window, so that attaching allocates nothing on the render
//! thread, which owns it from then on.

use crate::desk::{self, Button};
use crate::frame::{self, decor::{Decor, Look}, Stats};
use crate::input::{self, Input};
use crate::gfx::{Ranges, Uploads, INSTANCE_BYTES};
use crate::ipc::Link;
use crate::layout::{LRect, Placed, Scaffold};
use crate::scene::{NewestDrag, SceneInbox, SceneVersion};
use crate::text::{Bitmap, Upload, WindowText, PAGE_SIZE};
use crate::worker::{Job, LayoutWorker, RegionResult, Retired};
use log::{debug, warn};
use proto::{caps::MAX_PLACED, scene::LAYOUT_PLACED, ContainerBox, IntentWriter, Shm};
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc::Receiver,
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

/// What updating a window costs in nodes if nothing has changed.
const IDLE_COST: usize = 16;

/// How long an app may take to answer a close request before the user can disconnect it.
const PATIENCE: Duration = Duration::from_secs(2);

pub struct Window {
    pub session: u64, // unique, so it also tells layout results of older clients apart
    pub pid: i32,
    pub shm: Arc<Shm>,
    pub seq: u64, // newest scene seen by the render thread
    pub last_update: Option<Instant>,
    pub link: Link,
    asked: Option<Instant>, // to close
    pub minimized: bool, // it has nothing on the GPU, and nothing is done for it
    pub dropped: bool,   // nor has it layouts, and its commits are not read
    frame: LRect, // on the surface, with the decorations
    rect: LRect,  // the content, likewise
    scale: f32,  // 0 until the window has a place
    moved: bool, // the surface does not show the new place yet
    pub covered: bool, // nothing of it could be seen in the last frame
    newest_drag: NewestDrag,
    inbox: SceneInbox,
    placed: Vec<Placed>,       // boxes of the current scene version
    cache: frame::RegionCache, // newest region contents
    text: Arc<Mutex<WindowText>>, // the render thread never locks it
    pages: Arc<AtomicUsize>,      // of the atlas
    glyphs: Receiver<Upload>,     // what they added to the atlas
    early: Option<Upload>,        // taken from `glyphs`, but for content that is not there yet
    pub painted: frame::Painted,
    pub decor: Decor,
    shown: frame::View, // as of the last compose, for input
    quiet: frame::Quiet,
    needs_solve: bool,  // the scene or the window changed
    needs_submit: bool, // regions need a job
    needs_compose: bool,
    scene: Option<Arc<SceneVersion>>, // what this frame shows
    settled: bool,                    // whether input has, as of this frame
    updated: bool,                    // in this frame, so there may be something to compose
    holding: bool,                    // a region is held on a fallback until input settles
    view: Option<(u64, u64, Arc<SceneVersion>)>, // with instances: of this scene seq and instance revision
    inputs: Vec<Input>, // since the last frame
    runtime: input::Runtime,
    dragging: bool,
    containers: Vec<ContainerBox>, // app-placed ones, of the last scaffold solve
    intents: IntentWriter,
    mouse: (f32, f32, u32), // as the app knows it
}

impl Window {
    pub fn new(
        session: u64,
        pid: i32,
        shm: Arc<Shm>,
        link: Link,
        newest_drag: NewestDrag,
        inbox: SceneInbox,
        (text, glyphs): (WindowText, Receiver<Upload>),
    ) -> Window {
        Window {
            session,
            pid,
            shm,
            seq: 0,
            last_update: None,
            link,
            asked: None,
            minimized: false,
            dropped: false,
            frame: LRect::default(),
            rect: LRect::default(),
            scale: 0.0,
            moved: false,
            covered: false,
            newest_drag,
            inbox,
            placed: Vec::new(),
            cache: frame::RegionCache::new(),
            pages: text.pages(),
            text: Arc::new(Mutex::new(text)),
            glyphs,
            early: None,
            painted: frame::Painted::default(),
            decor: Decor::new(),
            shown: frame::View::new(),
            quiet: frame::Quiet::new(),
            needs_solve: false,
            needs_submit: false,
            needs_compose: false,
            scene: None,
            settled: true,
            updated: false,
            holding: false,
            view: None,
            inputs: Vec::new(),
            runtime: input::Runtime::default(),
            dragging: false,
            containers: Vec::with_capacity(MAX_PLACED),
            intents: IntentWriter::default(),
            mouse: (0.0, 0.0, 0),
        }
    }

    /// Where the window is on the surface with its decorations, if it has a place.
    pub fn frame(&self) -> Option<LRect> {
        (self.scale != 0.0).then_some(self.frame)
    }

    /// Queue an event for the next frame. Its position is on the surface.
    pub fn input(&mut self, event: Input) {
        let event = match event {
            Input::Move(x, y) => Input::Move(x - self.rect.x, y - self.rect.y),
            other => other,
        };
        input::queue(&mut self.inputs, event);
    }

    /// Put the window with its decorations here on the surface. The edges have to be on physical
    /// pixels.
    pub fn arrange(&mut self, frame: LRect, scale: f32) {
        let rect = desk::content(frame, scale);
        let resized = (self.rect.w, self.rect.h, self.scale) != (rect.w, rect.h, scale);
        if resized {
            if self.scale != 0.0 {
                self.quiet.input(); // it was there already
            }
            self.needs_solve = true;
            self.shm.set_window(rect.w as u32, rect.h as u32);
        }
        self.moved |= resized || frame != self.frame;
        (self.frame, self.rect, self.scale) = (frame, rect, scale);
        self.decor.place(frame);
        self.painted.place((rect.x, rect.y), (rect.w, rect.h));
    }

    /// While the user resizes the window, its regions stay on their fallbacks.
    pub fn set_resizing(&mut self, resizing: bool) {
        if resizing {
            self.quiet.begin_gesture();
        } else {
            self.quiet.end_gesture();
        }
    }

    /// The close button was clicked: ask the app, or disconnect it if it has not answered.
    pub fn close_clicked(&mut self, now: Instant) {
        if self.stuck(now) {
            warn!("session {} did not answer a close request; disconnecting", self.session);
            self.link.disconnect();
        } else if self.asked.is_none() || !self.shm.asked_to_close() {
            self.asked = Some(now);
            self.shm.ask_to_close();
        }
    }

    /// Whether the app has left a close request unanswered for too long.
    fn stuck(&self, now: Instant) -> bool {
        self.asked.is_some_and(|at| now.saturating_duration_since(at) >= PATIENCE) && self.shm.asked_to_close()
    }

    /// Keep only what it takes to show the window again at once.
    pub fn minimize(&mut self, ranges: &mut Ranges, worker: &LayoutWorker) {
        self.minimized = true;
        self.covered = false;
        self.painted.clear(ranges);
        self.decor.clear(ranges);
        worker.retire(Retired::Runs(self.text.clone()));
    }

    /// The next frame shows it again, or as soon as there are layouts if they were dropped.
    pub fn restore(&mut self) {
        self.minimized = false;
        self.needs_compose = true;
        if std::mem::take(&mut self.dropped) {
            self.needs_submit = true;
            self.link.resume();
        }
    }

    /// Of a minimized window: drop the layouts too, and have the app wait.
    pub fn drop_layouts(&mut self, worker: &LayoutWorker) {
        self.dropped = true;
        self.link.pause();
        self.decor.set_title(None, |old| worker.retire_layout(old));
        self.shown.clear(|old| worker.retire_layout(old));
        self.cache.clear(|old| worker.retire_layout(old));
    }

    /// What `drop_layouts` would free, in bytes.
    pub fn layout_bytes(&self) -> usize {
        self.cache.bytes()
    }

    /// About what renderd keeps for the window, in bytes: scene, layouts, GPU instances, atlas
    /// pages and shared memory.
    pub fn bytes(&self) -> usize {
        self.inbox.current().map_or(0, |scene| scene.bytes())
            + self.cache.bytes()
            + (self.painted.instances() + self.decor.instances()) * INSTANCE_BYTES as usize
            + self.pages.load(Ordering::Relaxed) * (PAGE_SIZE * PAGE_SIZE) as usize
            + proto::REGION_SIZE
    }

    /// Bring the decorations up to date. True if they have changed: then `uploads` must be
    /// uploaded. `buttons`: minimize and close.
    pub fn decorate(
        &mut self,
        active: bool,
        [minimize, close]: [Button; 2],
        now: Instant,
        ranges: &mut Ranges,
        uploads: &mut Uploads,
        worker: &LayoutWorker,
    ) -> bool {
        if self.updated {
            // only now the glyphs of a new title are uploaded
            self.decor.set_title(self.cache.title(), |old| worker.retire_layout(old));
        }
        let size = (self.frame.w, self.frame.h);
        let look = Look { size, scale: self.scale, active, minimize, close, stuck: self.stuck(now) };
        self.decor.compose(look, ranges, uploads)
    }

    /// Whether the window has another place than in the last frame.
    pub fn take_moved(&mut self) -> bool {
        std::mem::take(&mut self.moved)
    }

    /// To be called in every frame. Everything else only happens in an `update`.
    pub fn begin_frame(&mut self) {
        self.quiet.frame();
        self.updated = false;
    }

    /// Whether there is anything to do. If not, or if it has to wait, the window keeps its last
    /// image, and that is also what its input will be handled against.
    pub fn wants_update(&self) -> bool {
        self.needs_solve
            || self.needs_submit
            || self.needs_compose
            || self.holding
            || !self.inputs.is_empty()
            || self.painted.moving()
            || self.runtime.busy()
            || self.inbox.ready()
    }

    /// Take over the newest retained scene, published by ingest.
    pub fn take_scene(&mut self, now: Instant, stats: &mut Stats) {
        if self.inbox.poll() {
            self.seq = self.inbox.current().map_or(0, |v| v.seq());
            self.last_update = Some(now);
            self.needs_solve = true;
            stats.updates += 1;
            debug!("retained scene published: session {} seq {}", self.session, self.seq);
        }
    }

    /// A result of this window.
    pub fn take_result(&mut self, result: RegionResult, worker: &LayoutWorker, stats: &mut Stats) {
        stats.job(result.latency);
        if self.minimized {
            worker.retire(Retired::Runs(self.text.clone())); // it has shaped some again
        }
        if self.dropped {
            return worker.retire_layout(result.layout);
        }
        self.cache.accept(result.layout, |old| worker.retire_layout(old));
        self.needs_submit = true; // a cleared atlas drops content
        self.needs_compose = true;
    }

    /// Pass on the new glyphs, before drawing content that refers to them. They arrive before
    /// that content does. After the atlas was cleared they have to wait for it, because they
    /// replace glyphs that are still on screen.
    pub fn take_glyphs(&mut self, worker: &LayoutWorker, mut upload: impl FnMut(&Bitmap)) {
        while let Some(next) = self.early.take().or_else(|| self.glyphs.try_recv().ok()) {
            if next.epoch > self.cache.epoch() {
                self.early = Some(next);
                break;
            }
            next.bitmaps.iter().for_each(&mut upload);
            worker.retire(Retired::Glyphs(next));
        }
    }

    /// Take the newest scene, run behaviours, solve the scaffold and post jobs. `solver` is
    /// scratch. Returns about how many nodes this frame has to look at for the window.
    pub fn update(
        &mut self,
        start: Instant,
        budget: Duration,
        solver: &mut Scaffold,
        worker: &LayoutWorker,
        stats: &mut Stats,
    ) -> usize {
        self.updated = true;
        self.take_scene(start, stats);
        let app_scene = self.inbox.current_arc();
        let scene = app_scene.as_ref().map(|s| self.with_instances(s));
        self.run_behaviors(scene.as_deref(), start);
        // behaviours may have added or dropped instances
        let scene = app_scene.as_ref().map(|s| self.with_instances(s));
        self.settled = self.quiet.settled();
        if self.settled && self.holding {
            self.needs_compose = true;
        }
        if let Some(scene) = &scene {
            if self.needs_solve {
                solver.solve(scene, (self.rect.w, self.rect.h), self.scale, &self.runtime.edits);
                self.placed.clear();
                self.placed.extend_from_slice(solver.placed());
                self.cache.update(scene, &self.placed, self.scale, |old| worker.retire_layout(old));
                self.containers.clear();
                self.containers.extend(
                    self.placed
                        .iter()
                        .filter(|p| p.region && scene.node(p.id).is_some_and(|n| n.layout == LAYOUT_PLACED))
                        .map(|p| ContainerBox { node: p.id, w: p.rect.w, h: p.rect.h }),
                );
                self.needs_solve = false;
                self.needs_submit = true;
                self.needs_compose = true;
            }
        }
        self.scene = scene;
        self.post_jobs(budget, worker);
        match &self.scene {
            Some(scene) if self.needs_compose || self.painted.moving() => scene.node_count().max(IDLE_COST),
            _ => IDLE_COST,
        }
    }

    /// Whether `update` was called in this frame.
    pub fn updated(&self) -> bool {
        self.updated
    }

    /// Whether a visible region waits for a job that is under way.
    pub fn pending(&self) -> bool {
        self.scene.is_some() && self.cache.pending(self.settled)
    }

    /// The boxes of the scene, with the best content there is. True if anything was composed:
    /// what `scratch` then has must be uploaded.
    pub fn compose(
        &mut self,
        now: Instant,
        scratch: &mut frame::Scratch,
        ranges: &mut Ranges,
        worker: &LayoutWorker,
        stats: &mut Stats,
    ) -> bool {
        self.painted.set_time(now);
        self.needs_compose |= self.painted.moving();
        let composed = match &self.scene {
            Some(scene) if self.needs_compose => {
                if self.settled {
                    self.cache.release(|old| worker.retire_layout(old));
                }
                let (placed, edits, painted) = (&self.placed[..], &self.runtime.edits, &mut self.painted);
                frame::compose(scene, placed, &mut self.cache, edits, self.scale, self.settled, scratch, ranges, painted);
                self.shown.update(scene, placed, &self.cache, painted, edits, |old| worker.retire_layout(old));
                self.needs_compose = false;
                self.holding = self.cache.holding();
                true
            }
            _ => false,
        };
        for (id, rung) in self.cache.shown() {
            stats.rung(self.session, id, rung);
        }
        composed
    }

    /// Tell the app what has changed for it. `pointer` is where that is on the surface, with the
    /// held buttons, if this window has it. Otherwise it is where it left, without any.
    pub fn publish(&mut self, pointer: Option<((f32, f32), u32)>) {
        self.intents.publish(&self.shm, &self.containers, self.runtime.drag());
        let mouse = match pointer {
            Some(((x, y), buttons)) => (x - self.rect.x, y - self.rect.y, buttons),
            None => (self.mouse.0, self.mouse.1, 0),
        };
        if mouse != self.mouse {
            self.mouse = mouse;
            self.shm.set_mouse(mouse.0, mouse.1, mouse.2);
        }
    }

    /// Cancel the pending jobs, give back GPU memory and have the rest freed elsewhere.
    pub fn close(mut self: Box<Self>, worker: &LayoutWorker, ranges: &mut Ranges) {
        self.painted.clear(ranges);
        self.decor.clear(ranges);
        worker.close(self.session);
        worker.retire(Retired::Window(self));
    }

    /// The app's scene with the pending template instances in it.
    fn with_instances(&mut self, scene: &Arc<SceneVersion>) -> Arc<SceneVersion> {
        let instances = self.runtime.edits.instances();
        if instances.len() == 0 {
            self.view = None;
            return scene.clone();
        }
        let key = (scene.seq(), self.runtime.edits.instance_rev());
        match &self.view {
            Some((seq, rev, view)) if (*seq, *rev) == key => view.clone(),
            _ => {
                let view = Arc::new(scene.with_instances(instances));
                self.view = Some((key.0, key.1, view.clone()));
                view
            }
        }
    }

    /// Handle the input since the last frame, against what that frame showed.
    fn run_behaviors(&mut self, scene: Option<&SceneVersion>, now: Instant) {
        if let Some(scene) = scene {
            let world = input::World { scene, screen: &self.shown, shm: &self.shm, now };
            self.runtime.step(&self.inputs, &world);
            self.newest_drag.set(self.runtime.newest_drag());
            let cache = &self.cache;
            self.runtime.edits.settle(scene, |region| cache.content_rev(region));
        } else {
            self.runtime.idle(&self.inputs);
        }
        self.inputs.clear();
        if self.runtime.dragging() != self.dragging {
            self.dragging = !self.dragging;
            if self.dragging {
                self.quiet.begin_gesture();
            } else {
                self.quiet.end_gesture();
            }
        }
        let (boxes, any) = self.runtime.edits.changes();
        self.needs_solve |= boxes;
        self.needs_compose |= any;
    }

    /// Post what the last results or changes ask for. A busy mailbox is retried next time.
    pub fn post_jobs(&mut self, budget: Duration, worker: &LayoutWorker) {
        let Some(scene) = self.scene.as_ref().filter(|_| self.needs_submit && !self.minimized) else { return };
        if let Some(mut post) = worker.post() {
            let (session, text, covered) = (self.session, &self.text, self.covered);
            let reorders = self.runtime.edits.reorders();
            self.cache.requests(scene, &self.placed, |region, inputs, visible| {
                let posted = Instant::now();
                let visible = visible && !covered;
                let scene = scene.clone();
                let reorders = reorders.clone();
                let text = text.clone();
                post.add(Job { session, text, region, inputs, visible, budget, scene, reorders, posted });
            });
            self.needs_submit = false;
        }
    }
}
