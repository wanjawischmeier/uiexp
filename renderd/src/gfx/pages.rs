//! Instance memory: fixed-size GPU buffers, of which every region takes a range. No buffer
//! ever grows. New ones are made on a thread of their own, ahead of need.

use super::{instance::MAX_QUADS, INSTANCE_BYTES};
use std::{
    sync::mpsc::{channel, Receiver, Sender},
    thread,
};

/// The content of any region fits. All windows share the pages.
pub const PAGE_INSTANCES: u32 = 40960;
const _: () = assert!(MAX_QUADS <= PAGE_INSTANCES as usize);

const MAX_EMPTY: usize = 2; // pages kept although nothing is in them
const GRAIN: u32 = 16; // ranges are multiples of this, so that small changes fit in place

/// Instances `start..end` of a page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Draw {
    pub page: u32,
    pub start: u32,
    pub end: u32,
}

impl Draw {
    /// Whether `next` starts where this ends.
    pub fn joins(&self, next: &Draw) -> bool {
        (self.page, self.end) == (next.page, next.start)
    }
}

/// A part of a page. It has to go back through `Ranges::free`.
#[derive(Debug, PartialEq, Eq)]
pub struct Range {
    pub page: u32,
    pub start: u32,
    len: u32,
}

/// What is free in each page. None where there is no page (any more).
#[derive(Default)]
pub struct Ranges {
    pages: Vec<Option<Vec<(u32, u32)>>>, // start and length, in order, never touching
}

impl Ranges {
    /// Make `range` hold `len` instances, keeping it if its size is about right. What was in
    /// it is lost if it changes. False if there is no room now; there will be in a later frame.
    pub fn fit(&mut self, range: &mut Option<Range>, len: usize) -> bool {
        let len = len as u32;
        if range.as_ref().is_some_and(|r| (len..=(2 * len).max(4 * GRAIN)).contains(&r.len)) && len > 0 {
            return true;
        }
        self.free(range.take());
        if len == 0 {
            return true;
        }
        *range = self.alloc(len.next_multiple_of(GRAIN));
        range.is_some()
    }

    fn alloc(&mut self, len: u32) -> Option<Range> {
        for (page, free) in self.pages.iter_mut().enumerate() {
            let Some(free) = free else { continue };
            let Some(i) = free.iter().position(|f| f.1 >= len) else { continue };
            let start = free[i].0;
            if free[i].1 == len {
                free.remove(i);
            } else {
                free[i] = (start + len, free[i].1 - len);
            }
            return Some(Range { page: page as u32, start, len });
        }
        None
    }

    pub fn free(&mut self, range: Option<Range>) {
        let Some(Range { page, start, len }) = range else { return };
        let Some(Some(free)) = self.pages.get_mut(page as usize) else { return };
        let i = free.partition_point(|f| f.0 < start);
        free.insert(i, (start, len));
        if free.get(i + 1).is_some_and(|next| start + len == next.0) {
            free[i].1 += free.remove(i + 1).1;
        }
        if i > 0 && free[i - 1].0 + free[i - 1].1 == start {
            free[i - 1].1 += free.remove(i).1;
        }
    }

    /// Returns the index of the new page.
    pub fn add_page(&mut self) -> usize {
        let whole = Some(vec![(0, PAGE_INSTANCES)]);
        match self.pages.iter().position(Option::is_none) {
            Some(i) => {
                self.pages[i] = whole;
                i
            }
            None => {
                self.pages.push(whole);
                self.pages.len() - 1
            }
        }
    }

    fn empty_pages(&self) -> impl Iterator<Item = usize> + '_ {
        let empty = |free: &Option<Vec<(u32, u32)>>| free.as_deref() == Some(&[(0, PAGE_INSTANCES)][..]);
        (0..self.pages.len()).filter(move |&i| empty(&self.pages[i]))
    }

    /// Whether nothing is in any page.
    #[cfg(test)]
    pub fn unused(&self) -> bool {
        self.empty_pages().count() == self.pages.len()
    }
}

enum Order {
    Make,
    Free(#[allow(dead_code)] wgpu::Buffer), // only to be dropped
}

/// The buffers of the pages.
pub struct Pages {
    buffers: Vec<Option<wgpu::Buffer>>, // as in `Ranges`
    orders: Sender<Order>,
    made: Receiver<wgpu::Buffer>,
    waiting: bool, // a page is being made
}

fn make(device: &wgpu::Device) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("instance-page"),
        size: PAGE_INSTANCES as u64 * INSTANCE_BYTES,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

impl Pages {
    /// Starts with one page, which is added to `ranges`.
    pub fn new(device: &wgpu::Device, ranges: &mut Ranges) -> Pages {
        ranges.add_page();
        let (orders, orders_rx) = channel();
        let (made_tx, made) = channel();
        let buffers = vec![Some(make(device))];
        let device = device.clone();
        thread::Builder::new()
            .name("gpu-pages".into())
            .spawn(move || {
                for order in orders_rx {
                    match order {
                        Order::Make if made_tx.send(make(&device)).is_err() => break,
                        Order::Make | Order::Free(_) => {}
                    }
                }
            })
            .expect("spawn gpu-pages");
        Pages { buffers, orders, made, waiting: false }
    }

    pub fn buffer(&self, page: u32) -> Option<&wgpu::Buffer> {
        self.buffers.get(page as usize)?.as_ref()
    }

    /// Once per frame: take over new pages, order one if none is empty, drop surplus ones.
    pub fn tend(&mut self, ranges: &mut Ranges) {
        while let Ok(buffer) = self.made.try_recv() {
            self.waiting = false;
            let page = ranges.add_page();
            self.buffers.resize(self.buffers.len().max(page + 1), None);
            self.buffers[page] = Some(buffer);
        }
        let empty = ranges.empty_pages().count();
        if empty == 0 && !self.waiting {
            self.waiting = self.orders.send(Order::Make).is_ok();
        }
        if empty > MAX_EMPTY {
            let Some(last) = ranges.empty_pages().last() else { return };
            ranges.pages[last] = None;
            if let Some(buffer) = self.buffers[last].take() {
                let _ = self.orders.send(Order::Free(buffer));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn freed_ranges_join_again() {
        let mut ranges = Ranges::default();
        let (mut a, mut b, mut c) = (None, None, None);
        assert!(!ranges.fit(&mut a, 10)); // no page yet
        ranges.add_page();
        for range in [&mut a, &mut b, &mut c] {
            assert!(ranges.fit(range, 100));
        }
        assert_eq!((a.as_ref().unwrap().start, b.as_ref().unwrap().start), (0, 112));
        ranges.free(a.take());
        ranges.free(c.take());
        assert!(!ranges.unused());
        ranges.free(b.take());
        assert!(ranges.unused());
        assert!(ranges.fit(&mut a, PAGE_INSTANCES as usize));
        assert!(!ranges.fit(&mut b, 1));
        assert_eq!(ranges.add_page(), 1);
        assert!(ranges.fit(&mut b, 1));
        assert_eq!(b.as_ref().unwrap().page, 1);
    }

    #[test]
    fn a_range_stays_while_its_size_is_about_right() {
        let mut ranges = Ranges::default();
        ranges.add_page();
        let mut range = None;
        ranges.fit(&mut range, 1000);
        let mut other = None;
        ranges.fit(&mut other, 10);
        for (len, start) in [(1008, 0), (600, 0), (1009, 1024)] {
            assert!(ranges.fit(&mut range, len));
            assert_eq!(range.as_ref().unwrap().start, start);
        }
        assert!(ranges.fit(&mut range, 0) && range.is_none());
    }
}
