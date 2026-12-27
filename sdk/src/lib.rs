//! App-side SDK: attach to renderd, send patches, and record gesture programs.
//!
//! `Gesture::record` runs your closure ONCE, immediately. Values inside it are placeholders
//! (`Sym`); operators on them append instructions to a tape instead of computing anything.

mod behavior;
mod client;
mod record;
mod scene;

pub use behavior::*;
pub use client::{Client, ClientError};
pub use record::{Gesture, Sym};
pub use scene::*;
pub use proto::program::{NodeId, Prop, Reject, RectField, NO_NODE};
pub use proto::scene::Len;
pub use proto::BehaviorEnded;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SdkError {
    Program(Reject),
    TextTooLong(NodeId), // more than MAX_TEXT_BYTES; never silently truncated
}

#[cfg(test)]
mod tests;
