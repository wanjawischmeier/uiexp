use super::{Client, ClientError};
use crate::Patches;
use proto::scene::{encode_commit, Commit};
use std::io::Write;

impl Client {
    /// Send `patches` as one atomic commit. `Ok(true)` means that everything is sent and
    /// `patches` is empty. `Ok(false)` means that there was no room for all of it: call again
    /// until it is `Ok(true)`. Never blocks.
    ///
    /// Patches that were only sent in part are no longer in `patches`. What is added to it
    /// before the next call becomes a commit of its own, after them.
    pub fn commit(&mut self, patches: &mut Patches) -> Result<bool, ClientError> {
        if let Some(e) = patches.error() {
            return Err(ClientError::Patch(e));
        }
        if self.writer.unfinished() {
            if !self.flush()? {
                return Ok(false);
            }
            if patches.is_empty() && self.ack == self.acked {
                return Ok(true); // the call only asked for the rest
            }
        }
        let batch = Commit { seq: self.next_seq, ack_seq: self.ack, patches: patches.take() };
        if let Err(e) = encode_commit(&batch, &mut self.bytes) {
            patches.restore(batch.patches);
            return Err(ClientError::Encode(e));
        }
        self.writer.start(&self.bytes);
        self.next_seq += 1;
        self.acked = self.ack;
        self.flush()
    }

    /// Write what there is room for, and wake renderd if it sleeps.
    fn flush(&mut self) -> Result<bool, ClientError> {
        let finished = self.writer.flush(&self.shm).map_err(ClientError::Ring)?;
        if self.writer.must_ring(&self.shm) {
            // This fails if renderd is gone, which `is_connected` tells, or if it has not read
            // the bytes sent before: then those wake it.
            let _ = self.stream.write(&[0]);
        }
        Ok(finished)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::{scene::decode_commit, CommitReader, Shm};
    use std::os::unix::net::UnixStream;

    #[test]
    fn a_large_commit_is_sent_once_by_calling_again() {
        // both ends use the same mapping here
        let (shm, _fd) = Shm::create().unwrap();
        let (stream, _peer) = UnixStream::pair().unwrap();
        let mut client = Client::new(stream, shm, 1);
        let mut reader = CommitReader::default();
        let mut received = Vec::new();
        let mut read = |client: &Client| {
            while let Some(bytes) = reader.next(&client.shm).unwrap() {
                let commit = decode_commit(bytes).unwrap();
                received.push((commit.seq, commit.ack_seq, commit.patches.len()));
            }
            received.len()
        };

        // 21 bytes each: more than fits into the ring, less than twice that
        let fill = |patches: &mut Patches| {
            for node in 0..4000 {
                patches.place(node, [0.0; 4]);
            }
        };
        let mut patches = Patches::new();
        fill(&mut patches);
        assert!(!client.commit(&mut patches).unwrap());
        assert!(patches.is_empty());
        assert!(!client.commit(&mut patches).unwrap()); // no room yet
        assert_eq!(read(&client), 0);
        assert!(client.commit(&mut patches).unwrap());
        assert_eq!(read(&client), 1);

        // what is added meanwhile, or an ack, follows as the next commit
        fill(&mut patches);
        assert!(!client.commit(&mut patches).unwrap());
        patches.remove(1);
        client.ack(5);
        read(&client);
        assert!(client.commit(&mut patches).unwrap());
        read(&client);
        assert_eq!(received, [(1, 0, 4000), (2, 0, 4000), (3, 5, 1)]);
    }
}
