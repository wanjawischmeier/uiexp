use super::{scene_exchange, SceneInbox, SceneVersion};
use log::warn;
use proto::{scene::decode_commit, Shm};
use std::{
    io::{self, Write},
    net::Shutdown,
    os::unix::net::UnixStream,
    sync::{atomic::{AtomicBool, Ordering}, Arc},
    thread::{self, JoinHandle},
    time::Duration,
};

/// One ingest worker per session. Dropping the handle requests a stop.
pub struct Ingest {
    stop: Arc<AtomicBool>,
    _thread: JoinHandle<()>,
}

impl Ingest {
    /// `client` is told why, and disconnected, if one of its commits is not accepted.
    pub fn spawn(shm: Arc<Shm>, client: UnixStream) -> io::Result<(Self, SceneInbox)> {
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
                            Err(e) => { reject(&client, format!("commit decode failed: {e:?}")); break; }
                        };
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
        Ok((Self { stop, _thread: worker }, inbox))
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
