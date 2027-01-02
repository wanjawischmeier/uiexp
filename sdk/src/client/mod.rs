//! App side of a renderd session: attach and send commits.

mod commit;

use proto::scene::CodecError;
use proto::{CommitWriter, Event, Intent, RingError, Shm, Waited};
use std::{
    io::{self, ErrorKind, Read},
    os::unix::net::UnixStream,
    path::Path,
    time::Duration,
};

use crate::SdkError;

#[derive(Debug)]
pub enum ClientError {
    Io(io::Error),
    Version(u32), // renderd's protocol version
    Patch(SdkError),
    Encode(CodecError),
    Ring(RingError),
}

impl From<io::Error> for ClientError {
    fn from(e: io::Error) -> ClientError {
        ClientError::Io(e)
    }
}

pub struct Client {
    stream: UnixStream,
    shm: Shm,
    session: u64,
    next_seq: u64,
    ack: u64,          // events up to this seq are dealt with
    acked: u64,        // and what the last commit said
    writer: CommitWriter,
    bytes: Vec<u8>,    // encode buffer, reused
    rejected: Vec<u8>, // what renderd said before it closed the connection
    intent_seen: u64,   // version of the latest-wins slot last read
    waited: Waited,     // what last ended a wait
}

const MAX_REASON: usize = 512;

impl Client {
    pub fn connect() -> Result<Client, ClientError> {
        Client::connect_to(&proto::socket_path())
    }

    pub fn connect_to(path: &Path) -> Result<Client, ClientError> {
        let stream = UnixStream::connect(path)?;
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        let (hello, fd) = proto::recv_hello(&stream)?;
        if hello.version != proto::VERSION {
            return Err(ClientError::Version(hello.version));
        }
        let shm = Shm::from_fd(fd)?;
        stream.set_nonblocking(true)?;
        Ok(Client::new(stream, shm, hello.session_id))
    }

    fn new(stream: UnixStream, shm: Shm, session: u64) -> Client {
        Client {
            stream,
            shm,
            session,
            next_seq: 1,
            ack: 0,
            acked: 0,
            writer: CommitWriter::default(),
            bytes: Vec::new(),
            rejected: Vec::new(),
            intent_seen: 0,
            waited: Waited::default(),
        }
    }

    pub fn session(&self) -> u64 {
        self.session
    }

    /// Window size in logical px, as last published by renderd.
    pub fn window(&self) -> (u32, u32) {
        self.shm.window()
    }

    /// The behaviours that ended since the last call. Never blocks.
    pub fn events(&mut self) -> Vec<Event> {
        self.shm.take_events()
    }

    /// What there is to place, if that changed since the last call. Only the latest value is
    /// kept. Never blocks.
    pub fn intent(&mut self) -> Option<Intent> {
        self.shm.read_intent(&mut self.intent_seen)
    }

    /// Like `events`, but waits up to `timeout` for one, for a new `intent` or for the user
    /// asking to close the window. It may return early with none.
    pub fn wait_events(&mut self, timeout: Duration) -> Vec<Event> {
        self.shm.wait_events(timeout, &mut self.waited);
        self.shm.take_events()
    }

    /// Whether the user wants to close the window, until `refuse_close`. To close it, drop the
    /// client. An app that does neither for a while can be disconnected by the user.
    pub fn close_requested(&self) -> bool {
        self.shm.asked_to_close()
    }

    /// Keep the window for now, for example to ask about unsaved changes.
    pub fn refuse_close(&mut self) {
        self.shm.refuse_to_close();
    }

    /// The app's scene now reflects all events up to `seq`: with the next commit, its values
    /// show again over what those behaviours changed.
    pub fn ack(&mut self, seq: u64) {
        self.ack = self.ack.max(seq);
    }

    /// Why renderd disconnected, if it refused a commit or the user closed the window.
    pub fn rejection(&mut self) -> Option<String> {
        self.is_connected();
        (!self.rejected.is_empty()).then(|| String::from_utf8_lossy(&self.rejected).into_owned())
    }

    /// False once renderd has closed the socket. Never blocks.
    pub fn is_connected(&mut self) -> bool {
        let mut buf = [0u8; 64];
        loop {
            match self.stream.read(&mut buf) {
                Ok(0) => return false,
                Ok(n) => {
                    let room = MAX_REASON.saturating_sub(self.rejected.len());
                    self.rejected.extend_from_slice(&buf[..n.min(room)]);
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => return true,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => return false,
            }
        }
    }
}
