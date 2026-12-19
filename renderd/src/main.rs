mod elevate;
mod gfx;
mod ipc;
mod rt;
mod gesture;
mod layout;
mod worker;

use gfx::Gfx;
use gesture::ActiveGesture;
use layout::{LRect, Overrides};
use worker::Displayed;
use ipc::IpcEvent;
use log::{debug, error, info, warn};
use proto::{ReadOutcome, Rect, Shm};
use proto::scene::{SceneSnapshot, SnapMeta, END_REVERT, TRIGGER_CLICK, TRIGGER_DRAG};
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
        Arc,
    },
    time::{Duration, Instant},
};
use winit::{
    application::ApplicationHandler,
    dpi::LogicalSize,
    event::{ElementState, MouseButton, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    keyboard::{Key, NamedKey},
    raw_window_handle::{HasWindowHandle, RawWindowHandle},
    window::{Window, WindowId},
};

static SHUTDOWN: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_sig: libc::c_int) {
    // First signal: ask the render loop to exit. Second signal: die immediately.
    if SHUTDOWN.swap(true, Ordering::SeqCst) {
        unsafe { libc::_exit(130) };
    }
}

const GREEN: [f32; 4] = [0.2, 0.9, 0.3, 1.0];
const YELLOW: [f32; 4] = [0.95, 0.8, 0.1, 1.0];
const RED: [f32; 4] = [0.95, 0.2, 0.2, 1.0];

/// Per-second statistics, reset after each report.
#[derive(Default)]
struct Stats {
    frames: u32,
    slow_frames: u32,
    interval_sum_us: u64,
    interval_max_us: u64,
    read_sum_us: u64,
    read_max_us: u64,
    work_sum_us: u64,
    work_max_us: u64,
    acquire_max_us: u64,
    present_max_us: u64,
    updates: u32,
    torn: u32,
    retries: u32,
    lat_last_us: i64,
    lat_max_us: i64,
}

struct Session {
    id: u64,
    pid: i32,
    shm: Arc<Shm>,
    last_gen: u64,
    last_update: Option<Instant>,
}

struct App {
    gfx: Option<Gfx>,
    rx: Receiver<IpcEvent>,
    session: Option<Session>,
    snapshot: Box<SceneSnapshot>,
    snap_meta: SnapMeta,
    layout_worker: worker::LayoutWorker,
    layout_version: u64,
    accept_from: u64, // results older than this belong to a previous session
    layout_retry: bool,
    hidden_buf: Vec<bool>,
    displayed: Option<Displayed>,
    draw_buf: Vec<Rect>,
    overrides: Overrides,
    active_gesture: Option<ActiveGesture>,
    active_click: bool,
    press_origin: Option<(f32, f32)>,
    end_seq: u64,
    pending_events: VecDeque<(u64, Vec<(u32, u8, f32)>)>,
    client_rects: u32,
    stats: Stats,
    total_frames: u64,
    start: Instant,
    last_frame: Instant,
    last_report: Instant,
    fast_frames: u32,
    mouse: (f32, f32),
    buttons: u32,
}

impl App {
    fn new(rx: Receiver<IpcEvent>) -> App {
        let now = Instant::now();
        App {
            gfx: None,
            rx,
            session: None,
            snapshot: SceneSnapshot::boxed(),
            snap_meta: SnapMeta::default(),
            layout_worker: worker::LayoutWorker::new(),
            layout_version: 0,
            accept_from: 0,
            layout_retry: false,
            hidden_buf: Vec::with_capacity(proto::scene::MAX_NODES),
            displayed: None,
            draw_buf: Vec::with_capacity(proto::scene::MAX_NODES),
            overrides: Overrides::new(),
            active_gesture: None,
            active_click: false,
            press_origin: None,
            end_seq: 0,
            pending_events: VecDeque::new(),
            client_rects: 0,
            stats: Stats::default(),
            total_frames: 0,
            start: now,
            last_frame: now,
            last_report: now,
            fast_frames: 0,
            mouse: (0.0, 0.0),
            buttons: 0,
        }
    }

