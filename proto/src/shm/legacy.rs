//! Legacy flat-rect path. Deleted once `Rect` moves to renderd.

use super::{ReadOutcome, Shm, HEADER_SIZE};
use crate::{now_ns, MAX_READ_TRIES, MAX_RECTS};
use bytemuck::{Pod, Zeroable};
use std::{
    mem::size_of,
    ptr,
    sync::atomic::{fence, Ordering},
};

/// A filled rectangle in logical pixels, colour is non-premultiplied sRGB-as-authored RGBA.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub color: [f32; 4],
    pub radius: f32,
    pub border_width: f32,
    pub border_color: [f32; 4],
}

const _: () = assert!(size_of::<Rect>() == 56);

/// Local (non-shared) copy of a scene snapshot.
pub struct Scene {
    pub generation: u64,
    pub commit_ns: u64,
    pub rects: Vec<Rect>,
}

impl Scene {
    pub fn new() -> Self {
        Scene { generation: 0, commit_ns: 0, rects: Vec::with_capacity(MAX_RECTS) }
    }
}

impl Default for Scene {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, Copy)]
pub struct CommitInfo {
    pub generation: u64,
    pub rects: usize,
    pub truncated: bool,
}

impl Shm {
    fn rects_ptr(&self) -> *mut Rect {
        unsafe { self.base.add(HEADER_SIZE) as *mut Rect }
    }

    // ---- client -> renderd ----

    /// Publish a new scene. Wait-free; single writer only.
    ///
    /// Seqlock: seq is odd while writing. Payload accesses are volatile because another
    /// process reads them concurrently; a torn read is detected and discarded by the reader.
    pub fn commit(&self, rects: &[Rect]) -> CommitInfo {
        let h = self.header();
        let n = rects.len().min(MAX_RECTS);
        let seq = h.seq.load(Ordering::Relaxed) & !1;

        h.seq.store(seq.wrapping_add(1), Ordering::Relaxed);
        fence(Ordering::Release);

        let dst = self.rects_ptr();
        for (i, r) in rects[..n].iter().enumerate() {
            unsafe { ptr::write_volatile(dst.add(i), *r) };
        }
        h.rect_count.store(n as u32, Ordering::Relaxed);
        let generation = h.generation.load(Ordering::Relaxed) + 1;
        h.generation.store(generation, Ordering::Relaxed);
        h.commit_ns.store(now_ns(), Ordering::Relaxed);

        h.seq.store(seq.wrapping_add(2), Ordering::Release);
        CommitInfo { generation, rects: n, truncated: rects.len() > n }
    }

    /// renderd side: copy the latest consistent scene into `out`, if newer than `last_gen`.
    /// Never blocks; gives up after `MAX_READ_TRIES` attempts. Returns (outcome, retries).
    pub fn read_scene(&self, last_gen: u64, out: &mut Scene) -> (ReadOutcome, u32) {
        let h = self.header();
        let mut retries = 0;
        for _ in 0..MAX_READ_TRIES {
            let s1 = h.seq.load(Ordering::Acquire);
            if s1 & 1 == 1 {
                retries += 1;
                std::hint::spin_loop();
                continue;
            }
            let generation = h.generation.load(Ordering::Relaxed);
            if generation == last_gen {
                return (ReadOutcome::Unchanged, retries);
            }
            let n = (h.rect_count.load(Ordering::Relaxed) as usize).min(MAX_RECTS);
            let commit_ns = h.commit_ns.load(Ordering::Relaxed);

            out.rects.clear();
            let src = self.rects_ptr() as *const Rect;
            for i in 0..n {
                out.rects.push(unsafe { ptr::read_volatile(src.add(i)) });
            }

            fence(Ordering::Acquire);
            let s2 = h.seq.load(Ordering::Relaxed);
            if s1 == s2 {
                out.generation = generation;
                out.commit_ns = commit_ns;
                return (ReadOutcome::Updated, retries);
            }
            retries += 1;
        }
        (ReadOutcome::Torn, retries)
    }
}
