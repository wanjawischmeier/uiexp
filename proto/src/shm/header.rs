use crate::{MAGIC, MAX_RECTS, VERSION};
use std::{mem::size_of, sync::atomic::{AtomicU32, AtomicU64}};

#[repr(C)]
pub struct Header {
    pub magic: u32,
    pub version: u32,
    pub max_rects: u32,
    pub _pad0: u32,
    // ---- client -> renderd, guarded by `seq` (seqlock) ----
    pub seq: AtomicU64,
    pub generation: AtomicU64,
    pub commit_ns: AtomicU64, // CLOCK_MONOTONIC at commit time
    pub rect_count: AtomicU32,
    pub _pad1: u32,
    // ---- renderd -> client, plain atomics ----
    pub win_w: AtomicU32, // logical px
    pub win_h: AtomicU32,
    pub mouse_x: AtomicU32, // f32 bits, logical px
    pub mouse_y: AtomicU32,
    pub mouse_buttons: AtomicU32, // bit0 left, bit1 right, bit2 middle
    pub _pad2: u32,
    pub frames_presented: AtomicU64,
    // second seqlock for the scene snapshot (node tree + behaviors)
    pub snap_seq: AtomicU64,
    pub snap_generation: AtomicU64,
    pub snap_commit_ns: AtomicU64,
    pub ended_seq: AtomicU64,
    pub ended_id: AtomicU32,
    pub dropped_frames: AtomicU32,
    pub fps_milli: AtomicU32,
    pub _reserved: u32,
}

impl Header {
    pub(crate) fn new() -> Header {
        Header {
            magic: MAGIC,
            version: VERSION,
            max_rects: MAX_RECTS as u32,
            _pad0: 0,
            seq: AtomicU64::new(0),
            generation: AtomicU64::new(0),
            commit_ns: AtomicU64::new(0),
            rect_count: AtomicU32::new(0),
            _pad1: 0,
            win_w: AtomicU32::new(0),
            win_h: AtomicU32::new(0),
            mouse_x: AtomicU32::new(0),
            mouse_y: AtomicU32::new(0),
            mouse_buttons: AtomicU32::new(0),
            _pad2: 0,
            frames_presented: AtomicU64::new(0),
            snap_seq: AtomicU64::new(0),
            snap_generation: AtomicU64::new(0),
            snap_commit_ns: AtomicU64::new(0),
            ended_seq: AtomicU64::new(0),
            ended_id: AtomicU32::new(0),
            dropped_frames: AtomicU32::new(0),
            fps_milli: AtomicU32::new(0),
            _reserved: 0,
        }
    }
}

const _: () = assert!(size_of::<Header>() == 128);
