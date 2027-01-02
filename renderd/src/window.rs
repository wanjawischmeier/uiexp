//! Everything renderd keeps for one client. All coordinates in here are logical px relative
//! to the window's top-left corner: input, behaviours, the scaffold solve and what is shown.
//! The accept thread builds a window, so that attaching allocates nothing on the render
//! thread, which owns it from then on.

use crate::frame::{self, Stats};
use crate::input::{self, Input};
use crate::gfx::Ranges;
use crate::layout::{Placed, Scaffold};
use crate::scene::{Ingest, SceneInbox, SceneVersion};
use crate::text::{Bitmap, PagePool, Upload, WindowText};
use crate::worker::{Job, LayoutWorker, RegionResult, Retired};
use log::debug;
use proto::{caps::MAX_PLACED, scene::LAYOUT_PLACED, ContainerBox, IntentWriter, Shm};
use std::{
    sync::{atomic::Ordering, mpsc::Receiver, Arc, Mutex},
    time::{Duration, Instant},
};

pub struct Window {
    pub session: u64, // unique, so it also tells layout results of older clients apart
    pub pid: i32,
    pub shm: Arc<Shm>,
    pub seq: u64, // newest scene seen by the render thread
    pub last_update: Option<Instant>,
    ingest: Ingest,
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
    view: Option<(u64, u64, Arc<SceneVersion>)>, // with instances: of this scene seq and instance revision
    inputs: Vec<Input>, // since the last frame
    runtime: input::Runtime,
    dragging: bool,
    containers: Vec<ContainerBox>, // app-placed ones, of the last scaffold solve
    intents: IntentWriter,
}

impl Window {
    pub fn new(
        session: u64,
        pid: i32,
        shm: Arc<Shm>,
        ingest: Ingest,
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
            ingest,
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
            view: None,
            inputs: Vec::new(),
            runtime: input::Runtime::default(),
            dragging: false,
            containers: Vec::with_capacity(MAX_PLACED),
            intents: IntentWriter::default(),
        }
    }

    /// Where the pointer is when the window appears.
    pub fn place_pointer(&mut self, pointer: (f32, f32), inside: bool) {
        self.runtime.place(pointer, inside);
    }

    /// Queue an event for the next frame.
    pub fn input(&mut self, event: Input) {
        input::queue(&mut self.inputs, event);
    }

    /// The size or the scale of the window changed.
    pub fn resized(&mut self) {
        self.needs_solve = true;
        self.quiet.input();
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

    pub fn take_result(
        &mut self,
        result: RegionResult,
        worker: &LayoutWorker,
        stats: &mut Stats,
    ) {
        let RegionResult { session, layout, latency } = result;
        if session != self.session {
            return worker.retire_layout(layout);
        }
        stats.job(latency);
        self.cache.accept(layout, |old| worker.retire_layout(old));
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

    /// Run behaviours, solve the scaffold, post jobs and wait for them until `start + budget`.
    /// Returns the scene to compose, with whether input has settled. `solver` is scratch.
    #[allow(clippy::too_many_arguments)]
    pub fn layout(
        &mut self,
        size: (f32, f32),
        scale: f32,
        start: Instant,
        budget: Duration,
        solver: &mut Scaffold,
        worker: &LayoutWorker,
        stats: &mut Stats,
    ) -> (Option<Arc<SceneVersion>>, bool) {
        let app_scene = self.inbox.current_arc();
        let scene = app_scene.as_ref().map(|s| self.with_instances(s));
        self.run_behaviors(scene.as_deref(), start);
        // behaviours may have added or dropped instances
        let scene = app_scene.as_ref().map(|s| self.with_instances(s));
        let settled = self.quiet.settled();
        if settled && self.cache.holding() {
            self.needs_compose = true;
        }
        if let Some(scene) = &scene {
            if self.needs_solve {
                solver.solve(scene, size, scale, &self.runtime.edits);
                self.placed.clear();
                self.placed.extend_from_slice(solver.placed());
                self.cache.update(scene, &self.placed, scale, |old| worker.retire_layout(old));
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
            self.post_jobs(scene, budget, worker);
            // block while visible regions have jobs under way, but never past the deadline
            let until = start + budget;
            while self.cache.pending(settled) {
                let left = until.saturating_duration_since(Instant::now());
                let result = if left.is_zero() { None } else { worker.result_within(left) };
                let Some(result) = result else {
                    stats.missed_deadlines += 1;
                    break;
                };
                self.take_result(result, worker, stats);
                self.post_jobs(scene, budget, worker);
            }
        }
        (scene, settled)
    }

    /// The boxes of this scene version, with the best content there is. True if anything was
    /// composed: what `scratch` then has must be uploaded.
    #[allow(clippy::too_many_arguments)]
    pub fn compose(
        &mut self,
        scene: Option<&SceneVersion>,
        settled: bool,
        scale: f32,
        now: Instant,
        scratch: &mut frame::Scratch,
        ranges: &mut Ranges,
        worker: &LayoutWorker,
        stats: &mut Stats,
    ) -> bool {
        self.painted.set_time(now);
        self.needs_compose |= self.painted.moving();
        let composed = match scene {
            Some(scene) if self.needs_compose => {
                if settled {
                    self.cache.release(|old| worker.retire_layout(old));
                }
                let (placed, edits, painted) = (&self.placed[..], &self.runtime.edits, &mut self.painted);
                frame::compose(scene, placed, &mut self.cache, edits, scale, settled, scratch, ranges, painted);
                self.shown.update(scene, placed, &self.cache, painted, edits, |old| worker.retire_layout(old));
                self.needs_compose = false;
                true
            }
            _ => false,
        };
        for (id, rung) in self.cache.shown() {
            stats.rung(id, rung);
        }
        composed
    }

    /// renderd -> client state. `pointer` is relative to the window.
    pub fn publish(&mut self, size: (f32, f32), pointer: (f32, f32), buttons: u32, frames: u64, dropped: u64) {
        self.intents.publish(&self.shm, &self.containers, self.runtime.drag());
        self.shm.set_window(size.0 as u32, size.1 as u32);
        self.shm.set_mouse(pointer.0, pointer.1, buttons);
        self.shm.header().frames_presented.store(frames, Ordering::Relaxed);
        self.shm.header().dropped_frames.store(dropped.min(u32::MAX as u64) as u32, Ordering::Relaxed);
    }

    /// Cancel the pending jobs, give back GPU memory and free the region contents on a worker.
    pub fn close(mut self, worker: &LayoutWorker, ranges: &mut Ranges) {
        self.painted.clear(ranges);
        // if the mailbox is busy, the jobs run and their results are dropped
        if let Some(mut post) = worker.post() {
            post.clear();
        }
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
            self.ingest.set_newest_drag(self.runtime.newest_drag());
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

    /// A busy mailbox is retried next time.
    fn post_jobs(&mut self, scene: &Arc<SceneVersion>, budget: Duration, worker: &LayoutWorker) {
        if !self.needs_submit {
            return;
        }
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
