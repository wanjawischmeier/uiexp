use crate::{frame, gfx, input, ipc, layout::Scaffold, scene::SceneVersion, text::AtlasImage, worker};
use gfx::{Gfx, Rect};
use ipc::IpcEvent;
use log::{debug, info, warn};
use proto::{program::NodeId, Shm};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::Receiver,
        Arc,
    },
    time::{Duration, Instant},
};
use winit::{
    application::ApplicationHandler,
    dpi::LogicalSize,
    event::{ElementState, MouseButton, WindowEvent},
    event_loop::ActiveEventLoop,
    keyboard::{Key, NamedKey},
    raw_window_handle::{HasWindowHandle, RawWindowHandle},
    window::{Window, WindowId},
};

static SHUTDOWN: AtomicBool = AtomicBool::new(false);

pub(crate) extern "C" fn on_signal(_sig: libc::c_int) {
    // First signal: ask the render loop to exit. Second signal: die immediately.
    if SHUTDOWN.swap(true, Ordering::SeqCst) {
        unsafe { libc::_exit(130) };
    }
}

const GREEN: [f32; 4] = [0.2, 0.9, 0.3, 1.0];
const YELLOW: [f32; 4] = [0.95, 0.8, 0.1, 1.0];
const RED: [f32; 4] = [0.95, 0.2, 0.2, 1.0];

const RUNGS: [&str; 5] = ["final", "previous", "skeleton", "clip_old", "blank"]; // as `frame::Rung`

/// Per-second statistics, reset after each report.
#[derive(Default)]
struct Stats {
    frames: u32,
    slow_frames: u32,
    interval_sum_us: u64,
    interval_max_us: u64,
    work_sum_us: u64,
    work_max_us: u64,
    acquire_max_us: u64,
    present_max_us: u64,
    updates: u32,
    missed_deadlines: u32,
    jobs: u32,
    latency_sum_us: u64,
    latency_max_us: u64,
    rungs: Vec<(NodeId, [u32; RUNGS.len()])>, // frames shown on each rung, per region
}

struct Session {
    id: u64,
    pid: i32,
    shm: Arc<Shm>,
    seq: u64, // newest scene seen by the render thread
    last_update: Option<Instant>,
    _ingest: crate::scene::Ingest,
    inbox: crate::scene::SceneInbox,
}

pub(crate) struct App {
    gfx: Option<Gfx>,
    rx: Receiver<IpcEvent>,
    session: Option<Session>,
    layout_worker: worker::LayoutWorker,
    generation: u64,           // bumped when the client's content is dropped
    scaffold: Scaffold,        // boxes of the current scene version
    cache: frame::RegionCache, // newest region contents
    draw: frame::DrawList,
    deadline: frame::Deadline,
    quiet: frame::Quiet,
    needs_solve: bool,  // the scene or the window changed
    needs_submit: bool, // regions need a job
    needs_compose: bool,
    view: Option<(u64, u64, Arc<SceneVersion>)>, // with instances: of this scene seq and instance revision
    atlas_rev: u64, // of the uploaded atlas
    client_rects: u32,
    stats: Stats,
    pub(crate) total_frames: u64,
    dropped_frames: u64,
    start: Instant,
    last_frame: Instant,
    last_report: Instant,
    fast_frames: u32,
    mouse: (f32, f32),
    buttons: u32,
    inputs: Vec<input::Input>, // since the last frame
    runtime: input::Runtime,
    dragging: bool,
}

impl App {
    pub(crate) fn new(rx: Receiver<IpcEvent>) -> App {
        let now = Instant::now();
        App {
            gfx: None,
            rx,
            session: None,
            layout_worker: worker::LayoutWorker::new(),
            generation: 0,
            scaffold: Scaffold::new(),
            cache: frame::RegionCache::new(),
            draw: frame::DrawList::new(),
            deadline: frame::Deadline::new(),
            quiet: frame::Quiet::new(),
            needs_solve: false,
            needs_submit: false,
            needs_compose: false,
            view: None,
            atlas_rev: 0,
            client_rects: 0,
            stats: Stats::default(),
            total_frames: 0,
            dropped_frames: 0,
            start: now,
            last_frame: now,
            last_report: now,
            fast_frames: 0,
            mouse: (0.0, 0.0),
            buttons: 0,
            inputs: Vec::new(),
            runtime: input::Runtime::default(),
            dragging: false,
        }
    }

