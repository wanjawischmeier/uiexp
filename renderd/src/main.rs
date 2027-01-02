mod app;
mod desk;
mod frame;
mod gfx;
mod input;
mod ipc;
mod layout;
mod memory;
mod platform;
mod scene;
mod text;
mod window;
mod worker;

use platform::{elevate, rt};
use log::{error, info};
use std::sync::mpsc;
use winit::event_loop::{ControlFlow, EventLoop};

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
        libc::signal(libc::SIGINT, app::on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGTERM, app::on_signal as *const () as libc::sighandler_t);
    }

    let (tx, rx) = mpsc::channel();
    let full = match ipc::start(tx) {
        Ok(full) => full,
        Err(e) => {
            error!("cannot start IPC: {e}");
            std::process::exit(1);
        }
    };

    let el = EventLoop::new().expect("cannot create event loop");
    el.set_control_flow(ControlFlow::Wait); // redraws are driven by request_redraw (frame-paced)
    let mut app = app::App::new(rx, full);
    if let Err(e) = el.run_app(&mut app) {
        error!("event loop error: {e}");
    }

    ipc::cleanup();
    info!("renderd exiting after {} frames", app.total_frames);
}
