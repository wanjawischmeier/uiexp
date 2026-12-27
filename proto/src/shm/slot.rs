//! Latest-wins slot (seqlock) carrying the scene snapshot.

use super::Shm;
use crate::{now_ns, scene::SceneSnapshot, SNAP_OFFSET};
use std::{
    ptr,
    sync::atomic::{fence, Ordering},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadOutcome {
    /// Nothing new since `last_gen`.
    Unchanged,
    /// `out` now holds a new consistent snapshot.
    Updated,
    /// Gave up after bounded retries (writer mid-commit or hostile); keep the old scene.
    Torn,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SnapMeta {
    pub generation: u64,
    pub commit_ns: u64,
}

impl Shm {
    fn snap_ptr(&self) -> *mut u64 {
        unsafe { self.base.add(SNAP_OFFSET) as *mut u64 }
    }

    /// App side. Wait-free, single writer. Returns the new generation.
    pub fn commit_snapshot(&self, snap: &SceneSnapshot) -> u64 {
        let h = self.header();
        let seq = h.snap_seq.load(Ordering::Relaxed) & !1;
        h.snap_seq.store(seq.wrapping_add(1), Ordering::Relaxed);
        fence(Ordering::Release);

        let words: &[u64] = bytemuck::cast_slice(bytemuck::bytes_of(snap));
        let dst = self.snap_ptr();
        for (i, w) in words.iter().enumerate() {
            unsafe { ptr::write_volatile(dst.add(i), *w) };
        }
        let generation = h.snap_generation.load(Ordering::Relaxed) + 1;
        h.snap_generation.store(generation, Ordering::Relaxed);
        h.snap_commit_ns.store(now_ns(), Ordering::Relaxed);

        h.snap_seq.store(seq.wrapping_add(2), Ordering::Release);
        generation
    }

    /// Daemon side. Never blocks; gives up after a bounded number of retries.
    pub fn read_snapshot(&self, last_gen: u64, out: &mut SceneSnapshot, meta: &mut SnapMeta) -> (ReadOutcome, u32) {
        let h = self.header();
        let mut retries = 0;
        for _ in 0..crate::MAX_READ_TRIES {
            let s1 = h.snap_seq.load(Ordering::Acquire);
            if s1 & 1 == 1 {
                retries += 1;
                std::hint::spin_loop();
                continue;
            }
            let generation = h.snap_generation.load(Ordering::Relaxed);
            if generation == last_gen {
                return (ReadOutcome::Unchanged, retries);
            }
            let commit_ns = h.snap_commit_ns.load(Ordering::Relaxed);

            let dst: &mut [u64] = bytemuck::cast_slice_mut(bytemuck::bytes_of_mut(out));
            let src = self.snap_ptr() as *const u64;
            for (i, w) in dst.iter_mut().enumerate() {
                *w = unsafe { ptr::read_volatile(src.add(i)) };
            }

            fence(Ordering::Acquire);
            if h.snap_seq.load(Ordering::Relaxed) == s1 {
                meta.generation = generation;
                meta.commit_ns = commit_ns;
                return (ReadOutcome::Updated, retries);
            }
            retries += 1;
        }
        (ReadOutcome::Torn, retries)
    }
}
