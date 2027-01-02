//! One thread for everything between renderd and its clients: it accepts them, creates one
//! shared-memory region for each, hands the fd over, applies their commits and notices when
//! they go. The render thread hears of attach and detach over a channel that it polls with
//! `try_recv`, so it never blocks on IPC.
//!
//! The thread sleeps until a socket has something. Clients write a byte to theirs if they
//! commit while it may be asleep; what the byte is does not matter.

mod epoll;

use crate::{
    platform::rt::log_memory,
    scene::{Ingest, ScenePublisher},
    text::{PagePool, WindowText},
    window::Window,
};
use epoll::Epoll;
use log::{debug, error, info, warn};
use proto::{Hello, Shm};
use std::{
    fs, io,
    io::{Read, Write},
    os::fd::AsRawFd,
    os::unix::net::{UnixListener, UnixStream},
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{mpsc::Sender, Arc},
    thread,
    time::Duration,
};

const LISTENER: u64 = 0; // the token of the listener; clients have their session, from 1 on
const COLLECT: Duration = Duration::from_millis(100); // between attempts to free old scenes

pub enum IpcEvent {
    Attached(Box<Window>),
    Detached { session: u64 },
}

pub fn start(tx: Sender<IpcEvent>) -> io::Result<()> {
    let path = proto::socket_path();

    if UnixStream::connect(&path).is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AddrInUse,
            format!("another renderd is already listening on {}", path.display()),
        ));
    }
    if path.exists() {
        warn!("ipc: removing stale socket {}", path.display());
        fs::remove_file(&path)?;
    }

    let server = Server::new(UnixListener::bind(&path)?, tx)?;
    info!("ipc: listening on {}", path.display());
    thread::Builder::new().name("ipc".into()).spawn(move || server.run())?;
    Ok(())
}

pub fn cleanup() {
    let path = proto::socket_path();
    match fs::remove_file(&path) {
        Ok(()) => info!("ipc: removed socket {}", path.display()),
        Err(e) => debug!("ipc: could not remove socket {}: {e}", path.display()),
    }
}

struct Client {
    session: u64,
    stream: Arc<UnixStream>, // closing it tells the client; the fd must not be duplicated
    ingest: Ingest,
    active: bool, // there may be something in its ring
}

struct Server {
    listener: UnixListener,
    epoll: Epoll,
    tx: Sender<IpcEvent>,
    pages: Arc<PagePool>,
    clients: Vec<Client>,
    closing: Vec<ScenePublisher>, // of clients that are gone, while their scenes are in use
    next_session: u64,
}

impl Server {
    fn new(listener: UnixListener, tx: Sender<IpcEvent>) -> io::Result<Server> {
        listener.set_nonblocking(true)?;
        let epoll = Epoll::new()?;
        epoll.add(&listener, LISTENER)?;
        let (clients, closing) = (Vec::new(), Vec::new());
        Ok(Server { listener, epoll, tx, pages: PagePool::new(), clients, closing, next_session: 1 })
    }

    fn run(mut self) {
        let mut ready = Vec::new();
        loop {
            let uncollected = self.collect();
            let timeout = if self.clients.iter().any(|c| c.active) {
                Some(Duration::ZERO)
            } else {
                uncollected.then_some(COLLECT)
            };
            if let Err(e) = self.epoll.wait(timeout, &mut ready) {
                error!("ipc: epoll failed, stopping: {e}");
                return;
            }
            for &token in &ready {
                if token == LISTENER {
                    self.accept();
                } else {
                    self.read(token);
                }
            }
            self.take_turns();
        }
    }

    /// Free scenes that are no longer in use. True if there are more to wait for.
    fn collect(&mut self) -> bool {
        self.closing.retain_mut(|publisher| {
            publisher.collect();
            publisher.held() > 0
        });
        let mut more = !self.closing.is_empty();
        for client in &mut self.clients {
            more |= client.ingest.collect();
        }
        more
    }

    /// One commit of each client that has any. A bad client must not stop the others, so even
    /// a panic only costs the one that caused it.
    fn take_turns(&mut self) {
        let mut i = 0;
        while i < self.clients.len() {
            let client = &mut self.clients[i];
            if client.active {
                let step = catch_unwind(AssertUnwindSafe(|| client.ingest.step()));
                match step.unwrap_or_else(|_| Err("renderd panicked on a commit".into())) {
                    Ok(more) => client.active = more,
                    Err(why) => {
                        warn!("ipc: session {}: {why}", client.session);
                        // best effort: the client may be gone already
                        let _ = (&*client.stream).write_all(why.as_bytes());
                        self.close(i);
                        continue;
                    }
                }
            }
            i += 1;
        }
    }

    /// A client rang, or is gone.
    fn read(&mut self, session: u64) {
        let Some(i) = self.clients.iter().position(|c| c.session == session) else { return };
        let client = &mut self.clients[i];
        let mut buf = [0u8; 256];
        match (&*client.stream).read(&mut buf) {
            Ok(0) => {
                info!("ipc: session {session}: client closed the connection");
                self.close(i);
            }
            Ok(_) => client.active = true,
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {}
            Err(e) => {
                warn!("ipc: session {session}: socket error: {e}");
                self.close(i);
            }
        }
    }

    fn close(&mut self, i: usize) {
        let Client { session, ingest, .. } = self.clients.remove(i);
        log_memory(&format!("before session {session} is freed"));
        self.closing.push(ingest.close());
        let _ = self.tx.send(IpcEvent::Detached { session });
    }

