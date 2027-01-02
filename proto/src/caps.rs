//! Every cap in one place. Rough guesses, to be tuned.

// shared memory
pub const EVENT_CAPACITY: usize = 32;
pub const COMMIT_RING_BYTES: usize = 64 * 1024; // pinned for every client; a power of two
pub const MAX_COMMIT_BYTES: usize = 512 * 1024; // larger than the ring: sent in pieces

// programs
pub const MAX_OPS: usize = 128; // of all phases together
pub const MAX_SLOTS: usize = 8;
pub const MAX_QUERIES: usize = 8;
pub const MAX_BEHAVIORS: usize = 64; // of one scene
pub const MAX_EDITS: usize = 256; // pending changes of renderd on top of the scene
pub const MAX_INSTANCES: usize = 8; // template instances the app has not acked yet
pub const RESERVED_ID: u32 = 0x8000_0000; // the ids renderd gives to instances start here

// scene
pub const MAX_NODES: usize = 2048;
pub const MAX_PATCHES: usize = 4096;
pub const MAX_DEPTH: usize = 64;
pub const MAX_TEXTS: usize = 256;
pub const MAX_TEXT_BYTES: usize = 120;
pub const MAX_REGIONS: usize = 64;
pub const MAX_PLACED: usize = 8; // app-placed containers
pub const MAX_AREA: f32 = 8.0; // drawn by a window, as a multiple of its size; the rest is left out

// scaffold
pub const MAX_SIZE: f32 = 1.0e6; // any length, logical px
pub const MIN_WEIGHT: f32 = 0.01; // weight 0 (fixed size) is also allowed
pub const MAX_WEIGHT: f32 = 100.0;
