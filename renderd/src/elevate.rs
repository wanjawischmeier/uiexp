//! Least-privilege realtime setup.
//!
//! renderd itself never runs as root (root has no access to your Wayland session, which is
//! what pushed it onto llvmpipe before). Instead, at startup renderd re-launches *its own
//! binary* in a tiny helper mode via `pkexec` (graphical polkit dialog, or a text prompt if
//! there is no agent) or `sudo`. The helper does exactly one thing: it raises RLIMIT_RTPRIO
//! and RLIMIT_MEMLOCK of the renderd process with prlimit(2) and exits. renderd then calls
//! sched_setscheduler() and mlockall() on itself, as a normal user, which is allowed once
//! those limits are high enough (see rt.rs).
//!
//! The helper refuses to touch any process that does not belong to the user who invoked it.

use log::{debug, info, warn};
use std::{io, os::unix::fs::MetadataExt, path::Path, process::Command};

pub const HELPER_FLAG: &str = "--rt-helper";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// pkexec first, sudo as fallback (unless the pkexec dialog was dismissed).
    Auto,
    Pkexec,
    Sudo,
    /// Never ask for privileges; use whatever limits the process already has.
    None,
}

impl Method {
    pub fn parse(s: &str) -> Option<Method> {
        match s {
            "auto" => Some(Method::Auto),
            "pkexec" => Some(Method::Pkexec),
            "sudo" => Some(Method::Sudo),
            "none" => Some(Method::None),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------------------
// Client side (runs inside the unprivileged renderd)
// ---------------------------------------------------------------------------------------

macro_rules! get_limit {
    ($res:expr) => {{
        let mut rl = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        unsafe { libc::getrlimit($res, &mut rl) };
        rl
    }};
}

fn limits_sufficient(cfg: &crate::rt::RtConfig) -> bool {
    let rtprio = get_limit!(libc::RLIMIT_RTPRIO);
    let memlock = get_limit!(libc::RLIMIT_MEMLOCK);
    let rt_ok = !cfg.fifo || rtprio.rlim_cur == libc::RLIM_INFINITY || rtprio.rlim_cur >= cfg.prio as libc::rlim_t;
    let mem_ok = !cfg.mlock || memlock.rlim_cur == libc::RLIM_INFINITY;
    rt_ok && mem_ok
}

/// Ask for the privileges needed by `rt::apply`. Blocks until the dialog/prompt is answered.
/// Failure is not fatal: renderd just continues without realtime scheduling.
pub fn request_limits(method: Method, cfg: &crate::rt::RtConfig) {
    if !cfg.fifo && !cfg.mlock {
        debug!("elevate: realtime features disabled, nothing to request");
        return;
    }
    if method == Method::None {
        info!("elevate: disabled (--elevate none), using the limits we already have");
        return;
    }
    if unsafe { libc::geteuid() } == 0 {
        warn!("elevate: running as root. This is not recommended: root has no access to your Wayland session, so the GPU path may break. Run renderd as your normal user.");
        return;
    }
    if limits_sufficient(cfg) {
        info!("elevate: RLIMIT_RTPRIO/RLIMIT_MEMLOCK already sufficient, no privilege request needed");
        return;
    }

    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            warn!("elevate: cannot determine own executable path: {e}; skipping");
            return;
        }
    };
    let pid = std::process::id();
    let prio = if cfg.fifo { cfg.prio } else { 0 };

    let order: Vec<Method> = match method {
        Method::Auto => vec![Method::Pkexec, Method::Sudo],
        m => vec![m],
    };

    for m in order {
        let prog = if m == Method::Pkexec { "pkexec" } else { "sudo" };
        info!("elevate: asking for privileges via {prog} (needed once per start; renderd waits for the answer)");
        match run_helper_via(m, &exe, pid, prio, cfg.mlock) {
            Ok(st) if st.success() => {
                info!("elevate: helper finished successfully, limits raised for pid {pid}");
                return;
            }
            Ok(st) if m == Method::Pkexec && st.code() == Some(126) => {
                warn!("elevate: authentication dialog dismissed; continuing without realtime privileges");
                return;
            }
            Ok(st) if m == Method::Pkexec && st.code() == Some(127) => {
                warn!("elevate: pkexec: not authorized, or no authentication agent available ({st})");
            }
            Ok(st) => warn!("elevate: {prog} helper failed: {st}"),
            Err(e) if e.kind() == io::ErrorKind::NotFound => debug!("elevate: {prog} is not installed"),
            Err(e) => warn!("elevate: could not start {prog}: {e}"),
        }
    }
    warn!("elevate: no privileges granted; continuing without them (SCHED_FIFO / mlockall will probably fail)");
}

fn run_helper_via(
    m: Method,
    exe: &Path,
    pid: u32,
    prio: i32,
    mlock: bool,
) -> io::Result<std::process::ExitStatus> {
    let mut cmd;
    if m == Method::Pkexec {
        cmd = Command::new("pkexec");
    } else {
        cmd = Command::new("sudo");
        cmd.args(["-p", "[renderd] password for %p to enable realtime scheduling: ", "--"]);
    }
    cmd.arg(exe).arg(HELPER_FLAG).arg(pid.to_string()).arg(prio.to_string()).arg(if mlock { "1" } else { "0" });
    cmd.status()
}

// ---------------------------------------------------------------------------------------
// Helper side (runs as root, as `renderd --rt-helper <pid> <prio|0> <mlock 0|1>`)
// ---------------------------------------------------------------------------------------

/// Call first thing in `main`. Returns Some(exit_code) if this invocation was the helper.
pub fn maybe_run_helper() -> Option<i32> {
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() != Some(HELPER_FLAG) {
        return None;
    }
    let rest: Vec<String> = args.collect();
    Some(run_helper(&rest))
}

macro_rules! raise_limit {
    ($pid:expr, $res:expr, $name:literal, $want:expr) => {{
        let mut old = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        if unsafe { libc::prlimit($pid, $res, std::ptr::null(), &mut old) } != 0 {
            eprintln!("rt-helper: reading RLIMIT_{} of pid {} failed: {}", $name, $pid, io::Error::last_os_error());
            false
        } else {
            let cur = old.rlim_cur.max($want);
            let new = libc::rlimit { rlim_cur: cur, rlim_max: old.rlim_max.max(cur) };
            if unsafe { libc::prlimit($pid, $res, &new, std::ptr::null_mut()) } == 0 {
                eprintln!("rt-helper: RLIMIT_{} of pid {} raised", $name, $pid);
                true
            } else {
                eprintln!("rt-helper: raising RLIMIT_{} of pid {} failed: {}", $name, $pid, io::Error::last_os_error());
                false
            }
        }
    }};
}

fn run_helper(args: &[String]) -> i32 {
    let parsed = (
        args.first().and_then(|s| s.parse::<i32>().ok()),
        args.get(1).and_then(|s| s.parse::<u64>().ok()),
        args.get(2).map(|s| s == "1"),
    );
    let (Some(pid), Some(prio), Some(mlock)) = parsed else {
        eprintln!("rt-helper: usage: {HELPER_FLAG} <pid> <prio 0..=99> <mlock 0|1>");
        return 2;
    };
    if pid <= 1 || prio > 99 {
        eprintln!("rt-helper: invalid arguments (pid {pid}, prio {prio})");
        return 2;
    }
    if unsafe { libc::geteuid() } != 0 {
        eprintln!("rt-helper: must be run as root (via pkexec or sudo)");
        return 2;
    }

    // Only ever touch processes of the user who invoked us.
    let invoker = std::env::var("PKEXEC_UID")
        .or_else(|_| std::env::var("SUDO_UID"))
        .ok()
        .and_then(|s| s.parse::<u32>().ok());
    let Some(invoker) = invoker else {
        eprintln!("rt-helper: cannot determine the invoking user (PKEXEC_UID / SUDO_UID not set); refusing");
        return 3;
    };
    match std::fs::metadata(format!("/proc/{pid}")) {
        Ok(m) if m.uid() == invoker => {}
        Ok(m) => {
            eprintln!("rt-helper: pid {pid} belongs to uid {}, not to the invoking uid {invoker}; refusing", m.uid());
            return 3;
        }
        Err(e) => {
            eprintln!("rt-helper: pid {pid} not accessible: {e}");
            return 3;
        }
    }

    let mut ok = true;
    if prio > 0 {
        ok &= raise_limit!(pid, libc::RLIMIT_RTPRIO, "RTPRIO", prio as libc::rlim_t);
    }
    if mlock {
        ok &= raise_limit!(pid, libc::RLIMIT_MEMLOCK, "MEMLOCK", libc::RLIM_INFINITY);
    }
    if ok {
        0
    } else {
        4
    }
}