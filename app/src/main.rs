//! Demo client for renderd: attaches over the UNIX socket, maps the shared memory, and
//! publishes a fixed-coordinate layout that changes on every tick.
//!
//! usage: app [--hz N] [--stall]
//!   --hz N    ticks (layout updates) per second, default 1
//!   --stall   every 5th tick, block for 2 s before committing, to show that renderd keeps
//!             animating at full frame rate while the app is stuck

use log::{debug, info, warn};
use proto::{Hello, Rect, Shm};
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

fn rgb(hex: u32) -> [f32; 4] {
    [
        ((hex >> 16) & 0xff) as f32 / 255.0,
        ((hex >> 8) & 0xff) as f32 / 255.0,
        (hex & 0xff) as f32 / 255.0,
        1.0,
    ]
}

fn rect(x: f32, y: f32, w: f32, h: f32, hex: u32) -> Rect {
    Rect { x, y, w, h, color: rgb(hex) }
}

/// Fixed-coordinate layout for an 800x600 logical canvas. Everything that moves is a pure
/// function of `tick`, so a stuck picture on screen means renderd did not see the update.
fn build_layout(tick: u64, out: &mut Vec<Rect>) {
    const ACCENTS: [u32; 6] = [0xf38ba8, 0xfab387, 0xf9e2af, 0xa6e3a1, 0x89b4fa, 0xcba6f7];

    out.push(rect(0.0, 0.0, 800.0, 600.0, 0x1e1e2e)); // background
    out.push(rect(0.0, 0.0, 800.0, 40.0, 0x313244)); // title bar
    out.push(rect(12.0, 12.0, 16.0, 16.0, ACCENTS[(tick % 6) as usize])); // colour-cycling badge
    out.push(rect(0.0, 40.0, 160.0, 560.0, 0x181825)); // sidebar

    // sidebar items: the highlighted one moves down the list each tick
    for i in 0..6u64 {
        let selected = tick % 6 == i;
        out.push(rect(12.0, 56.0 + i as f32 * 44.0, 136.0, 32.0, if selected { 0x89b4fa } else { 0x313244 }));
    }

    // top card: progress bar that grows and wraps every 11 ticks
    out.push(rect(180.0, 60.0, 600.0, 260.0, 0x313244));
    out.push(rect(200.0, 100.0, 560.0, 16.0, 0x45475a));
    let frac = (tick % 11) as f32 / 10.0;
    out.push(rect(200.0, 100.0, 560.0 * frac, 16.0, 0xa6e3a1));

    // the tick counter in binary, MSB on the left (8 bits)
    for bit in 0..8u64 {
        let lit = (tick >> (7 - bit)) & 1 == 1;
        out.push(rect(200.0 + bit as f32 * 70.0, 160.0, 56.0, 56.0, if lit { 0xf9e2af } else { 0x45475a }));
    }

    // bottom card: a ball bouncing left-right
    out.push(rect(180.0, 340.0, 600.0, 220.0, 0x313244));
    let range = 540.0f32;
    let pos = (tick as f32 * 45.0) % (2.0 * range);
    let x = if pos < range { pos } else { 2.0 * range - pos };
    out.push(rect(200.0 + x, 430.0, 30.0, 30.0, 0xf38ba8));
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
    let mut rects: Vec<Rect> = Vec::with_capacity(64);
    let mut last_win = (0u32, 0u32);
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

        if args.stall && tick % 5 == 4 {
            warn!("tick {tick}: simulating a stalled app (sleeping 2 s); renderd should keep animating");
            thread::sleep(Duration::from_secs(2));
        }

        rects.clear();
        build_layout(tick, &mut rects);

        let t0 = Instant::now();
        let info = shm.commit(&rects);
        let write_us = t0.elapsed().as_micros();
        if info.truncated {
            warn!("layout truncated to {} rects", info.rects);
        }

        let (w, h) = shm.window();
        let (mx, my, buttons) = shm.mouse();
        let frames = shm.header().frames_presented.load(Ordering::Relaxed);
        info!(
            "tick={tick} committed gen={} rects={} write={write_us}us | renderd says: window={w}x{h} mouse=({mx:.0},{my:.0}) buttons={buttons:#05b} frames_presented={frames}",
            info.generation, info.rects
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
