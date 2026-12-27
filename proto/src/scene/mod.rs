//! Scene snapshot: node tree + behaviors. Everything is fixed-size `Pod`, and the daemon
//! treats it as untrusted: `SceneIndex::build` validates the tree, `resolve_behavior`
//! the programs.

mod behavior;
mod binding;
mod codec;
mod index;
mod node;
mod patch;
mod scope; // temporary: goes away with the island
mod text;
mod validate;

pub use crate::caps::{
    MAX_BEHAVIORS, MAX_BINDINGS, MAX_CUTS, MAX_DEPTH, MAX_LEASE_NODES, MAX_NODES, MAX_TEXTS,
    MAX_TEXT_BYTES, MAX_VARS,
};
pub use crate::shm::SnapMeta;
pub use behavior::*;
pub use binding::*;
pub use codec::{decode_commit, encode_commit, CodecError};
pub use index::*;
pub use node::*;
pub use patch::*;
pub use scope::{resolve_scope, Cut, Demotion, Scope, ScopeReject};
pub use text::*;
pub use validate::*;

use bytemuck::{Pod, Zeroable};

#[cfg(test)]
use crate::{
    program::{NodeId, Reject, WireProgram, NO_NODE},
    shm::{ReadOutcome, Shm},
};
#[cfg(test)]
use scope::expand_scope;
#[cfg(test)]
mod tests;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct SceneSnapshot {
    pub ack_seq: u64, // last BehaviorEnded seq the app has processed
    pub n_nodes: u32,
    pub n_behaviors: u32,
    pub n_texts: u32,
    pub n_vars: u32,
    pub n_bindings: u32,
    pub _pad: u32,
    pub nodes: [WireNode; MAX_NODES],
    pub behaviors: [WireBehavior; MAX_BEHAVIORS],
    pub texts: [WireText; MAX_TEXTS],
    pub vars: [WireVar; MAX_VARS],
    pub bindings: [WireBinding; MAX_BINDINGS],
}

impl SceneSnapshot {
    pub fn boxed() -> Box<SceneSnapshot> {
        Box::new(Zeroable::zeroed())
    }
    pub fn nodes(&self) -> &[WireNode] {
        &self.nodes[..(self.n_nodes as usize).min(MAX_NODES)]
    }
    pub fn behaviors(&self) -> &[WireBehavior] {
        &self.behaviors[..(self.n_behaviors as usize).min(MAX_BEHAVIORS)]
    }
    pub fn texts(&self) -> &[WireText] {
        &self.texts[..(self.n_texts as usize).min(MAX_TEXTS)]
    }
    pub fn vars(&self) -> &[WireVar] {
        &self.vars[..(self.n_vars as usize).min(MAX_VARS)]
    }
    pub fn bindings(&self) -> &[WireBinding] {
        &self.bindings[..(self.n_bindings as usize).min(MAX_BINDINGS)]
    }
}
