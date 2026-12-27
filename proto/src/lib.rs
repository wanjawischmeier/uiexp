//! Shared protocol between `renderd` and client apps.
//!
//! Attach flow:
//!   1. the client connects to the UNIX socket at [`socket_path`]
//!   2. renderd creates a *sealed* memfd and sends [`Hello`] + the fd via SCM_RIGHTS
//!   3. the client maps the fd; from then on all data flows through the mapping
//!   4. the socket stays open only as a liveness signal (EOF == peer is gone)
//!
//! Trust model: the client can scribble on the shared memory at any time, so renderd
//! never trusts anything it reads from it.

pub mod caps;
pub mod clock;
pub mod event;
pub mod program;
pub mod scene;
pub mod shm;
pub mod socket;

pub const MAGIC: u32 = 0x5244_3031; // "RD01"
pub const VERSION: u32 = 7;

pub use caps::{EVENT_CAPACITY, MAX_RECTS};
pub(crate) use caps::MAX_READ_TRIES;
pub use clock::now_ns;
pub use event::{BehaviorEnded, EndedValue};
pub use shm::{
    CommitConsumer, CommitInfo, CommitProducer, Header, ReadOutcome, Rect, RingError, Scene, Shm, COMMIT_OFFSET, EVENT_OFFSET, HEADER_SIZE, REGION_SIZE,
    SNAP_OFFSET,
};
pub use socket::{peer_cred, recv_fd, recv_hello, send_fd, send_hello, socket_path, Hello};
