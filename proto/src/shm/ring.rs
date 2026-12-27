//! Single-producer, single-consumer byte messages in the shared mapping.
use super::{Shm, COMMIT_OFFSET};
use crate::caps::{COMMIT_RING_SLOTS, COMMIT_SLOT_BYTES};
use std::{cell::Cell, marker::PhantomData, mem::size_of, sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering}};

#[repr(C, align(64))]
struct Control {
    written: AtomicU64,
    _pad: [u8; 56],
    read: AtomicU64,
    _pad2: [u8; 56],
}

const SLOT_STRIDE: usize = 64 + COMMIT_SLOT_BYTES;
pub(super) const RING_BYTES: usize = size_of::<Control>() + COMMIT_RING_SLOTS * SLOT_STRIDE;
const _: () = assert!(COMMIT_SLOT_BYTES % 64 == 0);

pub(super) unsafe fn initialize(base: *mut u8) {
    std::ptr::write(base.cast::<Control>(), Control {
        written: AtomicU64::new(0), _pad: [0; 56],
        read: AtomicU64::new(0), _pad2: [0; 56],
    });
    for i in 0..COMMIT_RING_SLOTS {
        std::ptr::write(base.add(size_of::<Control>() + i * SLOT_STRIDE).cast::<AtomicU32>(), AtomicU32::new(0));
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum RingError {
    TooLarge,
    InvalidLength,
    InvalidCursor,
}

fn control(shm: &Shm) -> &Control {
    unsafe { &*shm.base.add(COMMIT_OFFSET).cast::<Control>() }
}

fn slot(shm: &Shm, cursor: u64) -> (*const AtomicU32, *const AtomicU8) {
    let i = (cursor % COMMIT_RING_SLOTS as u64) as usize;
    unsafe {
        let p = shm.base.add(COMMIT_OFFSET + size_of::<Control>() + i * SLOT_STRIDE);
        (p.cast(), p.add(64).cast())
    }
}

pub struct CommitProducer<'a> {
    shm: &'a Shm,
    _single: PhantomData<Cell<()>>,
}

pub struct CommitConsumer<'a> {
    shm: &'a Shm,
    _single: PhantomData<Cell<()>>,
}

impl Shm {
    /// # Safety
    /// Exactly one producer may use this ring across all mappings at a time.
    pub unsafe fn commit_producer(&self) -> CommitProducer<'_> {
        CommitProducer { shm: self, _single: PhantomData }
    }

    /// # Safety
    /// Exactly one consumer may use this ring across all mappings at a time.
    pub unsafe fn commit_consumer(&self) -> CommitConsumer<'_> {
        CommitConsumer { shm: self, _single: PhantomData }
    }
}

impl CommitProducer<'_> {
    /// Returns false when full. The caller retains the message and may retry.
    pub fn try_push(&mut self, bytes: &[u8]) -> Result<bool, RingError> {
        if bytes.len() > COMMIT_SLOT_BYTES { return Err(RingError::TooLarge); }
        let c = control(self.shm);
        let w = c.written.load(Ordering::Relaxed);
        let r = c.read.load(Ordering::Acquire);
        let used = w.wrapping_sub(r);
        if used > COMMIT_RING_SLOTS as u64 { return Err(RingError::InvalidCursor); }
        if used == COMMIT_RING_SLOTS as u64 { return Ok(false); }
        let (len, data) = slot(self.shm, w);
        unsafe {
            for (i, &b) in bytes.iter().enumerate() {
                (*data.add(i)).store(b, Ordering::Relaxed);
            }
            (*len).store(bytes.len() as u32, Ordering::Relaxed);
        }
        c.written.store(w.wrapping_add(1), Ordering::Release);
        Ok(true)
    }
}

impl CommitConsumer<'_> {
    /// Copies one message into caller-owned storage. Invalid lengths consume the slot.
    pub fn try_pop(&mut self, out: &mut Vec<u8>) -> Result<bool, RingError> {
        let c = control(self.shm);
        let r = c.read.load(Ordering::Relaxed);
        let w = c.written.load(Ordering::Acquire);
        let used = w.wrapping_sub(r);
        if used > COMMIT_RING_SLOTS as u64 { return Err(RingError::InvalidCursor); }
        if used == 0 { return Ok(false); }
        let (len, data) = slot(self.shm, r);
        let n = unsafe { (*len).load(Ordering::Relaxed) } as usize;
        if n > COMMIT_SLOT_BYTES {
            c.read.store(r.wrapping_add(1), Ordering::Release);
            return Err(RingError::InvalidLength);
        }
        out.clear();
        out.reserve(n);
        unsafe {
            for i in 0..n {
                out.push((*data.add(i)).load(Ordering::Relaxed));
            }
        }
        c.read.store(r.wrapping_add(1), Ordering::Release);
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fifo_full_and_reuse() {
        let (shm, _) = Shm::create().unwrap();
        let (mut p, mut c) = unsafe { (shm.commit_producer(), shm.commit_consumer()) };
        for i in 0..COMMIT_RING_SLOTS {
            assert!(p.try_push(&[i as u8]).unwrap());
        }
        assert!(!p.try_push(&[99]).unwrap());
        let mut out = Vec::new();
        assert!(c.try_pop(&mut out).unwrap());
        assert_eq!(out, [0]);
        assert!(p.try_push(&[99]).unwrap());
        for i in 1..COMMIT_RING_SLOTS {
            assert!(c.try_pop(&mut out).unwrap());
            assert_eq!(out, [i as u8]);
        }
        assert!(c.try_pop(&mut out).unwrap());
        assert_eq!(out, [99]);
        assert!(!c.try_pop(&mut out).unwrap());
    }
}
