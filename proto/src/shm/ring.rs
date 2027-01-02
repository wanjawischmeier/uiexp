//! Commits, app -> renderd: a stream of bytes through a small ring in the shared mapping. Each
//! commit is its length, then its bytes. One that is larger than the ring goes through in
//! pieces, and renderd puts it together in memory of its own.
//!
//! There must be one writer and one reader per mapping. Each keeps its own cursor and only
//! takes from the other side how far that has come.
//!
//! renderd does not watch the ring while it is empty. It says so in `asleep`, and the app then
//! rings after its next write, by sending a byte over the socket.

use super::{Shm, COMMIT_OFFSET};
use crate::caps::{COMMIT_RING_BYTES, MAX_COMMIT_BYTES};
use std::{
    mem::size_of,
    sync::atomic::{fence, AtomicU32, AtomicU64, AtomicU8, Ordering},
};

/// Bytes since the start, on cache lines of their own.
#[repr(C, align(64))]
struct Control {
    written: AtomicU64,
    _pad: [u8; 56],
    read: AtomicU64,
    asleep: AtomicU32, // 1: renderd will not look again until the app rings
    _pad2: [u8; 52],
}

pub(super) const RING_BYTES: usize = size_of::<Control>() + COMMIT_RING_BYTES;
const LENGTH: usize = size_of::<u32>(); // in front of each commit
const KEPT: usize = 4096; // memory the reader keeps between commits; large ones are rare
const _: () = assert!(COMMIT_RING_BYTES.is_power_of_two() && MAX_COMMIT_BYTES <= u32::MAX as usize);

#[derive(Debug, PartialEq, Eq)]
pub enum RingError {
    InvalidLength,
    InvalidCursor,
}

fn control(shm: &Shm) -> &Control {
    // SAFETY: inside the mapping, aligned, and all zeroes is a valid value.
    unsafe { &*shm.base.add(COMMIT_OFFSET).cast::<Control>() }
}

/// The `n` bytes from `cursor` on, which may continue at the start of the ring.
fn bytes(shm: &Shm, cursor: u64, n: usize) -> impl Iterator<Item = &AtomicU8> {
    // SAFETY: inside the mapping, and atomics may be shared with the other process.
    let data = unsafe { &*shm.base.add(COMMIT_OFFSET + size_of::<Control>()).cast::<[AtomicU8; COMMIT_RING_BYTES]>() };
    let start = (cursor % COMMIT_RING_BYTES as u64) as usize;
    data[start..].iter().chain(&data[..start]).take(n)
}

/// The app's end of the ring.
#[derive(Default)]
pub struct CommitWriter {
    written: u64,
    message: Vec<u8>, // the last commit, with its length
    sent: usize,      // of the message
}

impl CommitWriter {
    /// Whether a part of the last commit is not in the ring yet.
    pub fn unfinished(&self) -> bool {
        self.sent < self.message.len()
    }

    /// Take the next commit, of at most `MAX_COMMIT_BYTES`. The last one must be finished.
    pub fn start(&mut self, commit: &[u8]) {
        debug_assert!(!self.unfinished() && commit.len() <= MAX_COMMIT_BYTES);
        self.message.clear();
        self.message.extend_from_slice(&(commit.len() as u32).to_le_bytes());
        self.message.extend_from_slice(commit);
        self.sent = 0;
    }

    /// Write as much as there is room for. True once the whole commit is in the ring. Never
    /// blocks.
    pub fn flush(&mut self, shm: &Shm) -> Result<bool, RingError> {
        let c = control(shm);
        let used = self.written.wrapping_sub(c.read.load(Ordering::Acquire));
        if used > COMMIT_RING_BYTES as u64 {
            return Err(RingError::InvalidCursor);
        }
        let rest = &self.message[self.sent..];
        let n = rest.len().min(COMMIT_RING_BYTES - used as usize);
        for (dst, &byte) in bytes(shm, self.written, n).zip(rest) {
            dst.store(byte, Ordering::Relaxed);
        }
        self.sent += n;
        self.written = self.written.wrapping_add(n as u64);
        c.written.store(self.written, Ordering::Release);
        Ok(!self.unfinished())
    }

    /// To be asked after every `flush`: whether renderd may be asleep and has to be woken.
    pub fn must_ring(&self, shm: &Shm) -> bool {
        // Pairs with the fence in `sleep`: either we see that it sleeps, or it sees the bytes.
        fence(Ordering::SeqCst);
        control(shm).asleep.swap(0, Ordering::Relaxed) != 0
    }
}

/// renderd's end of the ring.
#[derive(Default)]
pub struct CommitReader {
    read: u64,
    message: Vec<u8>, // what has arrived of the current commit, with its length
    complete: bool,   // and was handed out
}