    fn poll_ipc(&mut self) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                IpcEvent::Attached { session, shm, pid } => {
                    if let Some(old) = &self.session {
                        warn!("session {} replaced by session {}", old.id, session);
                    }
                    info!("client attached: session {session}, pid {pid}");
                    self.session = Some(Session { id: session, pid, shm, last_gen: 0, last_update: None });
                    self.client_rects = 0;
                    self.end_seq = 0;
                    self.pending_events.clear();
                    self.overrides.clear();
                    self.snap_meta = SnapMeta::default();
                    self.displayed = None;
                    self.active_gesture = None;
                    self.active_click = false;
                    self.accept_from = self.layout_version.wrapping_add(1);
                    self.layout_retry = false;
                }
                IpcEvent::Detached { session } => {
                    if self.session.as_ref().map(|s| s.id) == Some(session) {
                        info!("client detached: session {session}; clearing its scene");
                        self.session = None;
                        self.client_rects = 0;
                        self.displayed = None;
                        self.active_gesture = None;
                        self.active_click = false;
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
        if interval > Duration::from_millis(20) {
            self.stats.slow_frames += 1;
        }

        // 1. attach/detach events
        self.poll_ipc();

        let Some(gfx) = self.gfx.as_mut() else { return };

        // 2. latest scene from the client (never blocks)
        let t_read = Instant::now();
        let mut updated = false;
        if let Some(s) = self.session.as_mut() {
            let (outcome, retries) = s.shm.read_snapshot(self.snap_meta.generation, &mut self.snapshot, &mut self.snap_meta);
            self.stats.retries += retries;
            match outcome {
                ReadOutcome::Updated => {
                    let lat_us = (proto::now_ns() as i64 - self.snap_meta.commit_ns as i64) / 1000;
                    let skipped = self.snap_meta.generation.saturating_sub(s.last_gen + 1);
                    debug!(
                        "scene update: session {} gen {} ({} generations skipped) rects={} commit->seen latency={} us",
                        s.id,
                        self.snap_meta.generation,
                        if s.last_gen == 0 { 0 } else { skipped },
                        self.snapshot.n_nodes,
                        lat_us
                    );
                    s.last_gen = self.snap_meta.generation;
                    s.last_update = Some(now);
                    self.stats.updates += 1;
                    self.stats.lat_last_us = lat_us;
                    self.stats.lat_max_us = self.stats.lat_max_us.max(lat_us);
                    updated = true;
                }
                ReadOutcome::Torn => {
                    self.stats.torn += 1;
                    warn!("scene read gave up after bounded retries (writer mid-commit?); keeping previous scene");
                }
                ReadOutcome::Unchanged => {}
            }
        }
        let read_us = t_read.elapsed().as_micros() as u64;
        self.stats.read_sum_us += read_us;
        self.stats.read_max_us = self.stats.read_max_us.max(read_us);

        if updated {
            while self.pending_events.front().is_some_and(|(seq, _)| self.snapshot.ack_seq >= *seq) {
                if let Some((_, values)) = self.pending_events.pop_front() {
                    for (node, prop, value) in values {
                        let key = (node, prop);
                        if let Some((_, _, latest)) = self.pending_events.iter().rev().flat_map(|(_, vs)| vs.iter()).find(|(n, p, _)| (*n, *p) == key) {
                            self.overrides.insert(key, *latest);
                        } else if self.overrides.get(&key).is_some_and(|v| *v == value) {
                            self.overrides.remove(&key);
                        }
                    }
                }
            }
        }
        if (updated || self.layout_retry) && self.session.is_some() {
            self.layout_version = self.layout_version.wrapping_add(1);
            self.layout_retry = !self.layout_worker.submit(self.layout_version, &self.snapshot, gfx.logical_size(), &self.overrides);
        }
        
        while let Some(result) = self.layout_worker.try_result() {
            match result {
                Ok(d) => {
                    let newer = d.version >= self.accept_from
                        && self.displayed.as_ref().map_or(true, |cur| d.version > cur.version);
                    if newer && self.active_gesture.is_none() {
                        gfx.upload_client(&d.rects);
                        self.client_rects = d.rects.len() as u32;
                        if let Some(old) = self.displayed.replace(d) {
                            self.layout_worker.retire(old);
                        }
                    } else {
                        debug!("discarding stale or leased layout result (version {})", d.version);
                        self.layout_worker.retire(d);
                    }
                }
                Err(e) => warn!("layout worker: {e}"),
            }
        }

        // 3. renderd -> client state
        let (lw, lh) = gfx.logical_size();
        let mut gesture_failed = false;
        if let Some(g) = self.active_gesture.as_mut().filter(|_| !self.active_click) {
            if let Err(e) = g.step(self.mouse, self.start.elapsed().as_secs_f32(), interval.as_secs_f32()) {
                warn!("gesture layout failed: {e:?}");
                gesture_failed = true;
            } else if let Some(d) = self.displayed.as_ref() {
                let nodes = d.snapshot.nodes();
                self.hidden_buf.clear();
                self.hidden_buf.resize(nodes.len(), false);
                for &i in &d.index.preorder {
                    let own = g.island.visibility(nodes[i].id).map_or(d.own_visible[i], |v| v > 0.0);
                    self.hidden_buf[i] = !own || d.index.parent[i].is_some_and(|p| self.hidden_buf[p]);
                }
                self.draw_buf.clear();
                for (i, nd) in nodes.iter().enumerate() {
                    let mut r = LRect::default();
                    let mut cur = Some(i);
                    while let Some(j) = cur {
                        let local = g.island.rect(nodes[j].id).unwrap_or(d.solved.rects[j]);
                        r.x += local.x;
                        r.y += local.y;
                        if j == i { r.w = local.w; r.h = local.h; }
                        cur = d.index.parent[j];
                    }
                    let mut color = nd.color;
                    if self.hidden_buf[i] { color[3] = 0.0; }
                    self.draw_buf.push(Rect { x: r.x, y: r.y, w: r.w, h: r.h, color });
                }
                gfx.upload_client(&self.draw_buf);
                self.client_rects = self.draw_buf.len() as u32;
            }
        }
        if gesture_failed {
            self.active_gesture = None;
            self.active_click = false;
            self.press_origin = None;
            if let Some(d) = self.displayed.as_ref() {
                gfx.upload_client(&d.rects);
                self.client_rects = d.rects.len() as u32;
            }
        }
        if let Some(s) = &self.session {
            s.shm.set_window(lw as u32, lh as u32);
            s.shm.set_mouse(self.mouse.0, self.mouse.1, self.buttons);
            s.shm.header().frames_presented.store(self.total_frames, Ordering::Relaxed);
        }

        // 4. renderd-local overlay: proves the daemon keeps animating independent of the app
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
            Rect { x: 0.0, y: lh - 10.0, w: lw, h: 10.0, color: [0.0, 0.0, 0.0, 0.6] },
            Rect { x: bx, y: lh - 10.0, w: bar_w, h: 10.0, color: [1.0, 1.0, 1.0, 0.9] },
            Rect { x: lw - 24.0, y: 8.0, w: 16.0, h: 16.0, color: link_color },
        ];

        // 5. draw
        if let Some(timing) = gfx.render(self.client_rects, &overlay, (lw, lh)) {
            self.total_frames += 1;
            self.stats.frames += 1;
            self.stats.work_sum_us += timing.work_us;
            self.stats.work_max_us = self.stats.work_max_us.max(timing.work_us);
            self.stats.acquire_max_us = self.stats.acquire_max_us.max(timing.acquire_us);
            self.stats.present_max_us = self.stats.present_max_us.max(timing.present_us);
        }

        self.maybe_report();
        // Keep polling the non-blocking layout worker and present its result as soon as it
        // finishes; client commits are not the render clock.
        if let Some(gfx) = &self.gfx { gfx.window.request_redraw(); }
    }

