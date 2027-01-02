//! Turns the commits of one client into scene versions. Runs on the IPC thread.

use super::{scene_exchange, SceneInbox, ScenePublisher, SceneVersion};
use proto::{
    scene::{decode_commit, Commit, Patch},
    CommitReader, Shm,
};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};

pub struct Ingest {
    shm: Arc<Shm>,
    reader: CommitReader,
    scene: SceneVersion,
    publisher: ScenePublisher,
    newest_drag: NewestDrag,
}

/// The gesture of the newest drag the app has been told about. Set by the render thread. It
/// is not in shared memory, which the app can write.
#[derive(Clone, Default)]
pub struct NewestDrag(Arc<AtomicU64>);

impl NewestDrag {
    pub fn set(&self, gesture: u64) {
        self.0.store(gesture, Ordering::Release);
    }
}

impl Ingest {
    pub fn new(shm: Arc<Shm>) -> (Ingest, SceneInbox, NewestDrag) {
        let (publisher, inbox) = scene_exchange();
        let newest_drag = NewestDrag::default();
        let (reader, scene) = (CommitReader::default(), SceneVersion::default());
        (Ingest { shm, reader, scene, publisher, newest_drag: newest_drag.clone() }, inbox, newest_drag)
    }

    /// Take at most one commit. False if there is nothing left to read: the client then rings
    /// when there is. An error says why the client has to go.
    pub fn step(&mut self) -> Result<bool, String> {
        let next = self.reader.next(&self.shm).map_err(|e| format!("commit ring stopped: {e:?}"))?;
        let Some(bytes) = next else { return Ok(!self.reader.sleep(&self.shm)) };
        let mut commit = decode_commit(bytes).map_err(|e| format!("commit decode failed: {e:?}"))?;
        drop_stale(&mut commit, self.newest_drag.0.load(Ordering::Acquire), self.scene.ack_seq());
        self.scene = self.scene.apply(&commit).map_err(|e| format!("commit {} rejected: {e:?}", commit.seq))?;
        self.publisher.offer(self.scene.clone());
        Ok(true)
    }

    /// Free old versions. True if some are still in use.
    pub fn collect(&mut self) -> bool {
        self.publisher.collect();
        self.publisher.held() > 1
    }

    /// The client is gone. What is left frees its scene once the render thread lets go of it.
    pub fn close(self) -> ScenePublisher {
        self.publisher
    }
}

/// Take the rects out of an answer to a drag that a newer one has replaced. A commit that
/// acks something new keeps them: it is the app's final word on that drop, and later answers
/// need not repeat it.
fn drop_stale(commit: &mut Commit, newest: u64, acked: u64) {
    let stale = commit.patches.iter().any(|p| matches!(p, Patch::Answer { gesture, .. } if *gesture < newest));
    if stale && commit.ack_seq <= acked {
        commit.patches.retain(|p| !matches!(p, Patch::Place { .. }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_to_an_old_drag_are_ignored() {
        let answer = |ack_seq| {
            let patches = vec![
                Patch::Answer { gesture: 2, seq: 5 },
                Patch::Place { node: 3, rect: [0.0; 4] },
                Patch::Remove { node: 4 },
            ];
            Commit { seq: 1, ack_seq, patches }
        };
        // (newest drag, ack of the commit, patches left); 7 events were acked before
        for (newest, ack_seq, left) in [(2, 7, 3), (3, 7, 2), (3, 8, 3)] {
            let mut commit = answer(ack_seq);
            drop_stale(&mut commit, newest, 7);
            assert_eq!(commit.patches.len(), left);
        }
    }
}
