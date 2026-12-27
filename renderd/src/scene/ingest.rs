use super::{scene_exchange, SceneInbox, SceneVersion};
use log::warn;
use proto::{scene::decode_commit, Shm};
use std::{io, sync::{atomic::{AtomicBool, Ordering}, Arc}, thread::{self, JoinHandle}, time::Duration};

/// One ingest worker per session. Dropping the handle requests a stop.
pub struct Ingest {
    stop: Arc<AtomicBool>,
    _thread: JoinHandle<()>,
}

impl Ingest {
    pub fn spawn(shm: Arc<Shm>) -> io::Result<(Self, SceneInbox)> {
        let (mut publisher, inbox) = scene_exchange();
        let stop = Arc::new(AtomicBool::new(false));
        let running = stop.clone();
        let worker = thread::Builder::new().name("scene-ingest".into()).spawn(move || {
            // This worker is the sole consumer for this session.
            let mut consumer = unsafe { shm.commit_consumer() };
            let mut scene = SceneVersion::default();
            let mut bytes = Vec::new();
            while !running.load(Ordering::Acquire) {
                publisher.pump();
                match consumer.try_pop(&mut bytes) {
                    Ok(true) => {
                        let commit = match decode_commit(&bytes) {
                            Ok(c) => c,
                            Err(e) => { warn!("commit decode failed: {e:?}"); break; }
                        };
                        match scene.apply(&commit) {
                            Ok(next) => {
                                scene = next;
                                publisher.offer(scene.clone());
                            }
                            Err(e) => { warn!("commit {} rejected: {e:?}", commit.seq); break; }
                        }
                    }
                    Ok(false) => thread::sleep(Duration::from_millis(1)),
                    Err(e) => { warn!("commit ring stopped: {e:?}"); break; }
                }
            }
        })?;
        Ok((Self { stop, _thread: worker }, inbox))
    }
}

impl Drop for Ingest {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // Dropping the JoinHandle does not block the render thread.
    }
}
