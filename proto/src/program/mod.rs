//! Recorded gesture programs: wire types, evaluator and validator.
//!
//! A program is a flat list of fixed-size instructions evaluated in one forward pass.
//! Operands that are registers must refer to *earlier* instructions, so a program is
//! acyclic and every evaluation costs exactly `n_instrs` steps.

mod eval;
mod ops;
mod validate;
mod wire;

pub use crate::caps::{MAX_OPS, MAX_OUTPUTS, MAX_READS, MAX_STARTS};
pub use eval::{eval, EvalInputs};
pub use ops::*;
pub use validate::{validate, validate_vars, Reject};
pub use wire::*;

#[cfg(test)]
mod tests;
