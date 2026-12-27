//! App side of a renderd session: attach and send commits.

mod commit;

use proto::scene::CodecError;
use proto::{RingError, Shm};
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
    bytes: Vec<u8>, // encode buffer, reused
}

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
        Ok(Client { stream, shm, session: hello.session_id, next_seq: 1, bytes: Vec::new() })
    }

    pub fn session(&self) -> u64 {
        self.session
    }

    /// Window size in logical px, as last published by renderd.
    pub fn window(&self) -> (u32, u32) {
        self.shm.window()
    }

    /// False once renderd has closed the socket. Never blocks.
    pub fn is_connected(&mut self) -> bool {
        let mut buf = [0u8; 64];
        loop {
            match self.stream.read(&mut buf) {
                Ok(0) => return false,
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => return true,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => return false,
            }
        }
    }
}
