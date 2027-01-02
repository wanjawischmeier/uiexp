//! Everything renderd keeps for one client. All coordinates in here are logical px relative
//! to the window's top-left corner: input, behaviours, the scaffold solve and what is shown.
//! The IPC thread builds a window, so that attaching allocates nothing on the render
//! thread, which owns it from then on.

use crate::frame::{self, Stats};
use crate::input::{self, Input};
use crate::gfx::Ranges;
use crate::layout::{LRect, Placed, Scaffold};
use crate::scene::{NewestDrag, SceneInbox, SceneVersion};
use crate::text::{Bitmap, PagePool, Upload, WindowText};
use crate::worker::{Job, LayoutWorker, RegionResult, Retired};
use log::debug;
use proto::{caps::MAX_PLACED, scene::LAYOUT_PLACED, ContainerBox, IntentWriter, Shm};
use std::{
    sync::{mpsc::Receiver, Arc, Mutex},
    time::{Duration, Instant},
};

pub struct Window {
    pub session: u64, // unique, so it also tells layout results of older clients apart
    pub pid: i32,
    pub shm: Arc<Shm>,
    pub seq: u64, // newest scene seen by the render thread
    pub last_update: Option<Instant>,
    rect: LRect, // on the surface
    scale: f32,  // 0 until the window has a place
    moved: bool, // the surface does not show the new place yet
    newest_drag: NewestDrag,
    inbox: SceneInbox,
    placed: Vec<Placed>,       // boxes of the current scene version
    cache: frame::RegionCache, // newest region contents
    text: Arc<Mutex<WindowText>>, // only workers lock it
    glyphs: Receiver<Upload>,     // what they added to the atlas
    early: Option<Upload>,        // taken from `glyphs`, but for content that is not there yet
    pub painted: frame::Painted,
    shown: frame::View, // as of the last compose, for input
    quiet: frame::Quiet,
    needs_solve: bool,  // the scene or the window changed
    needs_submit: bool, // regions need a job
    needs_compose: bool,
    scene: Option<Arc<SceneVersion>>, // what this frame shows
    settled: bool,                    // whether input has, as of this frame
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
        newest_drag: NewestDrag,
        inbox: SceneInbox,
        pages: &Arc<PagePool>,
    ) -> Window {
        let (text, glyphs) = WindowText::new(pages);
        Window {
            session,
            pid,
            shm,
            seq: 0,
            last_update: None,
            rect: LRect::default(),
            scale: 0.0,
            moved: false,
            newest_drag,
            inbox,
            placed: Vec::new(),
            cache: frame::RegionCache::new(),
            text: Arc::new(Mutex::new(text)),
            glyphs,
            early: None,
            painted: frame::Painted::default(),
            shown: frame::View::new(),
            quiet: frame::Quiet::new(),
            needs_solve: false,
            needs_submit: false,
            needs_compose: false,
            scene: None,
            settled: true,
            view: None,
            inputs: Vec::new(),
            runtime: input::Runtime::default(),
            dragging: false,
            containers: Vec::with_capacity(MAX_PLACED),
            intents: IntentWriter::default(),
            mouse: (0.0, 0.0, 0),
        }
    }

    /// Whether this point of the surface is in the window.
    pub fn contains(&self, x: f32, y: f32) -> bool {
        let r = self.rect;
        x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h
    }

    /// Queue an event for the next frame. Its position is on the surface.
    pub fn input(&mut self, event: Input) {
        let event = match event {
            Input::Move(x, y) => Input::Move(x - self.rect.x, y - self.rect.y),
            other => other,
        };
        input::queue(&mut self.inputs, event);
    }

    /// Put the window here on the surface. The edges have to be on physical pixels.
    pub fn arrange(&mut self, rect: LRect, scale: f32) {
        let resized = (self.rect.w, self.rect.h, self.scale) != (rect.w, rect.h, scale);
        if resized {
            if self.scale != 0.0 {
                self.quiet.input(); // it was there already
            }
            self.needs_solve = true;
            self.shm.set_window(rect.w as u32, rect.h as u32);
        }
        self.moved |= resized || rect != self.rect;
        (self.rect, self.scale) = (rect, scale);
        self.painted.place((rect.x, rect.y), (rect.w, rect.h));
    }

    /// Whether the window has another place than in the last frame.
    pub fn take_moved(&mut self) -> bool {
        std::mem::take(&mut self.moved)
    }

    /// Take over the newest retained scene, published by ingest.
    pub fn begin_frame(&mut self, now: Instant, stats: &mut Stats) {
        self.quiet.frame();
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

    /// Run behaviours, solve the scaffold and post jobs. `solver` is scratch.
    pub fn update(&mut self, start: Instant, budget: Duration, solver: &mut Scaffold, worker: &LayoutWorker) {
        let app_scene = self.inbox.current_arc();
        let scene = app_scene.as_ref().map(|s| self.with_instances(s));
        self.run_behaviors(scene.as_deref(), start);
        // behaviours may have added or dropped instances
        let scene = app_scene.as_ref().map(|s| self.with_instances(s));
        self.settled = self.quiet.settled();
        if self.settled && self.cache.holding() {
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

    /// Cancel the pending jobs, give back GPU memory and free the region contents on a worker.
    pub fn close(mut self, worker: &LayoutWorker, ranges: &mut Ranges) {
        self.painted.clear(ranges);
        worker.close(self.session);
        self.cache.clear(|old| worker.retire_layout(old));
        self.shown.clear(|old| worker.retire_layout(old));
        // after the jobs, so that the last reference is not dropped here
        worker.retire(Retired::Text(self.text, self.glyphs, self.early));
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
        let Some(scene) = self.scene.as_ref().filter(|_| self.needs_submit) else { return };
        if let Some(mut post) = worker.post() {
            let (session, text) = (self.session, &self.text);
            let reorders = self.runtime.edits.reorders();
            self.cache.requests(scene, &self.placed, |region, inputs, visible| {
                let posted = Instant::now();
                let scene = scene.clone();
                let reorders = reorders.clone();
                let text = text.clone();
                post.add(Job { session, text, region, inputs, visible, budget, scene, reorders, posted });
            });
            self.needs_submit = false;
        }
    }
}
