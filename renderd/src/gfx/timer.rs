//! GPU time of the render pass, from timestamp queries. Results are picked up some frames
//! later and never waited for: a frame that finds every slot in flight is not measured.
//! Buffer and atlas uploads are copied before the pass and are not included.

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

const SLOTS: u32 = 4; // frames in flight
const BYTES: u64 = 2 * wgpu::QUERY_SIZE as u64; // the start and the end of the pass

struct Slot {
    resolved: wgpu::Buffer, // queries can't be resolved into a mappable buffer
    readback: wgpu::Buffer,
    busy: bool,
    ready: Arc<AtomicBool>, // mapped; set by the submit that finds the frame finished
}

pub struct GpuTimer {
    queries: wgpu::QuerySet,
    slots: Vec<Slot>,
    period: f32, // nanoseconds per tick
}

impl GpuTimer {
    /// None if the device was created without timestamp queries.
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Option<GpuTimer> {
        let period = queue.get_timestamp_period();
        if !device.features().contains(wgpu::Features::TIMESTAMP_QUERY) || period <= 0.0 {
            return None;
        }
        let queries = device.create_query_set(&wgpu::QuerySetDescriptor {
            label: Some("frame-time"),
            ty: wgpu::QueryType::Timestamp,
            count: 2 * SLOTS,
        });
        let buffer = |label, usage| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: BYTES,
                usage,
                mapped_at_creation: false,
            })
        };
        let slots = (0..SLOTS)
            .map(|_| Slot {
                resolved: buffer(
                    "frame-time-resolved",
                    wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
                ),
                readback: buffer(
                    "frame-time-readback",
                    wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                ),
                busy: false,
                ready: Arc::new(AtomicBool::new(false)),
            })
            .collect();
        Some(GpuTimer { queries, slots, period })
    }

    /// A slot for the next frame, if one is free.
    pub fn free_slot(&self) -> Option<usize> {
        self.slots.iter().position(|s| !s.busy)
    }

    pub fn writes(&self, slot: usize) -> wgpu::RenderPassTimestampWrites<'_> {
        let first = 2 * slot as u32;
        wgpu::RenderPassTimestampWrites {
            query_set: &self.queries,
            beginning_of_pass_write_index: Some(first),
            end_of_pass_write_index: Some(first + 1),
        }
    }

    /// After the pass, in the same encoder.
    pub fn resolve(&self, encoder: &mut wgpu::CommandEncoder, slot: usize) {
        let first = 2 * slot as u32;
        let s = &self.slots[slot];
        encoder.resolve_query_set(&self.queries, first..first + 2, &s.resolved, 0);
        encoder.copy_buffer_to_buffer(&s.resolved, 0, &s.readback, 0, BYTES);
    }

    /// After the submit. If mapping fails, the slot is never used again.
    pub fn read_back(&mut self, slot: usize) {
        let s = &mut self.slots[slot];
        s.busy = true;
        let ready = s.ready.clone();
        s.readback.slice(..).map_async(wgpu::MapMode::Read, move |result| {
            ready.store(result.is_ok(), Ordering::Release);
        });
    }

    /// Report the frames that have finished since the last call, in microseconds.
    pub fn collect(&mut self, mut report: impl FnMut(u64)) {
        for s in &mut self.slots {
            if !s.ready.swap(false, Ordering::Acquire) {
                continue;
            }
            let [start, end]: [u64; 2] = bytemuck::pod_read_unaligned(&s.readback.slice(..).get_mapped_range());
            s.readback.unmap();
            s.busy = false;
            // the counter may wrap
            if let Some(ticks) = end.checked_sub(start) {
                report((ticks as f64 * self.period as f64 / 1000.0) as u64);
            }
        }
    }
}