    fn maybe_report(&mut self) {
        let elapsed = self.last_report.elapsed();
        if elapsed < Duration::from_secs(1) {
            return;
        }
        let st = &self.stats;
        let n = st.frames.max(1) as u64;
        let (sid, gen, pid) = match &self.session {
            Some(s) => (s.id as i64, s.last_gen, s.pid),
            None => (-1, 0, 0),
        };
        info!(
            "stats: fps={:.1} frame_ms avg={:.2} max={:.2} slow(>20ms)={} | cpu_us read avg={} max={} work avg={} max={} | acquire_max={}us present_max={}us | client session={} pid={} gen={} rects={} updates={} torn={} retries={} latency_us last={} max={}",
            st.frames as f64 / elapsed.as_secs_f64(),
            st.interval_sum_us as f64 / n as f64 / 1000.0,
            st.interval_max_us as f64 / 1000.0,
            st.slow_frames,
            st.read_sum_us / n,
            st.read_max_us,
            st.work_sum_us / n,
            st.work_max_us,
            st.acquire_max_us,
            st.present_max_us,
            sid,
            pid,
            gen,
            self.client_rects,
            st.updates,
            st.torn,
            st.retries,
            st.lat_last_us,
            st.lat_max_us,
        );
        self.stats = Stats { lat_last_us: self.stats.lat_last_us, ..Stats::default() };
        self.last_report = Instant::now();
    }

