//! Every cap in one place. Rough guesses, to be tuned.

// shared memory
pub const MAX_RECTS: usize = 4096;
pub const EVENT_CAPACITY: usize = 32;
pub(crate) const MAX_READ_TRIES: u32 = 16;

// programs
pub const MAX_OPS: usize = 64;
pub const MAX_STARTS: usize = 8;
pub const MAX_READS: usize = 8;
pub const MAX_OUTPUTS: usize = 8;

// scene
pub const MAX_NODES: usize = 1024;
pub const MAX_PATCHES: usize = 2048;
pub const COMMIT_RING_SLOTS: usize = 8;
pub const COMMIT_SLOT_BYTES: usize = 512 * 1024;
pub const MAX_BEHAVIORS: usize = 8;
pub const MAX_CUTS: usize = 16;
pub const MAX_DEPTH: usize = 64;
pub const MAX_LEASE_NODES: usize = 18;
pub const MAX_TEXTS: usize = 64;
pub const MAX_TEXT_BYTES: usize = 120;
pub const MAX_VARS: usize = 64;
pub const MAX_BINDINGS: usize = 128;
