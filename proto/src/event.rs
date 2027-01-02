//! Events from renderd to the app: a ring in shared memory that never overwrites.
//!
//! renderd reserves a slot before it starts anything that will have to report its end, so
//! publishing never blocks and never loses an event. The app frees slots by taking the
//! events, and is woken through a futex in the mapping.

use crate::{
    program::{NodeId, Value, NO_NODE},
    shm::{Shm, EVENT_OFFSET},
    EVENT_CAPACITY,
};
use bytemuck::{Pod, Zeroable};
use std::{mem::size_of, ptr, sync::atomic::Ordering, time::Duration};

const CANCELLED: u8 = 1;
const EMITTED: u8 = 2; // `tag` and the arguments are set
const DRAGGED: u8 = 4; // `drag` is set

/// A drag with intents over an app-placed container: in the latest-wins slot while it runs,
/// and in the event that ends it. Positions are logical px relative to the container's
/// top-left corner.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct Drag {
    pub gesture: u64,
    /// Counts up with every value renderd sends. A commit that answers one names it.
    pub seq: u64,
    pub container: NodeId,
    pub card: NodeId,
    pub pointer: [f32; 2],
    pub card_at: [f32; 2], // the top-left corner of the card as it is drawn
}
const _: () = assert!(size_of::<Drag>() == 40);

#[repr(C)]
#[derive(Clone, Copy, Default, Pod, Zeroable)]
pub(crate) struct WireEvent {
    seq: u64,
    behavior: u32,
    tag: u32,
    args: [u32; 3],
    arg_types: [u8; 3], // 0 none, 1 number, 2 bool, 3 node
    flags: u8,
    instance: u32, // NO_NODE without one
    _reserved: u32,
    drag: Drag,
}
const WORDS: usize = 10;
const _: () = assert!(size_of::<WireEvent>() == WORDS * 8);

/// A behaviour ended. `seq` counts from 1; acknowledge it to let the app's values show
/// again over what the behaviour changed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Event {
    pub seq: u64,
    pub behavior: u32,
    pub cancelled: bool,
    pub emit: Option<(u32, [Value; 3])>, // tag and arguments
    /// The root of the template instance the behaviour made. It stays on screen until the
    /// event is acked; the app keeps it by inserting these ids in the commit with the ack.
    pub instance: Option<NodeId>,
    /// The drop of a drag with intents, or where it was when it was cancelled.
    pub drag: Option<Drag>,
}

fn encode(v: Value) -> (u8, u32) {
    match v {
        Value::None => (0, 0),
        Value::Num(n) => (1, n.to_bits()),
        Value::Bool(b) => (2, b as u32),
        Value::Node(n) => (3, n.unwrap_or(NO_NODE)),
    }
}

fn decode(kind: u8, word: u32) -> Value {
    match kind {
        1 => Value::Num(f32::from_bits(word)),
        2 => Value::Bool(word != 0),
        3 => Value::Node((word != NO_NODE).then_some(word)),
        _ => Value::None,
    }
}

/// renderd's end of the ring. There must be only one per mapping. It keeps its own cursors
/// and only takes from the app how far it has read.
#[derive(Default)]
pub struct EventWriter {
    head: u64, // seq of the newest event
    tail: u64, // the app has read up to here
    reserved: u64,
}

impl EventWriter {
    /// Keep a slot free for a later `publish`. False if the app is too far behind.
    pub fn reserve(&mut self, shm: &Shm) -> bool {
        let read = shm.header().event_tail.load(Ordering::Acquire);
        if read > self.tail && read <= self.head {
            self.tail = read;
        }
        let free = EVENT_CAPACITY as u64 - (self.head - self.tail);
        if self.reserved >= free {
            return false;
        }
        self.reserved += 1;
        true
    }

    /// Give up a reservation that turned out to have nothing to report.
    pub fn release(&mut self) {
        self.reserved = self.reserved.saturating_sub(1);
    }

    /// Fill a reserved slot and wake the app. Never blocks. Returns the event's seq, or
    /// None without a reservation.
    pub fn publish(
        &mut self,
        shm: &Shm,
        behavior: u32,
        cancelled: bool,
        emit: Option<(u32, [Value; 3])>,
        instance: Option<NodeId>,
        drag: Option<Drag>,
    ) -> Option<u64> {
        if self.reserved == 0 {
            return None;
        }
        self.reserved -= 1;
        self.head += 1;
        let instance = instance.unwrap_or(NO_NODE);
        let mut event = WireEvent { seq: self.head, behavior, instance, ..WireEvent::default() };
        if cancelled {
            event.flags |= CANCELLED;
        }
        if let Some((tag, args)) = emit {
            event.flags |= EMITTED;
            event.tag = tag;
            for (i, v) in args.into_iter().enumerate() {
                (event.arg_types[i], event.args[i]) = encode(v);
            }
        }
        if let Some(drag) = drag {
            event.flags |= DRAGGED;
            event.drag = drag;
        }
        shm.write_event(&event);
        shm.header().event_head.store(self.head, Ordering::Release);
        shm.wake_app();
        Some(self.head)
    }
}

/// What has already ended a wait of the app, apart from events.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Waited {
    intent: u64, // version of the latest-wins slot
    close: u32,  // close requests
}

impl Shm {
    fn newest(&self) -> Waited {
        Waited { intent: self.intent_version(), close: self.header().close_asked.load(Ordering::Acquire) }
    }

