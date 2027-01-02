use crate::{desk, frame, gfx, input::Input, ipc, layout::LRect, memory::Budget, window::Window, worker};
use gfx::{Gfx, Rect};
use ipc::IpcEvent;
use log::{debug, info, warn};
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
    keyboard::{Key, KeyCode, NamedKey, PhysicalKey},
    raw_window_handle::{HasWindowHandle, RawWindowHandle},
    window::{CursorIcon, Window as Surface, WindowId},
};

static SHUTDOWN: AtomicBool = AtomicBool::new(false);

pub(crate) extern "C" fn on_signal(_sig: libc::c_int) {
    // First signal: ask the render loop to exit. Second signal: die immediately.
    if SHUTDOWN.swap(true, Ordering::SeqCst) {
        unsafe { libc::_exit(130) };
    }
}

/// Nodes of windows that are updated in a frame, besides the window in use. The last one may
/// exceed it. A guess.
const UPDATE_NODES: usize = 4096;

const LISTED: usize = 8; // clients in the log

const COUNT_MEMORY: Duration = Duration::from_millis(250); // between two times

/// With Alt, these bring minimized windows back. For as long as there is no bar for them.
const DIGITS: [KeyCode; 9] = [
    KeyCode::Digit1,
    KeyCode::Digit2,
    KeyCode::Digit3,
    KeyCode::Digit4,
    KeyCode::Digit5,
    KeyCode::Digit6,
    KeyCode::Digit7,
    KeyCode::Digit8,
    KeyCode::Digit9,
];

const GREEN: [f32; 4] = [0.2, 0.9, 0.3, 1.0];
const YELLOW: [f32; 4] = [0.95, 0.8, 0.1, 1.0];
const RED: [f32; 4] = [0.95, 0.2, 0.2, 1.0];

/// Sessions only grow, so the windows are sorted by them.
fn index_of(windows: &[Box<Window>], session: u64) -> Option<usize> {
    windows.binary_search_by_key(&session, |w| w.session).ok()
}

fn rect_of(windows: &[Box<Window>], session: u64) -> Option<LRect> {
    windows[index_of(windows, session)?].frame()
}

fn cursor_for(edges: Option<desk::Edges>) -> CursorIcon {
    let Some(e) = edges else { return CursorIcon::Default };
    match (e.left || e.right, e.top || e.bottom) {
        (true, false) => CursorIcon::EwResize,
        (false, _) => CursorIcon::NsResize,
        (true, true) if e.left == e.top => CursorIcon::NwseResize,
        (true, true) => CursorIcon::NeswResize,
    }
}

/// Owns the surface and everything that is not per client.
pub(crate) struct App {
    gfx: Option<Gfx>,
    rx: Receiver<IpcEvent>,
    windows: Vec<Box<Window>>, // one per client, oldest first; the router has the stacking order
    desktop: ((f32, f32), f32), // the surface's size and scale the windows are arranged for
    arranged: bool, // no window has come or gone since
    cascade: usize, // windows placed since there was none
    router: desk::Router,
    turns: [u64; 2], // sessions of the windows whose updates come first: after the one in use, and of the covered ones
    visible: frame::Visible,
    resizing: Option<u64>, // the window that knows that it is being resized
    cursor: CursorIcon,
    uploads: gfx::Uploads, // scratch, for decorations
    alt: bool, // the key is held
    budget: Budget,
    kept: usize, // bytes of all windows, when last counted
    counted: Instant,
    full: Arc<AtomicBool>, // tells the IPC thread to refuse new clients
    layout_worker: worker::LayoutWorker,
    deadline: frame::Deadline,
    scratch: frame::Scratch,
    stats: frame::Stats,
    pub(crate) total_frames: u64,
    start: Instant,
    last_frame: Instant,
    last_report: Instant,
    fast_frames: u32,
}

impl App {
    pub(crate) fn new(rx: Receiver<IpcEvent>, full: Arc<AtomicBool>) -> App {
        let now = Instant::now();
        App {
            gfx: None,
            rx,
            windows: Vec::new(),
            desktop: ((0.0, 0.0), 0.0),
            arranged: false,
            cascade: 0,
            router: desk::Router::default(),
            turns: [0; 2],
            visible: frame::Visible::default(),
            resizing: None,
            cursor: CursorIcon::Default,
            uploads: gfx::Uploads::default(),
            alt: false,
            budget: Budget::from_env(),
            kept: 0,
            counted: now,
            full,
            layout_worker: worker::LayoutWorker::new(),
            deadline: frame::Deadline::new(),
            scratch: frame::Scratch::new(),
            stats: frame::Stats::default(),
            total_frames: 0,
            start: now,
            last_frame: now,
            last_report: now,
            fast_frames: 0,
        }
    }

