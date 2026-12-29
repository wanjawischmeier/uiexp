//! Recording: the closure of each phase runs once, on placeholder values, and every
//! operation on them appends an instruction.

mod gesture;
pub(crate) mod tape;
mod values;

pub use gesture::{Effects, EmitArgs, Gesture};
pub use values::{Bool, Handle, Node, Num, Slot};
