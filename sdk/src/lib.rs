//! App-side SDK: attach to renderd, send patches, and record behaviours.
//!
//! A phase closure of a behaviour runs ONCE, immediately. Values inside it are placeholders
//! (`Num`, `Bool`, `Node`); operations on them append instructions to a tape instead of
//! computing anything.

mod behavior;
mod client;
mod record;
mod scene;

pub use behavior::*;
pub use client::{Client, ClientError};
pub use record::{Bool, Effects, EmitArgs, Gesture, Handle, Node, Num, Slot};
pub use scene::*;
pub use proto::caps::{MAX_NODES, MAX_REGIONS, MAX_TEXTS, MAX_TEXT_BYTES};
pub use proto::program::{NodeId, Reject, Side, Value, NO_NODE};
pub use proto::scene::Len;
pub use proto::{ContainerBox, Drag, Event, Intent};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SdkError {
    Program(Reject),
    TextTooLong(NodeId), // more than MAX_TEXT_BYTES; never silently truncated. NO_NODE: the title
}

#[cfg(test)]
mod tests;