    /// Take a window off screen.
    fn close_window(&mut self, session: u64) {
        let Some(i) = index_of(&self.windows, session) else { return };
        let window = self.windows.remove(i);
        // without a surface, nothing has been composed yet
        let mut none = gfx::Ranges::default();
        window.close(&self.layout_worker, self.gfx.as_mut().map_or(&mut none, |g| &mut g.ranges));
        self.router.closed(session);
        self.arranged = false;
        if self.windows.is_empty() {
            self.cascade = 0;
        }
    }

    /// Pass input on to the window it is for, or do what it means for a window itself.
    fn input(&mut self, event: Input) {
        let inputs = self.router.handle(event, |w| rect_of(&self.windows, w));
        self.deliver(inputs);

        let resizing = self.router.resizing();
        if resizing != self.resizing {
            for (session, on) in [(self.resizing, false), (resizing, true)] {
                if let Some(i) = session.and_then(|s| index_of(&self.windows, s)) {
                    self.windows[i].set_resizing(on);
                }
            }
            self.resizing = resizing;
        }
        let (size, scale) = self.desktop;
        if let Some((session, rect)) = self.router.placing(size, scale) {
            if let Some(i) = index_of(&self.windows, session) {
                self.windows[i].arrange(rect, scale);
            }
        }
        match self.router.take_clicked() {
            Some((session, desk::Control::Close)) => {
                if let Some(i) = index_of(&self.windows, session) {
                    self.windows[i].close_clicked(Instant::now());
                }
            }
            Some((session, desk::Control::Minimize)) => self.minimize(session),
            None => {}
        }
        let cursor = cursor_for(self.router.edges());
        if let Some(gfx) = self.gfx.as_ref().filter(|_| cursor != self.cursor) {
            gfx.window.set_cursor(cursor);
            self.cursor = cursor;
        }
    }

    fn minimize(&mut self, session: u64) {
        let (Some(i), Some(gfx)) = (index_of(&self.windows, session), self.gfx.as_mut()) else { return };
        self.windows[i].minimize(&mut gfx.ranges, &self.layout_worker);
        self.router.minimize(session);
        info!("session {session} is minimized; Alt+{} brings it back", self.router.minimized().len());
        self.refresh_pointer();
    }

    /// Bring back the minimized window at this position, if there is one.
    fn restore(&mut self, position: usize) {
        let Some((session, inputs)) = self.router.restore(position) else { return };
        self.deliver(inputs);
        if let Some(i) = index_of(&self.windows, session) {
            self.windows[i].restore();
        }
        self.refresh_pointer();
    }

    /// The windows have changed below the pointer.
    fn refresh_pointer(&mut self) {
        let inputs = self.router.refresh(|w| rect_of(&self.windows, w));
        self.deliver(inputs);
    }

    /// Count what the windows keep. Over the budget, minimized ones lose their layouts, the
    /// longest minimized first, and if that is not enough, there are no new windows.
    fn count_memory(&mut self) {
        if self.counted.elapsed() < COUNT_MEMORY {
            return;
        }
        self.counted = Instant::now();
        let windows = &mut self.windows;
        self.kept = windows.iter().map(|w| w.bytes()).sum();
        let mut minimized: Vec<usize> = self.router.minimized().iter().filter_map(|&s| index_of(&*windows, s)).collect();
        minimized.retain(|&i| !windows[i].dropped);
        let (drop, full) = self.budget.fit(self.kept, minimized.iter().map(|&i| windows[i].layout_bytes()));
        for &i in &minimized[..drop] {
            info!("over the memory budget: dropping the layouts of session {}", windows[i].session);
            windows[i].drop_layouts(&self.layout_worker);
        }
        if self.full.swap(full, Ordering::Relaxed) != full {
            warn!("memory: {}", if full { "over the budget, refusing new windows" } else { "within the budget again" });
        }
    }

    fn deliver(&mut self, inputs: Vec<(u64, Input)>) {
        for (session, input) in inputs {
            if let Some(i) = index_of(&self.windows, session) {
                self.windows[i].input(input);
            }
        }
    }

