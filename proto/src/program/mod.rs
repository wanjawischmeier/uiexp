//! Behaviour programs: wire types, validator and evaluator.
//!
//! A program has four phases, each a flat list of fixed-size instructions run in one forward
//! pass. Every instruction fills the register of the same number, counted from the start of
//! its phase, and operands only refer to earlier registers. So a phase has no loops or jumps
//! and costs at most `MAX_OPS` steps. Registers are typed. What has to survive from one
//! phase or frame to the next is kept in a few typed slots.
//!
//! A program only reads the screen through `Host` and only changes it through `Effect`s.

mod eval;
mod ops;
mod validate;
mod wire;

pub use crate::caps::{MAX_OPS, MAX_QUERIES, MAX_SLOTS};
pub use eval::{run, Effect, Host, Slots, Value};
pub use ops::*;
pub use validate::{validate, Reject};
pub use wire::*;

#[cfg(test)]
mod tests;
