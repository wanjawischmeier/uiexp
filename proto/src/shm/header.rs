use crate::{MAGIC, VERSION};
use std::{mem::size_of, sync::atomic::{AtomicU32, AtomicU64}};

/// renderd -> client state, all plain atomics.
#[repr(C)]
pub struct Header {
    pub magic: u32,
    pub version: u32,
    pub win_w: AtomicU32, // logical px
    pub win_h: AtomicU32,
    pub mouse_x: AtomicU32, // f32 bits, logical px
    pub mouse_y: AtomicU32,
    pub mouse_buttons: AtomicU32, // bit0 left, bit1 right, bit2 middle
    pub dropped_frames: AtomicU32,
    pub fps_milli: AtomicU32,
    pub _pad0: u32,
    pub frames_presented: AtomicU64,
    pub ended_seq: AtomicU64,
    pub ended_id: AtomicU32,
    pub _pad1: u32,
}

impl Header {
    pub(crate) fn new() -> Header {
        Header {
            magic: MAGIC,
            version: VERSION,
            win_w: AtomicU32::new(0),
            win_h: AtomicU32::new(0),
            mouse_x: AtomicU32::new(0),
            mouse_y: AtomicU32::new(0),
            mouse_buttons: AtomicU32::new(0),
            dropped_frames: AtomicU32::new(0),
            fps_milli: AtomicU32::new(0),
            _pad0: 0,
            frames_presented: AtomicU64::new(0),
            ended_seq: AtomicU64::new(0),
            ended_id: AtomicU32::new(0),
            _pad1: 0,
        }
    }
}

const _: () = assert!(size_of::<Header>() == 64);