    /// Give new windows a place, and keep the others within reach if the surface has changed.
    fn arrange(&mut self, size: (f32, f32), scale: f32) {
        if self.arranged && self.desktop == (size, scale) {
            return;
        }
        (self.arranged, self.desktop) = (true, (size, scale));
        for w in &mut self.windows {
            let rect = w.frame().unwrap_or_else(|| {
                self.cascade += 1;
                desk::cascade(self.cascade - 1, size)
            });
            let rect = desk::keep(rect, size, scale);
            debug!("session {} is at {rect:?}", w.session);
            w.arrange(rect, scale);
        }
        self.refresh_pointer();
    }

    fn poll_ipc(&mut self) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                IpcEvent::Attached(window) => {
                    info!("client attached: session {}, pid {}", window.session, window.pid);
                    let inputs = self.router.opened(window.session);
                    self.windows.push(window);
                    self.arranged = false;
                    self.deliver(inputs);
                }
                IpcEvent::Detached { session } => {
                    info!("client detached: session {session}; clearing its scene");
                    self.close_window(session);
                }
            }
        }
    }

    /// Hand a layout to the window it was made for, if that still exists. Returns its index.
    fn take_result(&mut self, result: worker::RegionResult) -> Option<usize> {
        let i = index_of(&self.windows, result.session);
        match i {
            Some(i) => self.windows[i].take_result(result, &self.layout_worker, &mut self.stats),
            None => self.layout_worker.retire_layout(result.layout),
        }
        i
    }

    /// Update the window in use, and as many others as fit into a frame. Covered ones come last,
    /// but are kept up to date for when they are uncovered.
    fn update(&mut self, start: Instant, budget: Duration) {
        let active = self.router.active();
        self.layout_worker.set_front(active);
        let (windows, solver) = (&mut self.windows, &mut self.scratch.solver);
        let (worker, stats) = (&self.layout_worker, &mut self.stats);
        for w in windows.iter_mut() {
            w.begin_frame();
            if Some(w.session) == active {
                w.update(start, budget, solver, worker, stats);
            }
        }
        let mut left = UPDATE_NODES;
        for (covered, turn) in [false, true].into_iter().zip(&mut self.turns) {
            let first = windows.iter().position(|w| w.session >= *turn).unwrap_or(0);
            let (next, waited) = desk::take_turns(first, windows.len(), &mut left, |i, may| {
                let w = &mut windows[i];
                if w.minimized || w.covered != covered || Some(w.session) == active || !w.wants_update() {
                    return None;
                }
                Some(if may { w.update(start, budget, solver, worker, stats) } else { 0 })
            });
            if let Some(next) = next {
                *turn = windows[next].session;
            }
            stats.waited += waited;
        }
    }

    /// Block while visible regions of the window in use have jobs under way, but never past the
    /// deadline. The others show what they have.
    fn wait_for_layout(&mut self, until: Instant, budget: Duration) {
        let Some(active) = self.router.active().and_then(|w| index_of(&self.windows, w)) else { return };
        while self.windows[active].pending() {
            let left = until.saturating_duration_since(Instant::now());
            let result = if left.is_zero() { None } else { self.layout_worker.result_within(left) };
            let Some(result) = result else {
                self.stats.missed_deadlines += 1;
                break;
            };
            if let Some(i) = self.take_result(result) {
                self.windows[i].post_jobs(budget, &self.layout_worker);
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
        self.stats.slow_frames += u32::from(self.deadline.missed(interval) > 0);

        // attach/detach events
        self.poll_ipc();

        let Some(mut gfx) = self.gfx.take() else { return };
        self.frame(&mut gfx);
        gfx.window.request_redraw(); // client commits are not the render clock
        self.gfx = Some(gfx);
        self.count_memory();
        self.maybe_report();
    }

    /// Acquire, bring the scene up to date, wait for layout until the deadline, draw.
    fn frame(&mut self, gfx: &mut Gfx) {
        // Acquiring first: if it blocks, everything below still sees the newest state.
        let Some(surface) = gfx.acquire() else { return };
        let start = Instant::now();
        let size = gfx.logical_size();
        let scale = gfx.scale();

        self.arrange(size, scale);

        // 1. layout results that are already there
        while let Some(result) = self.layout_worker.try_result() {
            self.take_result(result);
        }

        // 2. newest scenes, behaviours, scaffolds, jobs and the wait for them
        let budget = self.deadline.budget();
        self.update(start, budget);
        self.wait_for_layout(start + budget, budget);

        // 3. compose, and upload what changed
        let drawing = Instant::now();
        gfx.tend_pages();
        self.compose(gfx, start);

        // 4. renderd -> client state
        for w in self.windows.iter_mut().filter(|w| w.updated()) {
            w.publish(self.router.pointer_in(w.session));
        }

        // 5. renderd-local overlay: proves the daemon keeps animating independent of the apps
        let (lw, lh) = size;
        let fresh = |w: &Window| w.last_update.is_some_and(|t| t.elapsed() < Duration::from_secs(3));
        let link_color = match &self.windows[..] {
            [] => RED,
            windows if windows.iter().any(|w| fresh(w)) => GREEN,
            _ => YELLOW,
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

        // 6. draw
        self.visible.clear();
        for &session in self.router.order().iter().rev() {
            let Some(i) = index_of(&self.windows, session) else { continue };
            let w = &mut self.windows[i];
            let parts = [(w.decor.at(), w.decor.draws()), (w.painted.at(), w.painted.draws())];
            w.covered = !self.visible.add(i, w.decor.at().clip, &parts, size);
        }
        let windows = &self.windows;
        let content = self.visible.lists().filter_map(|(i, part, draws)| {
            let table = if part == 0 { windows[i].decor.table() } else { windows[i].painted.table() };
            Some((table?, draws))
        });
        let cost = gfx.draw(surface, content, self.visible.area(), &overlay, size);
        self.deadline.observe_draw(drawing.elapsed());
        self.total_frames += 1;
        self.stats.frames += 1;
        let stats = &mut self.stats;
        stats.work_sum_us += cost.work_us;
        stats.work_max_us = stats.work_max_us.max(cost.work_us);
        stats.acquire_max_us = stats.acquire_max_us.max(cost.acquire_us);
        stats.present_max_us = stats.present_max_us.max(cost.present_us);
        stats.uploaded_sum += cost.uploaded;
        stats.uploaded_max = stats.uploaded_max.max(cost.uploaded);
        stats.draws_max = stats.draws_max.max(cost.draws);
        stats.instances_max = stats.instances_max.max(cost.instances);
        stats.area_max = stats.area_max.max(cost.area);
        let deadline = &mut self.deadline;
        gfx.gpu_times(|us| {
            stats.gpu.add(us);
            deadline.observe_gpu(Duration::from_micros(us));
        });
    }

    /// Compose the updated windows, and all decorations, and upload what that changed.
    fn compose(&mut self, gfx: &mut Gfx, now: Instant) {
        let stats = &mut self.stats;
        let (mut compose, mut upload) = (Duration::ZERO, Duration::ZERO);
        let (mut any_composed, mut any_uploaded) = (false, false);
        for w in self.windows.iter_mut().filter(|w| !w.minimized) {
            let moved = w.take_moved();
            let active = self.router.active() == Some(w.session);
            let buttons = [desk::Control::Minimize, desk::Control::Close].map(|c| self.router.button(w.session, c));
            let decorating = Instant::now();
            if w.decorate(active, buttons, now, &mut gfx.ranges, &mut self.uploads, &self.layout_worker) {
                gfx.upload(&self.uploads, w.decor.table());
                any_uploaded = true;
                upload += decorating.elapsed();
            } else if let Some(table) = w.decor.table().filter(|_| moved) {
                gfx.move_window(table);
            }
            if !w.updated() {
                if let Some(table) = w.painted.table().filter(|_| moved) {
                    gfx.move_window(table);
                }
                continue;
            }
            let began = Instant::now();
            let uploads_before = stats.atlas_uploads;
            w.take_glyphs(&self.layout_worker, |bitmap| {
                gfx.upload_glyphs(bitmap);
                stats.atlas_uploads += 1;
            });
            let composing = Instant::now();
            if stats.atlas_uploads > uploads_before {
                upload += composing - began;
                any_uploaded = true;
            }
            let composed = w.compose(now, &mut self.scratch, &mut gfx.ranges, &self.layout_worker, stats);
            let uploading = Instant::now();
            let table = w.painted.table();
            if composed {
                compose += uploading - composing;
                gfx.upload(self.scratch.uploads(), table);
            } else if let Some(table) = table.filter(|_| moved) {
                gfx.move_window(table);
            } else {
                continue;
            }
            any_composed |= composed;
            any_uploaded = true;
            upload += uploading.elapsed();
        }
        if any_composed {
            stats.compose.add(compose.as_micros() as u64);
        }
        if any_uploaded {
            stats.upload.add(upload.as_micros() as u64);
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
        let clients = self.windows.iter().take(LISTED);
        let clients: Vec<String> = clients.map(|w| format!("{}:pid={},seq={}", w.session, w.pid, w.seq)).collect();
        info!(
            "stats: fps={:.1} frame_ms avg={:.2} max={:.2} slow={} | cpu_us work avg={} max={} | acquire_max={}us present_max={}us | updates={} waited={} active={} windows={} covered={} clients=[{}]",
            fps,
            st.interval_sum_us as f64 / n as f64 / 1000.0,
            st.interval_max_us as f64 / 1000.0,
            st.slow_frames,
            st.work_sum_us / n,
            st.work_max_us,
            st.acquire_max_us,
            st.present_max_us,
            st.updates,
            st.waited,
            self.router.active().unwrap_or(0),
            self.windows.len(),
            self.windows.iter().filter(|w| w.covered).count(),
            clients.join(" "),
        );
        info!(
            "render: compose_us {} | upload_us {} | gpu_us {} | upload_kb total={:.1} max={:.1} atlas={} | draws={} instances={} area={:.2}",
            st.compose,
            st.upload,
            st.gpu,
            st.uploaded_sum as f64 / 1024.0,
            st.uploaded_max as f64 / 1024.0,
            st.atlas_uploads,
            st.draws_max,
            st.instances_max,
            st.area_max,
        );
        let mb = |bytes: usize| bytes as f64 / (1 << 20) as f64;
        let listed = self.windows.iter().take(LISTED);
        let windows: Vec<String> = listed.map(|w| format!("{}:{:.2}", w.session, mb(w.bytes()))).collect();
        info!(
            "memory: kept_mb={:.1} budget_mb={:.0} minimized={:?} dropped={} windows=[{}]",
            mb(self.kept),
            mb(self.budget.limit),
            self.router.minimized(),
            self.windows.iter().filter(|w| w.dropped).count(),
            windows.join(" "),
        );
        // regions that were not on their final layout in some frames
        let degraded: Vec<String> = st
            .rungs
            .iter()
            .filter_map(|((session, id), frames)| {
                let parts: Vec<String> = (1..frame::RUNGS.len())
                    .filter(|&i| frames[i] > 0)
                    .map(|i| format!("{}={}", frame::RUNGS[i], frames[i]))
                    .collect();
                (!parts.is_empty()).then(|| format!("{session}/{id}:{}", parts.join(",")))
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
        self.stats = frame::Stats::default();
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
                Surface::default_attributes()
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
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                info!("scale factor changed to {scale_factor}");
            }
            WindowEvent::Occluded(o) => info!("occluded: {o}"),
            WindowEvent::Focused(f) => {
                debug!("focused: {f}");
                if !f {
                    self.alt = false;
                    self.input(Input::FocusLost);
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                if let Some(g) = &self.gfx {
                    let sf = g.window.scale_factor();
                    self.input(Input::Move((position.x / sf) as f32, (position.y / sf) as f32));
                }
            }
            WindowEvent::ModifiersChanged(m) => self.alt = m.state().alt_key(),
            WindowEvent::CursorLeft { .. } => self.input(Input::Leave),
            WindowEvent::MouseInput { state, button, .. } => {
                let down = state == ElementState::Pressed;
                let index = match button {
                    MouseButton::Left => Some(0),
                    MouseButton::Right => Some(1),
                    MouseButton::Middle => Some(2),
                    _ => None,
                };
                if let Some(button) = index {
                    self.input(Input::Button { button, down });
                }
                debug!("mouse {button:?} {state:?}");
            }
            WindowEvent::KeyboardInput { event, .. } => {
                let digit = DIGITS.iter().position(|&d| event.physical_key == PhysicalKey::Code(d));
                if let Some(position) = digit.filter(|_| self.alt) {
                    if event.state == ElementState::Pressed && !event.repeat {
                        self.restore(position);
                    }
                    return;
                }
                let key = match &event.logical_key {
                    Key::Named(NamedKey::Escape) => Some('\u{1b}'),
                    Key::Named(NamedKey::Enter) => Some('\r'),
                    Key::Named(NamedKey::Space) => Some(' '),
                    Key::Character(text) => text.chars().next(),
                    _ => None,
                };
                if let Some(key) = key.filter(|_| event.state == ElementState::Pressed && !event.repeat) {
                    self.input(Input::Key(key));
                }
            }
            WindowEvent::RedrawRequested => self.redraw(el),
            _ => {}
        }
    }
}
