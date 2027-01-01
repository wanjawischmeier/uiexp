//! The latest-wins slot, renderd -> app: what the app has to place. It holds the boxes of the
//! app-placed containers, which only renderd knows, and the drag over one of them. A newer
//! value overwrites an older one, whether or not the app has read it.
//!
//! A seqlock: the version is odd while renderd writes. renderd never reads the slot back.

use super::{Shm, SLOT_OFFSET};
use crate::{caps::MAX_PLACED, event::Drag, program::NodeId};
use bytemuck::{Pod, Zeroable};
use std::{
    mem::size_of,
    sync::atomic::{fence, AtomicU64, Ordering},
};

/// An app-placed container and its size in logical px. Its children's rects are relative to
/// its top-left corner.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct ContainerBox {
    pub node: NodeId,
    pub w: f32,
    pub h: f32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Intent {
    pub containers: Vec<ContainerBox>,
    pub drag: Option<Drag>,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct WireIntent {
    drag: Drag,
    dragging: u32,
    count: u32,
    containers: [ContainerBox; MAX_PLACED],
}

const WORDS: usize = size_of::<WireIntent>() / 8;
const _: () = assert!(size_of::<WireIntent>() == WORDS * 8);
/// Attempts to read a value that renderd is not writing at that moment.
const RETRIES: usize = 16;

#[repr(C)]
struct Slot {
    version: AtomicU64,
    words: [AtomicU64; WORDS],
}

pub(super) const SLOT_BYTES: usize = size_of::<Slot>();

fn slot(shm: &Shm) -> &Slot {
    // SAFETY: inside the mapping, aligned, and all zeroes is a valid value.
    unsafe { &*shm.base.add(SLOT_OFFSET).cast::<Slot>() }
}

/// renderd's end of the slot. There must be only one per mapping.
pub struct IntentWriter {
    version: u64,
    last: [u64; WORDS],
}

impl Default for IntentWriter {
    fn default() -> IntentWriter {
        IntentWriter { version: 0, last: [0; WORDS] }
    }
}

impl IntentWriter {
    /// Write the value and wake the app, if it differs from the last one. Never blocks.
    /// Containers beyond `MAX_PLACED` are left out.
    pub fn publish(&mut self, shm: &Shm, containers: &[ContainerBox], drag: Option<Drag>) -> bool {
        let mut wire = WireIntent::zeroed();
        wire.count = containers.len().min(MAX_PLACED) as u32;
        wire.containers[..wire.count as usize].copy_from_slice(&containers[..wire.count as usize]);
        if let Some(drag) = drag {
            (wire.drag, wire.dragging) = (drag, 1);
        }
        let words: [u64; WORDS] = bytemuck::cast(wire);
        if words == self.last {
            return false;
        }
        self.last = words;
        self.version += 2;
        let s = slot(shm);
        s.version.store(self.version - 1, Ordering::Relaxed);
        fence(Ordering::Release);
        for (dst, word) in s.words.iter().zip(words) {
            dst.store(word, Ordering::Relaxed);
        }
        s.version.store(self.version, Ordering::Release);
        shm.wake_app();
        true
    }
}

impl Shm {
    pub(crate) fn intent_version(&self) -> u64 {
        slot(self).version.load(Ordering::Acquire)
    }

    /// The app's side: the value, if it changed since the one `seen` stands for. Start with 0.
    pub fn read_intent(&self, seen: &mut u64) -> Option<Intent> {
        let s = slot(self);
        for _ in 0..RETRIES {
            let version = s.version.load(Ordering::Acquire);
            if version == *seen {
                return None;
            }
            if version % 2 == 1 {
                std::hint::spin_loop();
                continue;
            }
            let mut words = [0u64; WORDS];
            for (word, src) in words.iter_mut().zip(&s.words) {
                *word = src.load(Ordering::Relaxed);
            }
            fence(Ordering::Acquire);
            if s.version.load(Ordering::Relaxed) != version {
                continue;
            }
            *seen = version;
            let wire: WireIntent = bytemuck::cast(words);
            let count = (wire.count as usize).min(MAX_PLACED);
            return Some(Intent {
                containers: wire.containers[..count].to_vec(),
                drag: (wire.dragging != 0).then_some(wire.drag),
            });
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_latest_value_wins() {
        let (shm, _fd) = Shm::create().unwrap();
        let (mut writer, mut seen) = (IntentWriter::default(), 0);
        assert!(!writer.publish(&shm, &[], None));
        assert_eq!(shm.read_intent(&mut seen), None);

        let small = ContainerBox { node: 3, w: 100.0, h: 50.0 };
        let big = ContainerBox { w: 200.0, ..small };
        let drag = Drag { gesture: 1, seq: 2, container: 3, card: 4, pointer: [5.0, 6.0], card_at: [1.0, 2.0] };
        assert!(writer.publish(&shm, &[small], None));
        assert!(writer.publish(&shm, &[big], Some(drag)));
        assert!(!writer.publish(&shm, &[big], Some(drag)));
        assert_eq!(shm.read_intent(&mut seen), Some(Intent { containers: vec![big], drag: Some(drag) }));
        assert_eq!(shm.read_intent(&mut seen), None);
        assert!(writer.publish(&shm, &[], None));
        assert_eq!(shm.read_intent(&mut seen), Some(Intent::default()));
    }
}
