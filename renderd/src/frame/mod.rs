//! Per-frame work of the render thread.

mod cache;
mod compose;
mod deadline;
mod ladder;
#[cfg(test)]
pub mod stage;
mod stats;
mod view;

pub use cache::RegionCache;
pub use compose::{compose, Painted, Scratch};
pub use deadline::Deadline;
pub use ladder::Quiet;
pub use stats::{Stats, RUNGS};
pub use view::View;
