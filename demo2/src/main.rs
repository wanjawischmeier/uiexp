//! Demo client for renderd: attaches over the UNIX socket, maps shared memory, and publishes
//! a flexbox divider scene with a recorded drag behavior.
//!
//! usage: app [--hz N] [--stall]
//!   --hz N    ticks (layout updates) per second, default 1
//!   --stall   every 5th tick, block for 2 s before committing, to show that renderd keeps
//!             animating at full frame rate while the app is stuck

use log::{debug, info, warn};
use proto::{Hello, Shm};
use sdk::{on_click, on_drag, AlignItems, Bind, Cmp, Freeze, Justify, Len, NodeSpec, Prop, SceneBuilder, NO_NODE};
use std::{
    io::{self, ErrorKind, Read},
    os::unix::net::UnixStream,
    path::Path,
    sync::atomic::Ordering,
    thread,
    time::{Duration, Instant},
};

struct Args {
    hz: f64,
    stall: bool,
}

fn parse_args() -> Args {
    let mut args = Args { hz: 1.0, stall: false };
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--hz" => {
                args.hz = it.next().and_then(|v| v.parse().ok()).filter(|v: &f64| *v > 0.0).unwrap_or_else(|| {
                    eprintln!("--hz needs a positive number");
                    std::process::exit(2);
                });
            }
            "--stall" => args.stall = true,
            "-h" | "--help" => {
                println!("usage: app [--hz N] [--stall]\n\nenv: RUST_LOG, RENDERD_SOCKET");
                std::process::exit(0);
            }
            other => {
                eprintln!("unknown argument {other}");
                std::process::exit(2);
            }
        }
    }
    args
}

