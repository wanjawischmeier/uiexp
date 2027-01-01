//! Realtime setup: lock memory and switch the calling thread to SCHED_FIFO.
//!
//! Called from the main thread, which is also the render thread (winit's event loop).
//! SCHED_RESET_ON_FORK makes every thread spawned later (driver helper threads, the IPC
//! threads) fall back to SCHED_OTHER, so only the render thread runs at realtime priority.

use log::{debug, error, info, warn};
use std::fs;

pub struct RtConfig {
    pub fifo: bool,
    pub mlock: bool,
    pub prio: i32,
}

macro_rules! getrl {
    ($res:expr) => {{
        let mut rl = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        let rc = unsafe { libc::getrlimit($res, &mut rl) };
        if rc != 0 {
            warn!("getrlimit failed: {}", std::io::Error::last_os_error());
        }
        rl
    }};
}

fn fmt_limit(v: libc::rlim_t) -> String {
    if v == libc::RLIM_INFINITY {
        "unlimited".to_string()
    } else {
        v.to_string()
    }
}

pub fn apply(cfg: &RtConfig) {
    let rtprio = getrl!(libc::RLIMIT_RTPRIO);
    let memlock = getrl!(libc::RLIMIT_MEMLOCK);
    info!(
        "rt: RLIMIT_RTPRIO soft={} hard={} | RLIMIT_MEMLOCK soft={} hard={}",
        fmt_limit(rtprio.rlim_cur),
        fmt_limit(rtprio.rlim_max),
        fmt_limit(memlock.rlim_cur),
        fmt_limit(memlock.rlim_max)
    );

    if cfg.mlock {
        apply_mlock(&memlock);
    } else {
        info!("rt: mlockall disabled (--no-mlock)");
    }

    if cfg.fifo {
        apply_fifo(cfg.prio, &rtprio);
    } else {
        info!("rt: SCHED_FIFO disabled (--no-fifo)");
    }

    report();
}

fn apply_mlock(memlock: &libc::rlimit) {
    // With MCL_FUTURE and a finite limit, *later* mmap calls (GPU driver, shader caches) start
    // failing with ENOMEM at some point, which shows up as baffling crashes. Only lock when
    // the limit is unlimited.
    if memlock.rlim_cur != libc::RLIM_INFINITY {
        warn!(
            "rt: skipping mlockall: RLIMIT_MEMLOCK soft limit is {} (not unlimited). \
             MCL_FUTURE under a finite limit would make later allocations fail. \
             Raise it first, e.g. `sudo prlimit --pid $$ --memlock=unlimited:unlimited` in this shell.",
            fmt_limit(memlock.rlim_cur)
        );
        return;
    }
    let rc = unsafe { libc::mlockall(libc::MCL_CURRENT | libc::MCL_FUTURE) };
    if rc == 0 {
        info!("rt: mlockall(MCL_CURRENT|MCL_FUTURE) ok");
    } else {
        error!("rt: mlockall failed: {}", std::io::Error::last_os_error());
    }
}

fn apply_fifo(prio: i32, rtprio: &libc::rlimit) {
    let max = unsafe { libc::sched_get_priority_max(libc::SCHED_FIFO) };
    let min = unsafe { libc::sched_get_priority_min(libc::SCHED_FIFO) };
    debug!("rt: kernel SCHED_FIFO priority range {min}..={max}");

    if rtprio.rlim_cur != libc::RLIM_INFINITY && (rtprio.rlim_cur as i64) < prio as i64 {
        warn!(
            "rt: RLIMIT_RTPRIO soft limit ({}) is below the requested priority ({}); \
             this will most likely fail with EPERM. \
             Try `sudo prlimit --pid $$ --rtprio={}:{}` in this shell first.",
            fmt_limit(rtprio.rlim_cur),
            prio,
            prio,
            prio
        );
    }

    let param = libc::sched_param { sched_priority: prio };
    let policy = libc::SCHED_FIFO | libc::SCHED_RESET_ON_FORK;
    let rc = unsafe { libc::sched_setscheduler(0, policy, &param) };
    if rc == 0 {
        info!("rt: SCHED_FIFO priority {prio} (reset-on-fork) set for the render thread");
    } else {
        let err = std::io::Error::last_os_error();
        error!("rt: sched_setscheduler(SCHED_FIFO, {prio}) failed: {err} (continuing as normal priority)");
    }
}

fn policy_name(policy: i32) -> &'static str {
    match policy & !libc::SCHED_RESET_ON_FORK {
        libc::SCHED_OTHER => "SCHED_OTHER",
        libc::SCHED_FIFO => "SCHED_FIFO",
        libc::SCHED_RR => "SCHED_RR",
        libc::SCHED_BATCH => "SCHED_BATCH",
        libc::SCHED_IDLE => "SCHED_IDLE",
        _ => "unknown",
    }
}

/// Log what actually took effect (not what we asked for).
fn report() {
    let policy = unsafe { libc::sched_getscheduler(0) };
    let mut param = libc::sched_param { sched_priority: 0 };
    unsafe { libc::sched_getparam(0, &mut param) };
    info!(
        "rt: effective scheduling: {} prio={} reset_on_fork={}",
        policy_name(policy),
        param.sched_priority,
        policy & libc::SCHED_RESET_ON_FORK != 0
    );

    log_memory("at startup");
}

/// Log how much memory renderd has resident and locked. Reads /proc, so not for the render
/// thread while it draws.
pub fn log_memory(when: &str) {
    let Ok(status) = fs::read_to_string("/proc/self/status") else { return };
    let kb = |name: &str| {
        let line = status.lines().find_map(|l| l.strip_prefix(name))?;
        line.trim_start_matches(':').split_whitespace().next()?.parse::<u64>().ok()
    };
    info!("memory {when}: VmRSS={} kB VmLck={} kB", kb("VmRSS").unwrap_or(0), kb("VmLck").unwrap_or(0));
}