impl CommitReader {
    /// Take what has arrived, up to the end of one commit. Returns that commit once all of it
    /// is there. After an error the ring can't be used any more. Never blocks.
    pub fn next(&mut self, shm: &Shm) -> Result<Option<&[u8]>, RingError> {
        if std::mem::take(&mut self.complete) {
            self.message.clear();
            self.message.shrink_to(KEPT);
        }
        let c = control(shm);
        let available = c.written.load(Ordering::Acquire).wrapping_sub(self.read);
        if available > COMMIT_RING_BYTES as u64 {
            return Err(RingError::InvalidCursor);
        }
        let mut available = available as usize;
        while !self.complete {
            let missing = self.expected()? - self.message.len();
            let n = missing.min(available);
            self.message.extend(bytes(shm, self.read, n).map(|b| b.load(Ordering::Relaxed)));
            self.read = self.read.wrapping_add(n as u64);
            available -= n;
            if n < missing {
                break;
            }
            // with only the length there, go on with the commit itself
            self.complete = self.message.len() == self.expected()?;
        }
        c.read.store(self.read, Ordering::Release);
        if self.complete { Ok(Some(&self.message[LENGTH..])) } else { Ok(None) }
    }

    /// Announce that nobody will look at the ring until the app rings. False if there is
    /// something in it already: then look again instead.
    pub fn sleep(&self, shm: &Shm) -> bool {
        let c = control(shm);
        c.asleep.store(1, Ordering::Relaxed);
        fence(Ordering::SeqCst);
        let empty = c.written.load(Ordering::Acquire) == self.read;
        if !empty {
            c.asleep.store(0, Ordering::Relaxed);
        }
        empty
    }

    /// The size of the current message, as far as it is known: at first, only its length is.
    fn expected(&self) -> Result<usize, RingError> {
        let Some(length) = self.message.first_chunk::<LENGTH>() else { return Ok(LENGTH) };
        let length = u32::from_le_bytes(*length) as usize;
        if length > MAX_COMMIT_BYTES {
            return Err(RingError::InvalidLength);
        }
        Ok(LENGTH + length)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ring() -> (Shm, CommitWriter, CommitReader) {
        (Shm::create().unwrap().0, CommitWriter::default(), CommitReader::default())
    }

    #[test]
    fn commits_arrive_in_order_and_wrap_around() {
        let (shm, mut writer, mut reader) = ring();
        assert_eq!(reader.next(&shm), Ok(None));
        // sizes that put the lengths and the commits across the end of the ring
        for round in 0..200usize {
            let commits = [vec![round as u8; 701], vec![], vec![!(round as u8); 1 + round]];
            for commit in &commits {
                writer.start(commit);
                assert_eq!(writer.flush(&shm), Ok(true));
            }
            for commit in &commits {
                assert_eq!(reader.next(&shm), Ok(Some(&commit[..])));
            }
            assert_eq!(reader.next(&shm), Ok(None));
        }
    }

    #[test]
    fn a_commit_larger_than_the_ring_goes_through_in_pieces() {
        let (shm, mut writer, mut reader) = ring();
        let commit: Vec<u8> = (0..MAX_COMMIT_BYTES).map(|i| (i % 251) as u8).collect();
        writer.start(&commit);
        assert_eq!(writer.flush(&shm), Ok(false));
        assert_eq!(writer.flush(&shm), Ok(false)); // full
        let mut pieces = 0;
        loop {
            pieces += 1;
            if let Some(received) = reader.next(&shm).unwrap() {
                assert!(received == commit);
                break;
            }
            writer.flush(&shm).unwrap();
        }
        assert!(!writer.unfinished());
        assert_eq!(pieces, (MAX_COMMIT_BYTES + LENGTH).div_ceil(COMMIT_RING_BYTES));

        writer.start(&[7]);
        assert_eq!(writer.flush(&shm), Ok(true));
        assert_eq!(reader.next(&shm), Ok(Some(&[7u8][..])));
    }

    #[test]
    fn the_app_rings_only_if_renderd_sleeps() {
        let (shm, mut writer, mut reader) = ring();
        writer.start(&[1]);
        writer.flush(&shm).unwrap();
        assert!(!writer.must_ring(&shm));
        assert!(!reader.sleep(&shm)); // there is something to read
        assert!(!writer.must_ring(&shm));

        assert_eq!(reader.next(&shm), Ok(Some(&[1u8][..])));
        assert!(reader.sleep(&shm));
        for ring in [true, false] {
            writer.start(&[2]);
            writer.flush(&shm).unwrap();
            assert_eq!(writer.must_ring(&shm), ring); // once is enough
        }
    }

    #[test]
    fn bad_lengths_and_cursors_are_errors() {
        let (shm, mut writer, mut reader) = ring();
        writer.message = (MAX_COMMIT_BYTES as u32 + 1).to_le_bytes().to_vec();
        assert_eq!(writer.flush(&shm), Ok(true));
        assert_eq!(reader.next(&shm), Err(RingError::InvalidLength));

        let (shm, mut writer, mut reader) = ring();
        control(&shm).written.store(COMMIT_RING_BYTES as u64 + 1, Ordering::Relaxed);
        assert_eq!(reader.next(&shm), Err(RingError::InvalidCursor));
        control(&shm).read.store(1, Ordering::Relaxed); // more than was written
        assert_eq!(writer.flush(&shm), Err(RingError::InvalidCursor));
    }
}
