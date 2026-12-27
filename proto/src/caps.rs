//! Every cap in one place. Rough guesses, to be tuned.

// shared memory
pub const EVENT_CAPACITY: usize = 32;
pub const COMMIT_RING_SLOTS: usize = 8;
pub const COMMIT_SLOT_BYTES: usize = 512 * 1024;

// programs
pub const MAX_OPS: usize = 64;
pub const MAX_STARTS: usize = 8;
pub const MAX_READS: usize = 8;
pub const MAX_OUTPUTS: usize = 8;

// scene
pub const MAX_NODES: usize = 1024;
pub const MAX_PATCHES: usize = 2048;
pub const MAX_DEPTH: usize = 64;
pub const MAX_TEXTS: usize = 64;
pub const MAX_TEXT_BYTES: usize = 120;
pub const MAX_VARS: usize = 64;
pub const MAX_REGIONS: usize = 64;

// scaffold
pub const MAX_SIZE: f32 = 1.0e6; // any length, logical px
pub const MIN_WEIGHT: f32 = 0.01; // weight 0 (fixed size) is also allowed
pub const MAX_WEIGHT: f32 = 100.0;