    /// Take the client's content off screen and reject jobs that are still in flight.
    fn clear_client(&mut self) {
        self.client_rects = 0;
        self.needs_solve = false;
        self.needs_submit = false;
        self.needs_compose = false;
        self.generation += 1;
        self.runtime.reset();
        if self.dragging {
            self.quiet.end_gesture();
            self.dragging = false;
        }
        self.scaffold.clear();
        self.draw.clear();
        self.draw.forget();
        self.view = None;
        // if the mailbox is busy, the jobs run and their results are dropped
        if let Some(mut post) = self.layout_worker.post() {
            post.clear();
        }
        self.cache.clear(|old| self.layout_worker.retire(worker::Retired::Layout(old)));
        if let Some(g) = self.gfx.as_mut() {
            g.upload_client(&self.draw.rects, &self.draw.glyphs);
        }
    }

    fn poll_ipc(&mut self) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                IpcEvent::Attached { session, shm, pid, ingest, inbox } => {
                    if let Some(old) = &self.session {
                        warn!("session {} replaced by session {}", old.id, session);
                    }
                    info!("client attached: session {session}, pid {pid}");
                    self.session = Some(Session {
                        id: session, pid, shm, seq: 0, last_update: None,
                        _ingest: ingest, inbox,
                    });
                    self.clear_client();
                }
                IpcEvent::Detached { session } => {
                    if self.session.as_ref().map(|s| s.id) == Some(session) {
                        info!("client detached: session {session}; clearing its scene");
                        self.session = None;
                        self.clear_client();
                    } else {
                        debug!("ignoring detach of stale session {session}");
                    }
                }
            }
        }
    }

    fn redraw(&mut self, el: &ActiveEventLoop) {
        if SHUTDOWN.load(Ordering::Relaxed) {
            info!("shutdown signal received, exiting");
            el.exit();
            return;
        }

        let now = Instant::now();
        let interval = now.duration_since(self.last_frame);
        self.last_frame = now;

        // Spin guard: under SCHED_FIFO a loop that is not vsync-paced would starve the machine.
        if interval < Duration::from_millis(1) {
            self.fast_frames += 1;
            if self.fast_frames == 60 {
                warn!("frames are arriving <1 ms apart (not vsync-paced, window hidden?); throttling to protect the system");
            }
            if self.fast_frames >= 60 {
                std::thread::sleep(Duration::from_millis(4));
            }
        } else {
            self.fast_frames = 0;
        }
        let interval_us = interval.as_micros() as u64;
        self.stats.interval_sum_us += interval_us;
        self.stats.interval_max_us = self.stats.interval_max_us.max(interval_us);
        let missed = self.deadline.missed(interval);
        self.stats.slow_frames += u32::from(missed > 0);
        self.dropped_frames += missed;

        // attach/detach events
        self.poll_ipc();

        let Some(mut gfx) = self.gfx.take() else { return };
        self.frame(&mut gfx);
        gfx.window.request_redraw(); // client commits are not the render clock
        self.gfx = Some(gfx);
        self.maybe_report();
    }

    /// Acquire, bring the scene up to date, wait for layout until the deadline, draw.
    fn frame(&mut self, gfx: &mut Gfx) {
        // Acquiring first: if it blocks, everything below still sees the newest state.
        let Some(surface) = gfx.acquire() else { return };
        let start = Instant::now();
        self.quiet.frame();

        // 1. newest retained scene, published by ingest
        if let Some(s) = self.session.as_mut() {
            if s.inbox.poll() {
                s.seq = s.inbox.current().map_or(0, |v| v.seq());
                s.last_update = Some(start);
                self.needs_solve = true;
                self.stats.updates += 1;
                debug!("retained scene published: session {} seq {}", s.id, s.seq);
            }
        }

        // 2. layout results that are already there
        let mut atlas = None;
        while let Some(result) = self.layout_worker.try_result() {
            self.take_result(result, &mut atlas);
        }

        let app_scene = self.session.as_ref().and_then(|s| s.inbox.current_arc());
        let scene = app_scene.as_ref().map(|s| self.with_instances(s));
        self.run_behaviors(scene.as_deref(), start);
        // behaviours may have added or dropped instances
        let scene = app_scene.as_ref().map(|s| self.with_instances(s));
        let settled = self.quiet.settled();
        if settled && self.cache.holding() {
            self.needs_compose = true;
        }
        if let Some(scene) = &scene {
            // 3. scaffold
            if self.needs_solve {
                self.scaffold.solve(scene, gfx.logical_size(), gfx.scale(), &self.runtime.edits);
                self.cache.update(scene, self.scaffold.placed(), gfx.scale(), |old| {
                    self.layout_worker.retire(worker::Retired::Layout(old))
                });
                self.needs_solve = false;
                self.needs_submit = true;
                self.needs_compose = true;
            }
            // 4. jobs, then 5. wait for them
            self.post_jobs(scene);
            self.wait_for_layout(scene, settled, start + self.deadline.budget(), &mut atlas);
        }

        // 6. compose: the boxes of this scene version, with the best content there is
        let drawing = Instant::now();
        if let Some(atlas) = atlas {
            if atlas.rev > self.atlas_rev && !atlas.pixels.is_empty() {
                gfx.upload_atlas(&atlas.pixels);
                self.atlas_rev = atlas.rev;
            }
            self.layout_worker.retire(worker::Retired::Atlas(atlas));
        }
        self.draw.set_time(start);
        self.needs_compose |= self.draw.moving();
        if let Some(scene) = &scene {
            if self.needs_compose {
                if settled {
                    self.cache.release(|old| self.layout_worker.retire(worker::Retired::Layout(old)));
                }
                let placed = self.scaffold.placed();
                let (edits, scale) = (&self.runtime.edits, gfx.scale());
                frame::compose(scene, placed, &mut self.cache, edits, scale, settled, &mut self.draw);
                let (rects, glyphs) = self.draw.output();
                gfx.upload_client(rects, glyphs);
                self.client_rects = rects.len() as u32;
                self.needs_compose = false;
            }
        }
        for (id, rung) in self.cache.shown() {
            let rungs = &mut self.stats.rungs;
            let i = rungs.iter().position(|r| r.0 == id).unwrap_or_else(|| {
                rungs.push((id, [0; RUNGS.len()]));
                rungs.len() - 1
            });
            rungs[i].1[rung as usize] += 1;
        }

        // 7. renderd -> client state
        let (lw, lh) = gfx.logical_size();
        if let Some(s) = &self.session {
            s.shm.set_window(lw as u32, lh as u32);
            s.shm.set_mouse(self.mouse.0, self.mouse.1, self.buttons);
            s.shm.header().frames_presented.store(self.total_frames, Ordering::Relaxed);
            s.shm.header().dropped_frames.store(self.dropped_frames.min(u32::MAX as u64) as u32, Ordering::Relaxed);
        }

        // 8. renderd-local overlay: proves the daemon keeps animating independent of the app
        let link_color = match &self.session {
            None => RED,
            Some(s) => match s.last_update {
                Some(t) if t.elapsed() < Duration::from_secs(3) => GREEN,
                _ => YELLOW,
            },
        };
        let t = self.start.elapsed().as_secs_f32();
        let bar_w = 80.0f32;
        let travel = (lw - bar_w).max(1.0);
        let phase = (t * 240.0) % (2.0 * travel);
        let bx = if phase < travel { phase } else { 2.0 * travel - phase };
        let overlay = [
            Rect { x: 0.0, y: lh - 10.0, w: lw, h: 10.0, color: [0.0, 0.0, 0.0, 0.6], ..Rect::default() },
            Rect { x: bx, y: lh - 10.0, w: bar_w, h: 10.0, color: [1.0, 1.0, 1.0, 0.9], ..Rect::default() },
            Rect { x: lw - 24.0, y: 8.0, w: 16.0, h: 16.0, color: link_color, ..Rect::default() },
        ];

        // 9. draw
        let timing = gfx.draw(surface, self.client_rects, &overlay, (lw, lh));
        self.deadline.observe_draw(drawing.elapsed());
        self.total_frames += 1;
        self.stats.frames += 1;
        self.stats.work_sum_us += timing.work_us;
        self.stats.work_max_us = self.stats.work_max_us.max(timing.work_us);
        self.stats.acquire_max_us = self.stats.acquire_max_us.max(timing.acquire_us);
        self.stats.present_max_us = self.stats.present_max_us.max(timing.present_us);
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
        if let (Some(scene), Some(s)) = (scene, &self.session) {
            let world = input::World { scene, screen: &self.draw, shm: &s.shm, now };
            self.runtime.step(&self.inputs, &world);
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

    fn take_result(&mut self, result: worker::RegionResult, atlas: &mut Option<Arc<AtlasImage>>) {
        let worker::RegionResult { generation, layout, atlas: used, latency } = result;
        if generation != self.generation {
            self.layout_worker.retire(worker::Retired::Layout(layout));
            self.layout_worker.retire(worker::Retired::Atlas(used));
            return;
        }
        let latency_us = latency.as_micros() as u64;
        self.stats.jobs += 1;
        self.stats.latency_sum_us += latency_us;
        self.stats.latency_max_us = self.stats.latency_max_us.max(latency_us);
        self.cache.accept(layout, |old| self.layout_worker.retire(worker::Retired::Layout(old)));
        // results arrive in any order; a higher revision holds all that a lower one does
        let outdated = atlas.as_ref().is_some_and(|kept| kept.rev >= used.rev);
        let unused = if outdated { Some(used) } else { atlas.replace(used) };
        if let Some(unused) = unused {
            self.layout_worker.retire(worker::Retired::Atlas(unused));
        }
        self.needs_submit = true; // a cleared atlas drops content
        self.needs_compose = true;
    }

    /// A busy mailbox is retried next time.
    fn post_jobs(&mut self, scene: &Arc<SceneVersion>) {
        if !self.needs_submit {
            return;
        }
        if let Some(mut post) = self.layout_worker.post() {
            let (generation, budget) = (self.generation, self.deadline.budget());
            let reorders = self.runtime.edits.reorders();
            self.cache.requests(scene, self.scaffold.placed(), |region, inputs, visible| {
                let posted = Instant::now();
                let scene = scene.clone();
                let reorders = reorders.clone();
                post.add(worker::Job { generation, region, inputs, visible, budget, scene, reorders, posted });
            });
            self.needs_submit = false;
        }
    }

    /// Block while visible regions have jobs under way, but never past `until`.
    fn wait_for_layout(
        &mut self,
        scene: &Arc<SceneVersion>,
        settled: bool,
        until: Instant,
        atlas: &mut Option<Arc<AtlasImage>>,
    ) {
        while self.cache.pending(settled) {
            let left = until.saturating_duration_since(Instant::now());
            let result = if left.is_zero() { None } else { self.layout_worker.result_within(left) };
            let Some(result) = result else {
                self.stats.missed_deadlines += 1;
                return;
            };
            self.take_result(result, atlas);
            self.post_jobs(scene);
        }
    }

    fn update_refresh_rate(&mut self) {
        if let Some(gfx) = &self.gfx {
            let monitor = gfx.window.current_monitor();
            self.deadline.set_refresh(monitor.and_then(|m| m.refresh_rate_millihertz()));
        }
    }

    fn maybe_report(&mut self) {
        let elapsed = self.last_report.elapsed();
        if elapsed < Duration::from_secs(1) {
            return;
        }
        let st = &self.stats;
        let n = st.frames.max(1) as u64;
        let fps = st.frames as f64 / elapsed.as_secs_f64();
        if let Some(s) = &self.session {
            s.shm.header().fps_milli.store((fps * 1000.0).round() as u32, Ordering::Relaxed);
        }
        let (sid, seq, pid) = match &self.session {
            Some(s) => (s.id as i64, s.seq, s.pid),
            None => (-1, 0, 0),
        };
        info!(
            "stats: fps={:.1} frame_ms avg={:.2} max={:.2} slow={} | cpu_us work avg={} max={} | acquire_max={}us present_max={}us | client session={} pid={} seq={} rects={} updates={}",
            fps,
            st.interval_sum_us as f64 / n as f64 / 1000.0,
            st.interval_max_us as f64 / 1000.0,
            st.slow_frames,
            st.work_sum_us / n,
            st.work_max_us,
            st.acquire_max_us,
            st.present_max_us,
            sid,
            pid,
            seq,
            self.client_rects,
            st.updates,
        );
        // regions that were not on their final layout in some frames
        let degraded: Vec<String> = st
            .rungs
            .iter()
            .filter_map(|(id, frames)| {
                let parts: Vec<String> = (1..RUNGS.len())
                    .filter(|&i| frames[i] > 0)
                    .map(|i| format!("{}={}", RUNGS[i], frames[i]))
                    .collect();
                (!parts.is_empty()).then(|| format!("{id}:{}", parts.join(",")))
            })
            .collect();
        info!(
            "layout: refresh_ms={:.2} budget_ms={:.2} missed_deadlines={} jobs={} latency_us avg={} max={} degraded=[{}]",
            self.deadline.period().as_secs_f64() * 1e3,
            self.deadline.budget().as_secs_f64() * 1e3,
            st.missed_deadlines,
            st.jobs,
            st.latency_sum_us / st.jobs.max(1) as u64,
            st.latency_max_us,
            degraded.join(" "),
        );
        self.update_refresh_rate();
        self.stats = Stats::default();
        self.last_report = Instant::now();
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.gfx.is_some() {
            debug!("resumed called again, ignoring");
            return;
        }
        let window = el
            .create_window(
                Window::default_attributes()
                    .with_title("renderd")
                    .with_inner_size(LogicalSize::new(800.0, 600.0)),
            )
            .expect("create_window failed");

        let kind = match window.window_handle().map(|h| h.as_raw()) {
            Ok(RawWindowHandle::Wayland(_)) => "wayland",
            Ok(RawWindowHandle::Xlib(_)) | Ok(RawWindowHandle::Xcb(_)) => "x11 (XWayland?)",
            Ok(_) => "other",
            Err(_) => "unknown",
        };
        info!(
            "window created: windowing system={kind} inner={:?} scale_factor={}",
            window.inner_size(),
            window.scale_factor()
        );
        if kind != "wayland" {
            warn!("not a native Wayland window; check $XDG_SESSION_TYPE / $WAYLAND_DISPLAY");
        }

        let window = Arc::new(window);
        self.gfx = Some(Gfx::new(window.clone()));
        self.update_refresh_rate();
        window.request_redraw();
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => {
                info!("window close requested");
                el.exit();
            }
            WindowEvent::Resized(s) => {
                info!("window resized to {}x{} physical px", s.width, s.height);
                if let Some(g) = self.gfx.as_mut() {
                    g.resize(s.width, s.height);
                }
                self.needs_solve = true;
                self.quiet.input();
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                info!("scale factor changed to {scale_factor}");
                self.needs_solve = true; // reshape at the new physical size
                self.quiet.input();
            }
            WindowEvent::Occluded(o) => info!("occluded: {o}"),
            WindowEvent::Focused(f) => {
                debug!("focused: {f}");
                if !f {
                    input::queue(&mut self.inputs, input::Input::FocusLost);
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                if let Some(g) = &self.gfx {
                    let sf = g.window.scale_factor();
                    self.mouse = ((position.x / sf) as f32, (position.y / sf) as f32);
                    input::queue(&mut self.inputs, input::Input::Move(self.mouse.0, self.mouse.1));
                }
            }
            WindowEvent::CursorLeft { .. } => input::queue(&mut self.inputs, input::Input::Leave),
            WindowEvent::MouseInput { state, button, .. } => {
                let bit = match button {
                    MouseButton::Left => 1,
                    MouseButton::Right => 2,
                    MouseButton::Middle => 4,
                    _ => 0,
                };
                let down = state == ElementState::Pressed;
                if down {
                    self.buttons |= bit;
                } else {
                    self.buttons &= !bit;
                }
                let index = match button {
                    MouseButton::Left => Some(0),
                    MouseButton::Right => Some(1),
                    MouseButton::Middle => Some(2),
                    _ => None,
                };
                if let Some(button) = index {
                    input::queue(&mut self.inputs, input::Input::Button { button, down });
                }
                debug!("mouse {button:?} {state:?} -> buttons={:#05b}", self.buttons);
            }
            WindowEvent::KeyboardInput { event, .. } => {
                let key = match &event.logical_key {
                    Key::Named(NamedKey::Escape) => Some('\u{1b}'),
                    Key::Named(NamedKey::Enter) => Some('\r'),
                    Key::Named(NamedKey::Space) => Some(' '),
                    Key::Character(text) => text.chars().next(),
                    _ => None,
                };
                if let Some(key) = key.filter(|_| event.state == ElementState::Pressed && !event.repeat) {
                    input::queue(&mut self.inputs, input::Input::Key(key));
                }
            }
            WindowEvent::RedrawRequested => self.redraw(el),
            _ => {}
        }
    }
}