    /// Wake the app from `wait_events`. Does not block.
    pub(crate) fn wake_app(&self) {
        let h = self.header();
        h.event_signal.fetch_add(1, Ordering::Release);
        // SAFETY: the word lives as long as the mapping.
        unsafe { libc::syscall(libc::SYS_futex, h.event_signal.as_ptr(), libc::FUTEX_WAKE, i32::MAX) };
    }

    fn event_slot(&self, seq: u64) -> *mut u64 {
        let i = (seq % EVENT_CAPACITY as u64) as usize;
        // SAFETY: inside the event area of the mapping.
        unsafe { self.base.add(EVENT_OFFSET + i * size_of::<WireEvent>()).cast() }
    }

    fn write_event(&self, event: &WireEvent) {
        let words: [u64; WORDS] = bytemuck::cast(*event);
        for (i, word) in words.into_iter().enumerate() {
            unsafe { ptr::write_volatile(self.event_slot(event.seq).add(i), word) };
        }
    }

    fn read_event(&self, seq: u64) -> Event {
        let mut words = [0u64; WORDS];
        for (i, word) in words.iter_mut().enumerate() {
            *word = unsafe { ptr::read_volatile(self.event_slot(seq).add(i)) };
        }
        let w: WireEvent = bytemuck::cast(words);
        let args = [0, 1, 2].map(|i| decode(w.arg_types[i], w.args[i]));
        Event {
            seq,
            behavior: w.behavior,
            cancelled: w.flags & CANCELLED != 0,
            emit: (w.flags & EMITTED != 0).then_some((w.tag, args)),
            instance: (w.instance != NO_NODE).then_some(w.instance),
            drag: (w.flags & DRAGGED != 0).then_some(w.drag),
        }
    }

    /// The app's side: all events not taken yet, oldest first. One thread at a time.
    pub fn take_events(&self) -> Vec<Event> {
        let h = self.header();
        let head = h.event_head.load(Ordering::Acquire);
        let tail = h.event_tail.load(Ordering::Relaxed);
        let first = tail.max(head.saturating_sub(EVENT_CAPACITY as u64)) + 1;
        let events = (first..=head).map(|seq| self.read_event(seq)).collect();
        h.event_tail.store(head, Ordering::Release);
        events
    }

    /// The app's side: sleep until there is an event to take, the latest-wins slot changes or
    /// the app is asked to close, at most for `timeout`. It may return early. `waited` is the
    /// caller's: a value of the slot or a request ends one wait only, whether or not it gets
    /// read.
    pub fn wait_events(&self, timeout: Duration, waited: &mut Waited) {
        let h = self.header();
        let seen = h.event_signal.load(Ordering::Acquire);
        let pending = h.event_head.load(Ordering::Acquire) != h.event_tail.load(Ordering::Relaxed);
        if pending || self.newest() != *waited {
            *waited = self.newest();
            return;
        }
        let timeout = libc::timespec { tv_sec: timeout.as_secs() as _, tv_nsec: timeout.subsec_nanos() as _ };
        // SAFETY: the word lives as long as the mapping, and `timeout` outlives the call.
        unsafe {
            libc::syscall(
                libc::SYS_futex,
                h.event_signal.as_ptr(),
                libc::FUTEX_WAIT,
                seen,
                &timeout as *const libc::timespec,
            )
        };
        *waited = self.newest();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserved_events_are_never_lost() {
        let (shm, _fd) = Shm::create().unwrap();
        let mut writer = EventWriter::default();
        for _ in 0..EVENT_CAPACITY {
            assert!(writer.reserve(&shm));
        }
        assert!(!writer.reserve(&shm));
        writer.release();
        assert!(writer.reserve(&shm));

        let args = [Value::Node(Some(7)), Value::Num(2.5), Value::Bool(true)];
        assert_eq!(writer.publish(&shm, 4, false, Some((9, args)), Some(12), None), Some(1));
        let drag = Drag { gesture: 3, seq: 8, container: 1, card: 2, pointer: [4.0, 5.0], card_at: [6.0, 7.0] };
        while writer.publish(&shm, 5, true, None, None, Some(drag)).is_some() {}
        assert!(!writer.reserve(&shm)); // full until the app reads

        shm.wait_events(Duration::from_secs(60), &mut Waited::default()); // returns at once
        let events = shm.take_events();
        assert_eq!(events.len(), EVENT_CAPACITY);
        assert_eq!(events[0], Event { seq: 1, behavior: 4, cancelled: false, emit: Some((9, args)), instance: Some(12), drag: None });
        assert_eq!(events[1], Event { seq: 2, behavior: 5, cancelled: true, emit: None, instance: None, drag: Some(drag) });
        assert!(shm.take_events().is_empty());
        assert!(writer.reserve(&shm));
        shm.wait_events(Duration::from_millis(1), &mut Waited::default());
    }

    #[test]
    fn a_close_request_wakes_the_app_once_and_can_be_refused() {
        let (shm, _fd) = Shm::create().unwrap();
        let mut waited = Waited::default();
        assert!(!shm.asked_to_close());
        shm.ask_to_close();
        shm.wait_events(Duration::from_secs(60), &mut waited); // returns at once
        shm.wait_events(Duration::from_millis(1), &mut waited);
        assert!(shm.asked_to_close());
        shm.refuse_to_close();
        assert!(!shm.asked_to_close());
        shm.ask_to_close();
        assert!(shm.asked_to_close());
    }
}
