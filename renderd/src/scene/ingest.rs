use super::{scene_exchange, SceneInbox, SceneVersion};
use log::warn;
use proto::{
    scene::{decode_commit, Commit, Patch},
    Shm,
};
use std::{
    io::{self, Write},
    net::Shutdown,
    os::unix::net::UnixStream,
    sync::{atomic::{AtomicBool, AtomicU64, Ordering}, Arc},
    thread::{self, JoinHandle},
    time::Duration,
};

/// One ingest worker per session. Dropping the handle requests a stop.
pub struct Ingest {
    stop: Arc<AtomicBool>,
    newest_drag: Arc<AtomicU64>, // gesture id; not in shared memory, which the app can write
    _thread: JoinHandle<()>,
}

impl Ingest {
    /// `client` is told why, and disconnected, if one of its commits is not accepted.
    pub fn spawn(shm: Arc<Shm>, client: UnixStream) -> io::Result<(Self, SceneInbox)> {
        let (mut publisher, inbox) = scene_exchange();
        let stop = Arc::new(AtomicBool::new(false));
        let running = stop.clone();
        let newest_drag = Arc::new(AtomicU64::new(0));
        let newest = newest_drag.clone();
        let worker = thread::Builder::new().name("scene-ingest".into()).spawn(move || {
            // This worker is the sole consumer for this session.
            let mut consumer = unsafe { shm.commit_consumer() };
            let mut scene = SceneVersion::default();
            let mut bytes = Vec::new();
            while !running.load(Ordering::Acquire) {
                publisher.pump();
                match consumer.try_pop(&mut bytes) {
                    Ok(true) => {
                        let mut commit = match decode_commit(&bytes) {
                            Ok(c) => c,
                            Err(e) => { reject(&client, format!("commit decode failed: {e:?}")); break; }
                        };
                        drop_stale(&mut commit, newest.load(Ordering::Acquire), scene.ack_seq());
                        match scene.apply(&commit) {
                            Ok(next) => {
                                scene = next;
                                publisher.offer(scene.clone());
                            }
                            Err(e) => { reject(&client, format!("commit {} rejected: {e:?}", commit.seq)); break; }
                        }
                    }
                    Ok(false) => thread::sleep(Duration::from_millis(1)),
                    Err(e) => { reject(&client, format!("commit ring stopped: {e:?}")); break; }
                }
            }
        })?;
        Ok((Self { stop, newest_drag, _thread: worker }, inbox))
    }

    /// The app has been told about the drag of this gesture.
    pub fn set_newest_drag(&self, gesture: u64) {
        self.newest_drag.store(gesture, Ordering::Release);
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

fn reject(mut client: &UnixStream, why: String) {
    warn!("{why}");
    // best effort: the client may be gone already
    let _ = client.write_all(why.as_bytes());
    let _ = client.shutdown(Shutdown::Both);
}

impl Drop for Ingest {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // Dropping the JoinHandle does not block the render thread.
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
