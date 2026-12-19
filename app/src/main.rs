//! Demo client for renderd: attaches over the UNIX socket, maps shared memory, and publishes
//! a flexbox divider scene with a recorded drag behavior.
//!
//! usage: app [--hz N] [--stall]
//!   --hz N    ticks (layout updates) per second, default 1
//!   --stall   every 5th tick, block for 2 s before committing, to show that renderd keeps
//!             animating at full frame rate while the app is stuck

use log::{debug, info, warn};
use proto::{Hello, Shm};
use sdk::{on_drag, Freeze, Len, NodeSpec, Prop, RectField, SceneBuilder, NO_NODE};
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

fn build_scene(tick: u64, ack: u64, left_width: f32) -> Box<proto::scene::SceneSnapshot> {
    let behavior = on_drag(1, 4).lease(2).record(|g| {
        let w = (g.start(3, Prop::Width) + g.pointer_dx())
            .clamp(120.0, g.read(2, RectField::W) - 128.0).snap(8.0);
        g.set(3, Prop::Width, w);
    }).unwrap();
    let mut scene = SceneBuilder::new();
    scene.ack(ack)
        .node(NodeSpec::new(1, NO_NODE).size(Len::px(800.0), Len::px(600.0)).color([0.12, 0.12, 0.18, 1.0]))
        .node(NodeSpec::new(2, 1).size(Len::px(800.0), Len::px(600.0)).row())
        .node(NodeSpec::new(3, 2).width(Len::px(left_width)).shrink(0.0).color([0.18, 0.22, 0.36, 1.0]))
        .node(NodeSpec::new(4, 2).width(Len::px(8.0)).shrink(0.0).hit().color([0.8, 0.65, 0.2, 1.0]))
        .node(NodeSpec::new(5, 2).grow(1.0).basis(Len::px(0.0)).min_width(Len::px(120.0)).freeze(Freeze::Sizes).color([0.15, 0.3 + (tick % 3) as f32 * 0.05, 0.22, 1.0]))
        .behavior(behavior);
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
    let mut left_width = 300.0f32;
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
                    if value.node == 3 && value.prop == Prop::Width as u8 && value.value.is_finite() {
                        left_width = value.value.clamp(120.0, 672.0);
                    }
                }
            }
        }

        if args.stall && tick % 5 == 4 {
            warn!("tick {tick}: simulating a stalled app (sleeping 2 s); renderd should keep animating");
            thread::sleep(Duration::from_secs(2));
        }

        let scene = build_scene(tick, last_end_seq, left_width);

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