fn build_scene(tick: u64, ack: u64, sidebar_width: f32, slider_width: f32, menu_open: bool, selected: u32, dropped_frames: u64, fps: f32) -> Box<proto::scene::SceneSnapshot> {
    let split = on_drag(1, 5).lease(3).record(|g| {
        g.set(4, Prop::Width, (g.start(4, Prop::Width) + g.pointer_dx()).clamp(130.0, 360.0));
    }).unwrap();
    let slider = on_drag(2, 20).lease(18).record(|g| {
        g.set(20, Prop::Width, (g.start(20, Prop::Width) + g.pointer_dx()).clamp(24.0, 220.0));
    }).unwrap();
    // Clicks need a valid program/output; writing the node's captured height back is a no-op.
    let click = |id, node| on_click(id, node).lease(node).record(|g| {
        g.set(node, Prop::Height, g.start(node, Prop::Height));
    }).unwrap();
    let menu_click = on_click(102, 9).lease(10).record(|g| {
        g.set(10, Prop::Height, 112.0);
        g.set(10, Prop::Visibility, 1.0);
    }).unwrap();
    let option_a = on_click(103, 11).lease(10).record(|g| {
        g.set(10, Prop::Visibility, 0.0);
        g.set(10, Prop::Height, 0.0);
    }).unwrap();
    let option_b = on_click(104, 12).lease(10).record(|g| {
        g.set(10, Prop::Visibility, 0.0);
        g.set(10, Prop::Height, 0.0);
    }).unwrap();
    let panel_h = if menu_open { 112.0 } else { 0.0 };
    let select_a = on_click(100, 7).record(|g| g.set_var(1, 100.0)).unwrap();
    let select_b = on_click(101, 8).record(|g| g.set_var(1, 101.0)).unwrap();
    let (idle, on_a, on_b) = ([0.25, 0.28, 0.38, 1.0], [0.35, 0.58, 0.9, 1.0], [0.35, 0.75, 0.48, 1.0]);
    let label = [0.92, 0.94, 1.0, 1.0];
    let mut scene = SceneBuilder::new();
    scene.ack(ack)
        .node(NodeSpec::new(1, NO_NODE).column().color([0.08, 0.09, 0.13, 1.0]))
        .node(NodeSpec::new(2, 1).height(Len::px(42.0)).shrink(0.0).padding(8.0).gap(16.0).align_items(AlignItems::Center).color([0.18, 0.2, 0.29, 1.0]))
        .node(NodeSpec::text(30, 2, "renderd text demo", 18.0).text_color(label))
        .node(NodeSpec::text(37, 2, &format!("tick {tick}"), 14.0).text_color([0.6, 0.7, 0.9, 1.0]))
        .node(NodeSpec::text(39, 2, &format!("renderd {fps:.1} fps"), 13.0).text_color([0.65, 0.85, 0.72, 1.0]))
        .node(NodeSpec::text(40, 2, &format!("dropped {dropped_frames}"), 13.0).text_color([0.95, 0.68, 0.5, 1.0]))
        .node(NodeSpec::new(3, 1).grow(1.0).basis(Len::px(0.0)).row())
        .node(NodeSpec::new(4, 3).width(Len::px(sidebar_width)).min_width(Len::px(130.0)).max_width(Len::px(360.0)).shrink(0.0).column().color([0.13, 0.15, 0.22, 1.0]).radius(14.0).border(1.0, [0.32, 0.36, 0.5, 1.0]))
        .node(NodeSpec::new(5, 3).width(Len::px(8.0)).shrink(0.0).hit().color([0.85, 0.68, 0.25, 1.0]))
        .node(NodeSpec::new(6, 3).grow(1.0).basis(Len::px(0.0)).column().padding(12.0).gap(8.0).color([0.1, 0.12, 0.17, 1.0]))
        .node(NodeSpec::new(7, 4).height(Len::px(48.0)).shrink(0.0).hit().padding(12.0).align_items(AlignItems::Center).color(idle).radius(9.0).border(1.0, [0.52, 0.64, 0.88, 1.0]))
        .node(NodeSpec::text(31, 7, "Button A", 15.0).text_color(label))
        .node(NodeSpec::new(8, 4).height(Len::px(48.0)).shrink(0.0).hit().padding(12.0).align_items(AlignItems::Center).color(idle).radius(9.0).border(1.0, [0.45, 0.72, 0.58, 1.0]))
        .node(NodeSpec::text(32, 8, "Button B", 15.0).text_color(label))
        .node(NodeSpec::new(9, 6).height(Len::px(42.0)).shrink(0.0).hit().padding(8.0).align_items(AlignItems::Center).justify(Justify::Center).color([0.3, 0.25, 0.4, 1.0]).radius(8.0).border(1.0, [0.58, 0.48, 0.72, 1.0]))
        .node(NodeSpec::text(33, 9, "Menu", 15.0).text_color(label))
        .node(NodeSpec::new(10, 6).height(Len::px(panel_h)).shrink(0.0).column().visible(menu_open).color([0.22, 0.2, 0.31, 1.0]).radius(10.0).border(1.0, [0.4, 0.36, 0.54, 1.0]))
        .node(NodeSpec::new(11, 10).height(Len::px(52.0)).shrink(0.0).hit().padding(12.0).align_items(AlignItems::Center).color([0.45, 0.32, 0.55, 1.0]))
        .node(NodeSpec::text(34, 11, "Option A", 15.0).text_color(label))
        .node(NodeSpec::new(12, 10).height(Len::px(52.0)).shrink(0.0).hit().padding(12.0).align_items(AlignItems::Center).color([0.35, 0.28, 0.46, 1.0]))
        .node(NodeSpec::text(35, 12, "Option B", 15.0).text_color(label))
        .node(
            NodeSpec::text(36, 6, "Shaped on the worker, wrapped in the layout pass. Drag the divider and this paragraph re-wraps live.", 14.0)
                .text_color([0.75, 0.8, 0.9, 1.0])
                .wrap_text()
                .shrink(0.0),
        )
        .node(
            NodeSpec::text(38, 6, "Hello שלום עולם مرحبا 你好", 15.0)
                .text_color([0.95, 0.85, 0.6, 1.0])
                .shrink(0.0),
        )
        .node(NodeSpec::new(13, 6).grow(1.0).basis(Len::px(0.0)).row().wrap().gap(8.0).freeze(Freeze::Sizes).color([0.13, 0.16, 0.2, 1.0]))
        .node(NodeSpec::new(14, 13).height(Len::px(90.0)).min_width(Len::px(140.0)).max_width(Len::px(240.0)).grow(1.0).basis(Len::px(160.0)).column().padding(8.0).color([0.35, 0.2, 0.22, 1.0]).radius(12.0).border(2.0, [0.8, 0.42, 0.42, 1.0]))
        .node(NodeSpec::new(41, 14).grow(1.0).basis(Len::px(0.0)).row().gap(6.0).color([0.52, 0.25, 0.28, 1.0]).radius(5.0))
        .node(NodeSpec::new(42, 41).grow(1.0).color([0.9, 0.48, 0.42, 1.0]).radius(4.0))
        .node(NodeSpec::new(43, 41).grow(1.0).color([0.72, 0.32, 0.34, 1.0]).radius(4.0))
        .node(NodeSpec::new(15, 13).height(Len::px(90.0)).min_width(Len::px(140.0)).max_width(Len::px(240.0)).grow(1.0).basis(Len::px(160.0)).column().padding(8.0).color([0.2, 0.32, 0.35, 1.0]).radius(12.0).border(2.0, [0.36, 0.75, 0.72, 1.0]))
        .node(NodeSpec::new(44, 15).grow(1.0).basis(Len::px(0.0)).row().gap(6.0).color([0.2, 0.43, 0.44, 1.0]).radius(5.0))
        .node(NodeSpec::new(45, 44).grow(1.0).color([0.3, 0.72, 0.68, 1.0]).radius(4.0))
        .node(NodeSpec::new(46, 44).grow(1.0).color([0.24, 0.54, 0.58, 1.0]).radius(4.0))
        .node(NodeSpec::new(16, 13).height(Len::px(90.0)).min_width(Len::px(140.0)).max_width(Len::px(240.0)).grow(1.0).basis(Len::px(160.0)).column().padding(8.0).color([0.34, 0.3, 0.18, 1.0]).radius(12.0).border(2.0, [0.78, 0.68, 0.34, 1.0]))
        .node(NodeSpec::new(47, 16).grow(1.0).basis(Len::px(0.0)).row().gap(6.0).color([0.48, 0.4, 0.2, 1.0]).radius(5.0))
        .node(NodeSpec::new(48, 47).grow(1.0).color([0.82, 0.68, 0.34, 1.0]).radius(4.0))
        .node(NodeSpec::new(49, 47).grow(1.0).color([0.66, 0.52, 0.25, 1.0]).radius(4.0))
        .node(NodeSpec::new(17, 13).height(Len::px(90.0)).min_width(Len::px(140.0)).max_width(Len::px(240.0)).grow(1.0).basis(Len::px(160.0)).column().padding(8.0).color([0.25, 0.23, 0.36, 1.0]).radius(12.0).border(2.0, [0.58, 0.5, 0.82, 1.0]))
        .node(NodeSpec::new(50, 17).grow(1.0).basis(Len::px(0.0)).row().gap(6.0).color([0.36, 0.32, 0.5, 1.0]).radius(5.0))
        .node(NodeSpec::new(51, 50).grow(1.0).color([0.66, 0.56, 0.86, 1.0]).radius(4.0))
        .node(NodeSpec::new(52, 50).grow(1.0).color([0.48, 0.4, 0.7, 1.0]).radius(4.0))
        .node(NodeSpec::new(18, 6).height(Len::px(44.0)).shrink(0.0).row().color([0.16, 0.18, 0.24, 1.0]))
        .node(NodeSpec::new(20, 18).width(Len::px(slider_width)).shrink(0.0).hit().color([0.3, 0.62, 0.8 + (tick % 2) as f32 * 0.05, 1.0]))
        .node(NodeSpec::new(19, 18).grow(1.0).basis(Len::px(0.0)).color([0.24, 0.26, 0.32, 1.0]))
        .behavior(split).behavior(slider)
        .var(1, selected as f32)
        .bind(7, Bind::Fill, 1, Cmp::Eq, 100.0, on_a, idle)
        .bind(8, Bind::Fill, 1, Cmp::Eq, 101.0, on_b, idle)
        .behavior(select_a).behavior(select_b).behavior(menu_click)
        .behavior(option_a).behavior(option_b);
    scene.finish().expect("valid divider scene")
}

