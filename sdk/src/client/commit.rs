use super::{Client, ClientError};
use crate::Patches;
use proto::scene::{encode_commit, Commit};

impl Client {
    /// Send `patches` as one atomic commit. `Ok(true)` empties `patches`. `Ok(false)` means
    /// the ring is full: `patches` is kept and the caller retries. Never blocks.
    pub fn commit(&mut self, patches: &mut Patches) -> Result<bool, ClientError> {
        if let Some(e) = patches.error() {
            return Err(ClientError::Patch(e));
        }
        // No events are consumed yet, so there is nothing to acknowledge.
        let batch = Commit { seq: self.next_seq, ack_seq: 0, patches: patches.take() };
        let pushed = match encode_commit(&batch, &mut self.bytes) {
            Ok(()) => {
                // SAFETY: this client owns its mapping and `&mut self` makes it the only producer.
                let mut producer = unsafe { self.shm.commit_producer() };
                producer.try_push(&self.bytes).map_err(ClientError::Ring)
            }
            Err(e) => Err(ClientError::Encode(e)),
        };
        if let Ok(true) = pushed {
            self.next_seq += 1;
        } else {
            patches.restore(batch.patches);
        }
        pushed
    }
}
