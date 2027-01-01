//! Per-second statistics, reset after each report.

use super::ladder::Rung;
use proto::program::NodeId;
use std::time::Duration;

pub const RUNGS: [&str; 5] = ["final", "previous", "skeleton", "clip_old", "blank"]; // as `Rung`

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
    pub updates: u32,
    pub missed_deadlines: u32,
    pub jobs: u32,
    pub latency_sum_us: u64,
    pub latency_max_us: u64,
    pub rungs: Vec<(NodeId, [u32; RUNGS.len()])>, // frames shown on each rung, per region
}

impl Stats {
    pub fn job(&mut self, latency: Duration) {
        let us = latency.as_micros() as u64;
        self.jobs += 1;
        self.latency_sum_us += us;
        self.latency_max_us = self.latency_max_us.max(us);
    }

    /// One frame of a region on this rung.
    pub fn rung(&mut self, region: NodeId, rung: Rung) {
        let i = self.rungs.iter().position(|r| r.0 == region).unwrap_or_else(|| {
            self.rungs.push((region, [0; RUNGS.len()]));
            self.rungs.len() - 1
        });
        self.rungs[i].1[rung as usize] += 1;
    }
}
