use super::{Commit, Patch, WireBehavior, WireNode, WireText};
use crate::{
    caps::{MAX_BEHAVIORS, MAX_COMMIT_BYTES, MAX_NODES, MAX_PATCHES, MAX_TEXTS},
    program::NodeId,
};
use bytemuck::Pod;
use std::mem::size_of;

const FORMAT: u32 = 1;
const _: () = assert!(cfg!(target_endian = "little"));

/// The header, a title and a scene that fills the caps: each node with its tag and two empty
/// options.
const FULL_SCENE: usize = 24
    + size_of::<WireText>() + 1
    + MAX_NODES * (size_of::<WireNode>() + 3)
    + MAX_TEXTS * size_of::<WireText>()
    + MAX_BEHAVIORS * (size_of::<WireBehavior>() + 1);
const _: () = assert!(FULL_SCENE <= MAX_COMMIT_BYTES && MAX_NODES + MAX_BEHAVIORS < MAX_PATCHES);

#[derive(Debug, PartialEq, Eq)]
pub enum CodecError {
    TooLarge,
    TooManyPatches,
    Truncated,
    Format,
    Tag,
    TrailingBytes,
}

fn put<T: Pod>(out: &mut Vec<u8>, value: &T) {
    out.extend_from_slice(bytemuck::bytes_of(value));
}

fn optional<T>(out: &mut Vec<u8>, value: Option<T>, f: impl FnOnce(&mut Vec<u8>, T)) {
    match value {
        Some(v) => { out.push(1); f(out, v); }
        None => out.push(0),
    }
}

/// Encode one complete batch. On error the output is cleared.
pub fn encode_commit(commit: &Commit, out: &mut Vec<u8>) -> Result<(), CodecError> {
    out.clear();
    if commit.patches.len() > MAX_PATCHES { return Err(CodecError::TooManyPatches); }
    put(out, &FORMAT);
    put(out, &commit.seq);
    put(out, &commit.ack_seq);
    put(out, &(commit.patches.len() as u32));
    for patch in &commit.patches {
        match *patch {
            Patch::Insert { node, before, text } => {
                out.push(0);
                put(out, &node);
                optional(out, before, |o, n| put(o, &n));
                optional(out, text, |o, t| put(o, &t));
            }
            Patch::Remove { node } => { out.push(1); put(out, &node); }
            Patch::Move { node, parent, before } => {
                out.push(2);
                put(out, &node);
                put(out, &parent);
                optional(out, before, |o, n| put(o, &n));
            }
            Patch::SetNode { node } => { out.push(3); put(out, &node); }
            Patch::SetText { node, text } => {
                out.push(4);
                put(out, &node);
                optional(out, text, |o, t| put(o, &t));
            }
            Patch::SetBehavior(ref behavior) => { out.push(5); put(out, &**behavior); }
            Patch::RemoveBehavior { id } => { out.push(6); put(out, &id); }
            Patch::Place { node, rect } => {
                out.push(7);
                put(out, &node);
                put(out, &rect);
            }
            Patch::Answer { gesture, seq } => {
                out.push(8);
                put(out, &gesture);
                put(out, &seq);
            }
            Patch::SetTitle(ref title) => { out.push(9); put(out, &**title); }
        }
        if out.len() > MAX_COMMIT_BYTES {
            out.clear();
            return Err(CodecError::TooLarge);
        }
    }
    Ok(())
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take<T: Pod>(&mut self) -> Result<T, CodecError> {
        let n = size_of::<T>();
        let (value, rest) = self.0.split_at_checked(n).ok_or(CodecError::Truncated)?;
        self.0 = rest;
        Ok(bytemuck::pod_read_unaligned(value))
    }

    fn optional<T: Pod>(&mut self) -> Result<Option<T>, CodecError> {
        match self.take::<u8>()? {
            0 => Ok(None),
            1 => Ok(Some(self.take()?)),
            _ => Err(CodecError::Tag),
        }
    }
}

/// Decode the batch representation. Scene semantics are checked when applying it.
pub fn decode_commit(bytes: &[u8]) -> Result<Commit, CodecError> {
    if bytes.len() > MAX_COMMIT_BYTES { return Err(CodecError::TooLarge); }
    let mut r = Reader(bytes);
    if r.take::<u32>()? != FORMAT { return Err(CodecError::Format); }
    let seq = r.take()?;
    let ack_seq = r.take()?;
    let count = r.take::<u32>()? as usize;
    if count > MAX_PATCHES { return Err(CodecError::TooManyPatches); }
    let mut patches = Vec::with_capacity(count);
    for _ in 0..count {
        patches.push(match r.take::<u8>()? {
            0 => Patch::Insert { node: r.take::<WireNode>()?, before: r.optional::<NodeId>()?, text: r.optional::<WireText>()? },
            1 => Patch::Remove { node: r.take()? },
            2 => Patch::Move { node: r.take()?, parent: r.take()?, before: r.optional()? },
            3 => Patch::SetNode { node: r.take()? },
            4 => Patch::SetText { node: r.take()?, text: r.optional()? },
            5 => Patch::SetBehavior(Box::new(r.take::<WireBehavior>()?)),
            6 => Patch::RemoveBehavior { id: r.take()? },
            7 => Patch::Place { node: r.take()?, rect: r.take()? },
            8 => Patch::Answer { gesture: r.take()?, seq: r.take()? },
            9 => Patch::SetTitle(Box::new(r.take()?)),
            _ => return Err(CodecError::Tag),
        });
    }
    if !r.0.is_empty() { return Err(CodecError::TrailingBytes); }
    Ok(Commit { seq, ack_seq, patches })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::program::{WireProgram, NO_NODE};

    #[test]
    fn round_trip_and_truncation() {
        let node = WireNode::new(1, NO_NODE);
        let commit = Commit {
            seq: 12, ack_seq: 4,
            patches: vec![
                Patch::Insert { node, before: None, text: None },
                Patch::SetNode { node },
                Patch::Move { node: 2, parent: 1, before: Some(3) },
                Patch::SetText { node: 2, text: Some(WireText::new(2, "hello", 14.0).0) },
                Patch::Remove { node: 2 },
                Patch::SetBehavior(Box::new(WireBehavior::new(3, 1, 0, WireProgram::from_parts([&[], &[], &[], &[]], &[]).unwrap()))),
                Patch::RemoveBehavior { id: 3 },
                Patch::Place { node: 2, rect: [1.0, 2.0, 3.0, 4.0] },
                Patch::Answer { gesture: 5, seq: 6 },
                Patch::SetTitle(Box::new(WireText::new(NO_NODE, "title", 0.0).0)),
            ],
        };
        let mut bytes = Vec::new();
        encode_commit(&commit, &mut bytes).unwrap();
        let decoded = decode_commit(&bytes).unwrap();
        assert_eq!((decoded.seq, decoded.ack_seq, decoded.patches.len()), (12, 4, 10));
        let mut again = Vec::new();
        encode_commit(&decoded, &mut again).unwrap();
        assert_eq!(bytes, again);
        for n in 0..bytes.len() {
            assert!(decode_commit(&bytes[..n]).is_err());
        }
        bytes.push(0);
        assert!(matches!(decode_commit(&bytes), Err(CodecError::TrailingBytes)));
    }
}
