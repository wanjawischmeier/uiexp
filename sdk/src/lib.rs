//! App-side SDK: record gesture programs with listener-style code, and build scene snapshots.
//!
//! `Gesture::record` runs your closure ONCE, immediately. Values inside it are placeholders
//! (`Sym`); operators on them append instructions to a tape instead of computing anything.
//! The resulting flat program is what gets shipped to the daemon and evaluated every frame.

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

use proto::scene::{BehaviorReject, SnapReject};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SdkError {
    Program(Reject),
    TooManyNodes,
    TooManyBehaviors,
    Scene(SnapReject),
    Behavior(u32, BehaviorReject), // behavior id
    TooManyTexts,
    TextTooLong(NodeId), // more than MAX_TEXT_BYTES; never silently truncated
    TooManyVars,
    TooManyBindings,
}

#[cfg(test)]
mod tests;
