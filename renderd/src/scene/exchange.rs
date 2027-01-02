//! Hands scene versions from the IPC thread to the render thread, which only ever sees the
//! newest one. The publisher also holds on to each version until nobody else does, so that
//! none is freed on the render thread.

use super::SceneVersion;
use std::sync::{Arc, Mutex};

type Slot = Arc<Mutex<Option<Arc<SceneVersion>>>>; // locked only to swap the version

/// The IPC thread's end.
pub struct ScenePublisher {
    slot: Slot,
    held: Vec<Arc<SceneVersion>>,
}

/// The render thread's end. Never blocks.
pub struct SceneInbox {
    slot: Slot,
    current: Option<Arc<SceneVersion>>,
}

pub fn scene_exchange() -> (ScenePublisher, SceneInbox) {
    let slot = Slot::default();
    (ScenePublisher { slot: slot.clone(), held: Vec::new() }, SceneInbox { slot, current: None })
}

impl ScenePublisher {
    /// Publish a version. It replaces an older one that the render thread has not taken.
    pub fn offer(&mut self, version: SceneVersion) {
        let version = Arc::new(version);
        self.held.push(version.clone());
        *self.slot.lock().unwrap() = Some(version);
        self.collect();
    }

    /// Free the versions that nobody else uses any more.
    pub fn collect(&mut self) {
        if Arc::strong_count(&self.slot) == 1 {
            *self.slot.lock().unwrap() = None; // the inbox is gone, and will not take it
        }
        self.held.retain(|version| Arc::strong_count(version) > 1);
    }

    /// How many versions are in use, with the newest.
    pub fn held(&self) -> usize {
        self.held.len()
    }
}

impl SceneInbox {
    /// Whether `poll` would find a new version.
    pub fn ready(&self) -> bool {
        self.slot.try_lock().is_ok_and(|slot| slot.is_some())
    }

    /// Take the newest version, if there is a new one. If the slot is busy, the next call does.
    pub fn poll(&mut self) -> bool {
        let next = match self.slot.try_lock() {
            Ok(mut slot) => slot.take(),
            Err(_) => None,
        };
        let new = next.is_some();
        if new {
            self.current = next;
        }
        new
    }

    pub fn current(&self) -> Option<&SceneVersion> {
        self.current.as_deref()
    }

    pub fn current_arc(&self) -> Option<Arc<SceneVersion>> {
        self.current.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::scene::Commit;

    fn version(seq: u64) -> SceneVersion {
        SceneVersion::default().apply(&Commit { seq, ack_seq: 0, patches: vec![] }).unwrap()
    }

    #[test]
    fn the_newest_version_wins_and_old_ones_are_freed_by_the_publisher() {
        let (mut publisher, mut inbox) = scene_exchange();
        assert!(!inbox.poll());
        publisher.offer(version(1));
        publisher.offer(version(2));
        assert_eq!(publisher.held(), 1); // nobody took the first
        assert!(inbox.ready() && inbox.poll());
        assert!(!inbox.ready() && !inbox.poll());
        assert_eq!(inbox.current().unwrap().seq(), 2);

        let job = inbox.current_arc();
        publisher.offer(version(3));
        assert!(inbox.poll());
        publisher.collect();
        assert_eq!(publisher.held(), 2); // the job still uses the second
        drop(job);
        publisher.collect();
        assert_eq!(publisher.held(), 1);

        publisher.offer(version(4)); // never taken
        drop(inbox);
        publisher.collect();
        assert_eq!(publisher.held(), 0);
    }
}
