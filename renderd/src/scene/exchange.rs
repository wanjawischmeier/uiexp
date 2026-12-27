use super::SceneVersion;
use std::sync::{mpsc::{self, Receiver, SyncSender, TrySendError}, Arc};

/// Ingest-side endpoint. Keep this on the ingest thread.
pub struct ScenePublisher {
    publish: SyncSender<Arc<SceneVersion>>,
    retired: Receiver<Arc<SceneVersion>>,
    pending: Option<Arc<SceneVersion>>,
}

/// Render-side endpoint. All operations are non-blocking.
pub struct SceneInbox {
    incoming: Receiver<Arc<SceneVersion>>,
    retire: SyncSender<Arc<SceneVersion>>,
    current: Option<Arc<SceneVersion>>,
    pending_retire: Option<Arc<SceneVersion>>,
}

pub fn scene_exchange() -> (ScenePublisher, SceneInbox) {
    let (publish, incoming) = mpsc::sync_channel(1);
    let (retire, retired) = mpsc::sync_channel(2);
    (
        ScenePublisher { publish, retired, pending: None },
        SceneInbox { incoming, retire, current: None, pending_retire: None },
    )
}

impl ScenePublisher {
    /// Replace an unpublished version with the newest committed version.
    /// Commits must already have been applied in order.
    pub fn offer(&mut self, version: SceneVersion) {
        self.pending = Some(Arc::new(version));
        self.pump();
    }

    /// Drain retired versions on the ingest thread and retry publication.
    pub fn pump(&mut self) {
        while let Ok(old) = self.retired.try_recv() {
            drop(old);
        }
        if let Some(version) = self.pending.take() {
            match self.publish.try_send(version) {
                Ok(()) => {}
                Err(TrySendError::Full(v)) | Err(TrySendError::Disconnected(v)) => {
                    self.pending = Some(v);
                }
            }
        }
    }
}

impl SceneInbox {
    /// Swap in a published version if retirement space is available.
    /// A full retirement channel leaves the current version on screen.
    pub fn poll(&mut self) -> bool {
        if let Some(old) = self.pending_retire.take() {
            match self.retire.try_send(old) {
                Ok(()) => {}
                Err(TrySendError::Full(v)) | Err(TrySendError::Disconnected(v)) => {
                    self.pending_retire = Some(v);
                    return false;
                }
            }
        }
        let Ok(next) = self.incoming.try_recv() else { return false };
        if let Some(old) = self.current.replace(next) {
            if let Err(e) = self.retire.try_send(old) {
                self.pending_retire = Some(match e {
                    TrySendError::Full(v) | TrySendError::Disconnected(v) => v,
                });
            }
        }
        true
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
    fn publication_retries_and_retires() {
        let (mut publisher, mut inbox) = scene_exchange();
        publisher.offer(version(1));
        publisher.offer(version(2));
        assert!(inbox.poll());
        assert_eq!(inbox.current().unwrap().seq(), 1);
        publisher.pump();
        assert!(inbox.poll());
        assert_eq!(inbox.current().unwrap().seq(), 2);
        publisher.pump();
    }
}