    /// Topmost hittable node under `p`, resolved against the displayed scene only.
    fn hit_test(&self, p: (f32, f32)) -> Option<u32> {
        let d = self.displayed.as_ref()?;
        d.snapshot.nodes().iter().enumerate().rev().find(|(i, nd)| {
            nd.flags & proto::scene::FLAG_HIT != 0 && !d.hidden[*i] && {
                let r = layout::abs_rect(&d.index, &d.solved, *i);
                p.0 >= r.x && p.0 <= r.x + r.w && p.1 >= r.y && p.1 <= r.y + r.h
            }
        }).map(|(_, nd)| nd.id)
    }

    /// After a gesture is abandoned: show the displayed scene again, and resubmit the newest
    /// commit in case results were discarded while the gesture ran.
    fn abort_gesture_view(&mut self) {
        self.active_click = false;
        self.press_origin = None; // otherwise the next CursorMoved restarts the drag
        if let (Some(gfx), Some(d)) = (self.gfx.as_mut(), self.displayed.as_ref()) {
            gfx.upload_client(&d.rects);
            self.client_rects = d.rects.len() as u32;
        }
        if self.session.is_some() {
            self.submit_layout();
        }
    }

    /// Queue a layout job from the newest committed snapshot. If the mailbox is busy,
    /// `redraw` retries next frame.
    fn submit_layout(&mut self) {
        let Some(gfx) = self.gfx.as_ref() else { return };
        self.layout_version = self.layout_version.wrapping_add(1);
        let ok = self.layout_worker.submit(self.layout_version, &self.snapshot, gfx.logical_size(), &self.overrides);
        self.layout_retry = !ok;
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
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => info!("scale factor changed to {scale_factor}"),
            WindowEvent::Occluded(o) => info!("occluded: {o}"),
            WindowEvent::Focused(f) => debug!("focused: {f}"),
            WindowEvent::CursorMoved { position, .. } => {
                if let Some(g) = &self.gfx {
                    let sf = g.window.scale_factor();
                    self.mouse = ((position.x / sf) as f32, (position.y / sf) as f32);
                }
                                let event_queue_full = self.snapshot.ack_seq.saturating_add(proto::EVENT_CAPACITY as u64) <= self.end_seq;
                if self.active_gesture.is_none() && !event_queue_full {
                    if let Some(press) = self.press_origin {
                        if let Some(hit) = self.hit_test(press) {
                            if let Some(d) = self.displayed.as_ref() {
                                let found = d.snapshot.behaviors().iter().enumerate().position(|(bi, b)| {
                                    b.trigger_node == hit && b.button == 0 && b.trigger_kind == TRIGGER_DRAG
                                        && d.behaviors.get(bi).is_some_and(|r| r.is_some())
                                });
                                if let Some(bi) = found {
                                    let b = &d.snapshot.behaviors()[bi];
                                    let (dx, dy) = (self.mouse.0 - press.0, self.mouse.1 - press.1);
                                    if dx * dx + dy * dy >= b.slop_px.max(0.0).powi(2) {
                                        if let Some(resolved) = d.behaviors[bi].as_ref() {
                                            match ActiveGesture::begin_resolved(&d.snapshot, &d.index, &d.solved, &self.overrides, bi, resolved, press) {
                                                Ok(g) => self.active_gesture = Some(g),
                                                Err(e) => warn!("gesture rejected: {e:?}"),
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let bit = match button {
                    MouseButton::Left => 1,
                    MouseButton::Right => 2,
                    MouseButton::Middle => 4,
                    _ => 0,
                };
                if state == ElementState::Pressed {
                    self.buttons |= bit;
                    if button == MouseButton::Left && self.active_gesture.is_none() {
                        self.press_origin = Some(self.mouse);
                        if let Some(hit) = self.hit_test(self.mouse) {
                            if let Some(d) = self.displayed.as_ref() {
                                let found = d.snapshot.behaviors().iter().enumerate().position(|(bi, b)| {
                                    b.trigger_node == hit && b.button == 0 && b.trigger_kind == TRIGGER_CLICK
                                        && d.behaviors.get(bi).is_some_and(|r| r.is_some())
                                });
                                if let Some(bi) = found {
                                    if let Some(resolved) = d.behaviors[bi].as_ref() {
                                        match ActiveGesture::begin_resolved(&d.snapshot, &d.index, &d.solved, &self.overrides, bi, resolved, self.mouse) {
                                            Ok(g) => { self.active_gesture = Some(g); self.active_click = true; }
                                            Err(e) => warn!("click rejected: {e:?}"),
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else {
                    self.buttons &= !bit;
                    if button == MouseButton::Left {
                        self.press_origin = None;
                        if let Some(mut g) = self.active_gesture.take() {
                            if self.active_click { let _ = g.step(self.mouse, self.start.elapsed().as_secs_f32(), 0.0); }
                            self.active_click = false;
                            self.end_seq = self.end_seq.wrapping_add(1).max(1);
                            let behavior_id = g.behavior_id;
                            let ended_values: Vec<(u32, u8, f32)> = if g.on_end == END_REVERT { Vec::new() } else {
                                g.finals().iter().map(|(r, v)| (r.node, r.prop, *v)).collect()
                            };
                            if g.on_end == END_REVERT {
                                let mut g = g;
                                let _ = g.cancel();
                                self.abort_gesture_view();
                            } else {
                                for (target, value) in g.finals() {
                                    self.overrides.insert((target.node, target.prop), *value);
                                }
                                self.submit_layout();
                            }
                            if let Some(session) = &self.session {
                                session.shm.publish_behavior_ended(self.end_seq, behavior_id, &ended_values);
                                self.pending_events.push_back((self.end_seq, ended_values));
                            }
                        }
                    }
                }
                debug!("mouse {button:?} {state:?} -> buttons={:#05b}", self.buttons);
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if event.state == ElementState::Pressed && matches!(event.logical_key, Key::Named(NamedKey::Escape)) {
                    if let Some(mut g) = self.active_gesture.take() {
                        let _ = g.cancel();
                        self.abort_gesture_view();
                    } else {
                        info!("escape pressed, exiting"); el.exit();
                    }
                }
            }
            WindowEvent::RedrawRequested => self.redraw(el),
            _ => {}
        }
    }
}

fn parse_rt_args() -> (rt::RtConfig, elevate::Method) {
    let mut cfg = rt::RtConfig { fifo: true, mlock: true, prio: 20 };
    let mut method = elevate::Method::Auto;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--no-rt" => {
                cfg.fifo = false;
                cfg.mlock = false;
            }
            "--no-fifo" => cfg.fifo = false,
            "--no-mlock" => cfg.mlock = false,
            "--rt-prio" => {
                cfg.prio = args.next().and_then(|v| v.parse().ok()).unwrap_or_else(|| {
                    eprintln!("--rt-prio needs an integer (1..=99)");
                    std::process::exit(2);
                });
            }
            "--elevate" => {
                method = args.next().and_then(|v| elevate::Method::parse(&v)).unwrap_or_else(|| {
                    eprintln!("--elevate needs one of: auto, pkexec, sudo, none");
                    std::process::exit(2);
                });
            }
            "-h" | "--help" => {
                println!("usage: renderd [--no-rt] [--no-fifo] [--no-mlock] [--rt-prio N] [--elevate auto|pkexec|sudo|none]\n\nenv: RUST_LOG, RENDERD_SOCKET, RENDERD_PRESENT=fifo|mailbox|immediate");
                std::process::exit(0);
            }
            other => {
                eprintln!("unknown argument {other}");
                std::process::exit(2);
            }
        }
    }
    (cfg, method)
}

fn main() {
    // Helper mode (runs as root via pkexec/sudo): must come before anything else.
    if let Some(code) = elevate::maybe_run_helper() {
        std::process::exit(code);
    }

    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn,renderd=debug,proto=debug"))
        .format_timestamp_micros()
        .init();

    let (cfg, elevate_method) = parse_rt_args();
    info!("renderd starting, pid {}", std::process::id());
    for var in ["XDG_SESSION_TYPE", "WAYLAND_DISPLAY", "DISPLAY", "XDG_RUNTIME_DIR"] {
        info!("env {var}={}", std::env::var(var).unwrap_or_else(|_| "<unset>".into()));
    }

    elevate::request_limits(elevate_method, &cfg);
    rt::apply(&cfg);

    unsafe {
        libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGTERM, on_signal as *const () as libc::sighandler_t);
    }

    let (tx, rx) = mpsc::channel();
    if let Err(e) = ipc::start(tx) {
        error!("cannot start IPC: {e}");
        std::process::exit(1);
    }

    let el = EventLoop::new().expect("cannot create event loop");
    el.set_control_flow(ControlFlow::Wait); // redraws are driven by request_redraw (frame-paced)
    let mut app = App::new(rx);
    if let Err(e) = el.run_app(&mut app) {
        error!("event loop error: {e}");
    }

    ipc::cleanup();
    info!("renderd exiting after {} frames", app.total_frames);
}