fn attach(path: &Path) -> io::Result<(UnixStream, Shm, Hello)> {
    let stream = UnixStream::connect(path)?;
    info!("connected to {}", path.display());
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    let (hello, fd) = proto::recv_hello(&stream)?;
    info!(
        "hello from renderd: protocol version {}, session {}, region {} bytes",
        hello.version, hello.session_id, hello.region_size
    );
    if hello.version != proto::VERSION {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            format!("protocol version mismatch: renderd {} vs app {}", hello.version, proto::VERSION),
        ));
    }
    let shm = Shm::from_fd(fd)?;
    stream.set_read_timeout(None)?;
    stream.set_nonblocking(true)?;
    info!("shared memory mapped, attached");
    Ok((stream, shm, hello))
}

fn run_session(mut stream: UnixStream, shm: Shm, hello: Hello, args: &Args) {
    let period = Duration::from_secs_f64(1.0 / args.hz);
    let mut next = Instant::now();
    let mut tick = 0u64;
    let mut last_win = (0u32, 0u32);
    let mut last_end_seq = 0u64;
    let mut sidebar_width = 210.0f32;
    let mut slider_width = 110.0f32;
    let mut menu_open = false;
    let mut selected = 0u32;
    let mut buf = [0u8; 64];

    info!("session {}: publishing a layout every {:?}", hello.session_id, period);
    loop {
        // Liveness: the socket is otherwise silent, so EOF means renderd is gone.
        match stream.read(&mut buf) {
            Ok(0) => {
                warn!("renderd closed the connection");
                return;
            }
            Ok(n) => debug!("ignoring {n} unexpected bytes from renderd"),
            Err(e) if e.kind() == ErrorKind::WouldBlock => {}
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => {
                warn!("socket error: {e}");
                return;
            }
        }

        for event in shm.behavior_ended_since(last_end_seq) {
            if event.seq > last_end_seq {
                last_end_seq = event.seq;
                let values = &event.values[..(event.n_values as usize).min(event.values.len())];
                info!("behavior {} ended at seq {} with {} final value(s): {:?}", event.id, event.seq, values.len(), values);
                for value in values {
                    if value.node == 4 && value.prop == Prop::Width as u8 && value.value.is_finite() {
                        sidebar_width = value.value.clamp(130.0, 360.0);
                    }
                    if value.node == 20 && value.prop == Prop::Width as u8 && value.value.is_finite() {
                        slider_width = value.value.clamp(24.0, 220.0);
                    }
                }
                match event.id {
                    100 | 101 => selected = event.id,
                    102 => menu_open = !menu_open,
                    103 => { selected = 100; menu_open = false; }
                    104 => { selected = 101; menu_open = false; }
                    _ => {}
                }
            }
        }

        if args.stall && tick % 5 == 4 {
            warn!("tick {tick}: simulating a stalled app (sleeping 2 s); renderd should keep animating");
            thread::sleep(Duration::from_secs(2));
        }

        let dropped = shm.header().dropped_frames.load(Ordering::Relaxed) as u64;
        let fps = shm.header().fps_milli.load(Ordering::Relaxed) as f32 / 1000.0;
        let scene = build_scene(tick, last_end_seq, sidebar_width, slider_width, menu_open, selected, dropped, fps);

        let t0 = Instant::now();
        let generation = shm.commit_snapshot(&scene);
        let write_us = t0.elapsed().as_micros();

        let (w, h) = shm.window();
        let (mx, my, buttons) = shm.mouse();
        let frames = shm.header().frames_presented.load(Ordering::Relaxed);
        info!(
            "tick={tick} committed scene gen={} nodes={} write={write_us}us | renderd says: window={w}x{h} mouse=({mx:.0},{my:.0}) buttons={buttons:#05b} frames_presented={frames}",
            generation, scene.n_nodes
        );
        if (w, h) != last_win {
            info!("renderd window size is now {w}x{h} logical px (was {}x{})", last_win.0, last_win.1);
            last_win = (w, h);
        }

        tick += 1;
        next += period;
        let now = Instant::now();
        if next > now {
            thread::sleep(next - now);
        } else {
            warn!("tick overran its period by {:?}; resynchronising", now - next);
            next = now;
        }
    }
}

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn,app=debug,proto=debug"))
        .format_timestamp_micros()
        .init();

    let args = parse_args();
    let path = proto::socket_path();
    info!("app starting, pid {}, hz={}, stall={}, socket={}", std::process::id(), args.hz, args.stall, path.display());

    let mut announced = false;
    loop {
        match attach(&path) {
            Ok((stream, shm, hello)) => {
                announced = false;
                run_session(stream, shm, hello, &args);
                info!("session ended; will try to re-attach");
            }
            Err(e) => {
                if !announced {
                    warn!("cannot attach to renderd at {}: {e} (retrying every 500 ms)", path.display());
                    announced = true;
                } else {
                    debug!("attach attempt failed: {e}");
                }
                thread::sleep(Duration::from_millis(500));
            }
        }
    }
}
