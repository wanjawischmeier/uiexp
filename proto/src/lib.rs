//! Shared protocol between `renderd` and client apps.
//!
//! Attach flow:
//!   1. the client connects to the UNIX socket at [`socket_path`]
//!   2. renderd creates a *sealed* memfd and sends [`Hello`] + the fd via SCM_RIGHTS
//!   3. the client maps the fd; commits go through the ring in the mapping
//!   4. the socket stays open: EOF says that the peer is gone, a byte from the client wakes
//!      renderd after a commit, and bytes from renderd say why it refused one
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
pub const VERSION: u32 = 20;

pub use caps::EVENT_CAPACITY;
pub use clock::now_ns;
pub use event::{Drag, Event, EventWriter, Waited};
pub use shm::{
    CommitReader, CommitWriter, ContainerBox, Header, Intent, IntentWriter, RingError, Shm, COMMIT_OFFSET,
    EVENT_OFFSET, HEADER_SIZE, REGION_SIZE, SLOT_OFFSET,
};
pub use socket::{peer_cred, recv_fd, recv_hello, send_fd, send_hello, socket_path, Hello};