    fn accept(&mut self) {
        match self.listener.accept() {
            Ok((stream, _)) => {
                let session = self.next_session;
                self.next_session += 1;
                if let Err(e) = self.attach(stream, session) {
                    error!("ipc: session {session}: cannot attach: {e}");
                }
            }
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {}
            Err(e) => {
                error!("ipc: accept failed: {e}");
                thread::sleep(Duration::from_millis(10)); // it would be reported again at once
            }
        }
    }

    fn attach(&mut self, mut stream: UnixStream, session: u64) -> io::Result<()> {
        let (pid, uid, _gid) = proto::peer_cred(&stream)?;
        info!("ipc: session {session}: connection from pid {pid} uid {uid} (fd {})", stream.as_raw_fd());
        let my_uid = unsafe { libc::getuid() };
        if uid != my_uid {
            warn!("ipc: session {session}: uid {uid} != our uid {my_uid}; rejecting");
            return Ok(());
        }

        // What a window costs is the difference to the line logged when its client goes.
        log_memory(&format!("before session {session} attaches"));
        stream.set_nonblocking(true)?;
        let shm = handshake(&stream, session)?;
        let Some(text) = WindowText::new(&self.pages) else {
            warn!("ipc: session {session}: no room for another window; rejecting");
            return stream.write_all(b"no room for another window");
        };
        self.epoll.add(&stream, session)?;
        let stream = Arc::new(stream);

        let (ingest, inbox, newest_drag) = Ingest::new(shm.clone());
        let window = Box::new(Window::new(session, pid, shm, Arc::downgrade(&stream), newest_drag, inbox, text));
        let _ = self.tx.send(IpcEvent::Attached(window));
        // It can commit before we first look, and does not ring before we have.
        self.clients.push(Client { session, stream, ingest, active: true });
        Ok(())
    }
}

fn handshake(stream: &UnixStream, session: u64) -> io::Result<Arc<Shm>> {
    let (shm, fd) = Shm::create()?;
    let hello = Hello {
        magic: proto::MAGIC,
        version: proto::VERSION,
        region_size: proto::REGION_SIZE as u64,
        session_id: session,
    };
    proto::send_hello(stream, &hello, fd.as_raw_fd())?;
    info!(
        "ipc: session {session}: handshake done, sent hello + memfd ({} bytes, version {})",
        proto::REGION_SIZE,
        proto::VERSION
    );
    // `fd` is dropped here: the client now owns its own duplicate, we keep the mapping.
    Ok(Arc::new(shm))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::{
        scene::{encode_commit, Commit},
        CommitWriter,
    };
    use std::{sync::mpsc, time::Instant};

    const PATIENCE: Duration = Duration::from_secs(5);

    fn commit(stream: &mut UnixStream, shm: &Shm, writer: &mut CommitWriter, bytes: &[u8]) {
        writer.start(bytes);
        assert!(writer.flush(shm).unwrap());
        if writer.must_ring(shm) {
            stream.write_all(&[0]).unwrap();
        }
    }

    #[test]
    fn commits_wake_the_thread_and_a_bad_client_does_not_stop_it() {
        let path = std::env::temp_dir().join(format!("renderd-test-{}.sock", std::process::id()));
        let _ = fs::remove_file(&path);
        let (tx, rx) = mpsc::channel();
        let server = Server::new(UnixListener::bind(&path).unwrap(), tx).unwrap();
        thread::spawn(move || server.run());

        for session in 1..3 {
            let mut stream = UnixStream::connect(&path).unwrap();
            stream.set_read_timeout(Some(PATIENCE)).unwrap();
            let (hello, fd) = proto::recv_hello(&stream).unwrap();
            assert_eq!(hello.session_id, session);
            let (shm, mut writer) = (Shm::from_fd(fd).unwrap(), CommitWriter::default());
            let Ok(IpcEvent::Attached(mut window)) = rx.recv_timeout(PATIENCE) else { panic!("not attached") };

            // the pauses let the thread fall asleep
            let mut bytes = Vec::new();
            for seq in 1..4 {
                thread::sleep(Duration::from_millis(20));
                encode_commit(&Commit { seq, ack_seq: 0, patches: vec![] }, &mut bytes).unwrap();
                commit(&mut stream, &shm, &mut writer, &bytes);
                let started = Instant::now();
                while window.seq < seq {
                    assert!(started.elapsed() < PATIENCE, "commit {seq} did not arrive");
                    thread::sleep(Duration::from_millis(1));
                    window.take_scene(Instant::now(), &mut Default::default());
                }
            }

            commit(&mut stream, &shm, &mut writer, b"nonsense");
            assert!(matches!(rx.recv_timeout(PATIENCE), Ok(IpcEvent::Detached { session: s }) if s == session));
            let mut why = [0u8; 256];
            let n = stream.read(&mut why).unwrap();
            assert!(why[..n].starts_with(b"commit decode failed"));
        }

        // the user closes a window whose app does not answer
        let mut stream = UnixStream::connect(&path).unwrap();
        stream.set_read_timeout(Some(PATIENCE)).unwrap();
        proto::recv_hello(&stream).unwrap();
        let Ok(IpcEvent::Attached(window)) = rx.recv_timeout(PATIENCE) else { panic!("not attached") };
        window.disconnect();
        assert!(matches!(rx.recv_timeout(PATIENCE), Ok(IpcEvent::Detached { session: 3 })));
        let mut why = String::new();
        stream.read_to_string(&mut why).unwrap();
        assert_eq!(why, "closed by the user");
        let _ = fs::remove_file(&path);
    }
}
