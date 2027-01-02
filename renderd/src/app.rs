use crate::{frame, gfx, input::Input, ipc, window::Window, worker};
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
    keyboard::{Key, NamedKey},
    raw_window_handle::{HasWindowHandle, RawWindowHandle},
    window::{Window as Surface, WindowId},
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

/// Owns the surface and everything that is not per client.
pub(crate) struct App {
    gfx: Option<Gfx>,
    rx: Receiver<IpcEvent>,
    window: Option<Box<Window>>, // of the client; it fills the surface
    layout_worker: worker::LayoutWorker,
    deadline: frame::Deadline,
    scratch: frame::Scratch,
    stats: frame::Stats,
    pub(crate) total_frames: u64,
    dropped_frames: u64,
    start: Instant,
    last_frame: Instant,
    last_report: Instant,
    fast_frames: u32,
    pointer: (f32, f32), // on the surface, logical px
    inside: bool,        // the pointer is on the surface
    buttons: u32,
}

impl App {
    pub(crate) fn new(rx: Receiver<IpcEvent>) -> App {
        let now = Instant::now();
        App {
            gfx: None,
            rx,
            window: None,
            layout_worker: worker::LayoutWorker::new(),
            deadline: frame::Deadline::new(),
            scratch: frame::Scratch::new(),
            stats: frame::Stats::default(),
            total_frames: 0,
            dropped_frames: 0,
            start: now,
            last_frame: now,
            last_report: now,
            fast_frames: 0,
            pointer: (0.0, 0.0),
            inside: false,
            buttons: 0,
        }
    }

    /// Take the client's content off screen.
    fn close_window(&mut self) {
        let Some(window) = self.window.take() else { return };
        // without a surface, nothing has been composed yet
        let mut none = gfx::Ranges::default();
        window.close(&self.layout_worker, self.gfx.as_mut().map_or(&mut none, |g| &mut g.ranges));
    }

    fn input(&mut self, event: Input) {
        if let Some(w) = self.window.as_mut() {
            w.input(event);
        }
    }

    fn resized(&mut self) {
        if let Some(w) = self.window.as_mut() {
            w.resized();
        }
    }

    fn poll_ipc(&mut self) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                IpcEvent::Attached(mut window) => {
                    if let Some(old) = &self.window {
                        warn!("session {} replaced by session {}", old.session, window.session);
                    }
                    info!("client attached: session {}, pid {}", window.session, window.pid);
                    self.close_window();
                    window.place_pointer(self.pointer, self.inside);
                    self.window = Some(window);
                }
                IpcEvent::Detached { session } => {
                    if self.window.as_ref().map(|w| w.session) == Some(session) {
                        info!("client detached: session {session}; clearing its scene");
                        self.close_window();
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
        let size = gfx.logical_size();
        let scale = gfx.scale();

        // 1. newest retained scene
        if let Some(w) = self.window.as_mut() {
            w.begin_frame(start, &mut self.stats);
        }

        // 2. layout results that are already there
        while let Some(result) = self.layout_worker.try_result() {
            match self.window.as_mut() {
                Some(w) => w.take_result(result, &self.layout_worker, &mut self.stats),
                None => self.layout_worker.retire_layout(result.layout),
            }
        }

        // 3. behaviours, scaffold, jobs and the wait for them
        let budget = self.deadline.budget();
        let (scene, settled) = match self.window.as_mut() {
            Some(w) => w.layout(size, scale, start, budget, &mut self.scratch.solver, &self.layout_worker, &mut self.stats),
            None => (None, true),
        };

        // 4. compose
        let drawing = Instant::now();
        gfx.tend_pages();
        let mut upload = Duration::ZERO;
        let uploads_before = self.stats.atlas_uploads;
        if let Some(w) = self.window.as_mut() {
            let stats = &mut self.stats;
            w.take_glyphs(&self.layout_worker, |bitmap| {
                gfx.upload_glyphs(bitmap);
                stats.atlas_uploads += 1;
            });
            let composing = Instant::now();
            if stats.atlas_uploads > uploads_before {
                upload += composing - drawing;
            }
            let (scratch, ranges) = (&mut self.scratch, &mut gfx.ranges);
            let (scene, worker) = (scene.as_deref(), &self.layout_worker);
            let composed = w.compose(scene, settled, scale, start, scratch, ranges, worker, &mut self.stats);
            if composed {
                let uploading = Instant::now();
                self.stats.compose.add((uploading - composing).as_micros() as u64);
                gfx.upload(self.scratch.uploads(), w.painted.slots());
                upload += uploading.elapsed();
            }
        }
        if !upload.is_zero() {
            self.stats.upload.add(upload.as_micros() as u64);
        }

        // 5. renderd -> client state; the window is at the surface's origin
        let (lw, lh) = size;
        if let Some(w) = self.window.as_mut() {
            w.publish(size, self.pointer, self.buttons, self.total_frames, self.dropped_frames);
        }

        // 6. renderd-local overlay: proves the daemon keeps animating independent of the app
        let link_color = match &self.window {
            None => RED,
            Some(w) => match w.last_update {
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

        // 7. draw
        let (content, area) = self.window.as_ref().map_or((&[][..], 0.0), |w| w.painted.draws());
        let cost = gfx.draw(surface, content, area, &overlay, size);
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
        if let Some(w) = &self.window {
            w.shm.header().fps_milli.store((fps * 1000.0).round() as u32, Ordering::Relaxed);
        }
        let (sid, seq, pid) = match &self.window {
            Some(w) => (w.session as i64, w.seq, w.pid),
            None => (-1, 0, 0),
        };
        info!(
            "stats: fps={:.1} frame_ms avg={:.2} max={:.2} slow={} | cpu_us work avg={} max={} | acquire_max={}us present_max={}us | client session={} pid={} seq={} updates={}",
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
            st.updates,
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
                self.resized();
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                info!("scale factor changed to {scale_factor}");
                self.resized(); // reshape at the new physical size
            }
            WindowEvent::Occluded(o) => info!("occluded: {o}"),
            WindowEvent::Focused(f) => {
                debug!("focused: {f}");
                if !f {
                    self.input(Input::FocusLost);
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                if let Some(g) = &self.gfx {
                    let sf = g.window.scale_factor();
                    self.pointer = ((position.x / sf) as f32, (position.y / sf) as f32);
                    self.inside = true;
                    self.input(Input::Move(self.pointer.0, self.pointer.1));
                }
            }
            WindowEvent::CursorLeft { .. } => {
                self.inside = false;
                self.input(Input::Leave);
            }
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
                    self.input(Input::Button { button, down });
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
                    self.input(Input::Key(key));
                }
            }
            WindowEvent::RedrawRequested => self.redraw(el),
            _ => {}
        }
    }
}
