//! Per-second statistics, reset after each report.

use super::ladder::Rung;
use proto::program::NodeId;
use std::time::Duration;

pub const RUNGS: [&str; 5] = ["final", "previous", "skeleton", "clip_old", "blank"]; // as `Rung`

/// Microseconds of something that does not happen in every frame.
#[derive(Default)]
pub struct Series {
    count: u32,
    sum: u64,
    max: u64,
}

impl Series {
    pub fn add(&mut self, us: u64) {
        self.count += 1;
        self.sum += us;
        self.max = self.max.max(us);
    }
}

impl std::fmt::Display for Series {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let avg = self.sum / self.count.max(1) as u64;
        write!(f, "n={} avg={avg} max={}", self.count, self.max)
    }
}

#[derive(Default)]
pub struct Stats {
    pub frames: u32,
    pub slow_frames: u32,
    pub interval_sum_us: u64,
    pub interval_max_us: u64,
    pub work_sum_us: u64,
    pub work_max_us: u64,
    pub acquire_max_us: u64,
    pub present_max_us: u64,
    pub compose: Series, // frames that composed
    pub upload: Series,  // frames that uploaded client content
    pub gpu: Series,     // frames whose GPU time has arrived
    pub atlas_uploads: u32, // pieces
    pub uploaded_sum: u64, // bytes
    pub uploaded_max: u64, // of one frame, as all below
    pub draws_max: u32,
    pub instances_max: u32,
    pub area_max: f32,
    pub updates: u32,
    pub waited: u32, // updates of windows that were put off to the next frame
    pub missed_deadlines: u32,
    pub jobs: u32,
    pub latency_sum_us: u64,
    pub latency_max_us: u64,
    pub rungs: Vec<((u64, NodeId), [u32; RUNGS.len()])>, // updates shown on each rung, per session and region
}

impl Stats {
    pub fn job(&mut self, latency: Duration) {
        let us = latency.as_micros() as u64;
        self.jobs += 1;
        self.latency_sum_us += us;
        self.latency_max_us = self.latency_max_us.max(us);
    }

    /// A window's region was on this rung after an update.
    pub fn rung(&mut self, session: u64, region: NodeId, rung: Rung) {
        let key = (session, region);
        let i = self.rungs.iter().position(|r| r.0 == key).unwrap_or_else(|| {
            self.rungs.push((key, [0; RUNGS.len()]));
            self.rungs.len() - 1
        });
        self.rungs[i].1[rung as usize] += 1;
    }
}
