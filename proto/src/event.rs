//! Events from renderd to the app.

use crate::{program, shm::{Shm, EVENT_OFFSET}, EVENT_CAPACITY};
use bytemuck::{Pod, Zeroable};
use std::{mem::size_of, ptr, sync::atomic::Ordering};

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
pub struct EndedValue { pub node: u32, pub prop: u8, pub _pad: [u8; 3], pub value: f32 }

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct BehaviorEnded { pub seq: u64, pub id: u32, pub n_values: u32, pub values: [EndedValue; 8] }

impl Shm {
    /// Publish a completion into this client's bounded, sequence-indexed event ring.
    pub fn publish_behavior_ended(&self, seq: u64, id: u32, values: &[(program::NodeId, u8, f32)]) {
        let h = self.header();
        let mut event = BehaviorEnded::zeroed();
        event.seq = seq;
        event.id = id;
        event.n_values = values.len().min(event.values.len()) as u32;
        for (i, (node, prop, value)) in values.iter().take(event.values.len()).enumerate() {
            event.values[i] = EndedValue { node: *node, prop: *prop, _pad: [0; 3], value: *value };
        }
        let words: &[u64] = bytemuck::cast_slice(bytemuck::bytes_of(&event));
        let dst = unsafe { self.base.add(EVENT_OFFSET + (seq as usize % EVENT_CAPACITY) * size_of::<BehaviorEnded>()) as *mut u64 };
        for (i, word) in words.iter().enumerate() { unsafe { ptr::write_volatile(dst.add(i), *word) }; }
        h.ended_id.store(id, Ordering::Relaxed);
        h.ended_seq.store(seq, Ordering::Release);
    }

    pub fn behavior_ended_since(&self, last_seq: u64) -> Vec<BehaviorEnded> {
        let h = self.header();
        let latest = h.ended_seq.load(Ordering::Acquire);
        let first = last_seq.saturating_add(1).max(latest.saturating_sub(EVENT_CAPACITY as u64 - 1));
        (first..=latest).filter_map(|seq| {
            let src = unsafe { self.base.add(EVENT_OFFSET + (seq as usize % EVENT_CAPACITY) * size_of::<BehaviorEnded>()) as *const u64 };
            let mut event = BehaviorEnded::zeroed();
            let dst: &mut [u64] = bytemuck::cast_slice_mut(bytemuck::bytes_of_mut(&mut event));
            for (i, word) in dst.iter_mut().enumerate() { *word = unsafe { ptr::read_volatile(src.add(i)) }; }
            (event.seq == seq).then_some(event)
        }).collect()
    }
}
