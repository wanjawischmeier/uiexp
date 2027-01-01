//! Socket listener: accepts clients, creates one shared-memory region per session, hands the
//! fd over, and reports attach/detach events to the render thread over a channel.
//! The render thread polls that channel with `try_recv`, so it never blocks on IPC.

use log::{debug, error, info, warn};
use crate::{platform::rt::log_memory, scene::Ingest, text::PagePool, window::Window};
use proto::{Hello, Shm};
use std::{
    fs, io,
    io::Read,
    net::Shutdown,
    os::fd::AsRawFd,
    os::unix::net::{UnixListener, UnixStream},
    sync::{mpsc::Sender, Arc},
    thread,
};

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

    let listener = UnixListener::bind(&path)?;
    info!("ipc: listening on {}", path.display());

    thread::Builder::new()
        .name("ipc-accept".into())
        .spawn(move || accept_loop(listener, tx))?;
    Ok(())
}

pub fn cleanup() {
    let path = proto::socket_path();
    match fs::remove_file(&path) {
        Ok(()) => info!("ipc: removed socket {}", path.display()),
        Err(e) => debug!("ipc: could not remove socket {}: {e}", path.display()),
    }
}

fn accept_loop(listener: UnixListener, tx: Sender<IpcEvent>) {
    let mut next_session = 1u64;
    let mut current: Option<UnixStream> = None;
    let pages = PagePool::new();
    let my_uid = unsafe { libc::getuid() };

    for conn in listener.incoming() {
        let stream = match conn {
            Ok(s) => s,
            Err(e) => {
                error!("ipc: accept failed: {e}");
                continue;
            }
        };
        let session = next_session;
        next_session += 1;

        let (pid, uid) = match proto::peer_cred(&stream) {
            Ok((pid, uid, _gid)) => (pid, uid),
            Err(e) => {
                error!("ipc: session {session}: SO_PEERCRED failed: {e}; dropping connection");
                continue;
            }
        };
        info!("ipc: session {session}: connection from pid {pid} uid {uid} (fd {})", stream.as_raw_fd());
        if uid != my_uid {
            warn!("ipc: session {session}: uid {uid} != our uid {my_uid}; rejecting");
            continue;
        }

        // What a window costs is the difference to the line logged when its client goes.
        log_memory(&format!("before session {session} attaches"));

        // Single client for now: the newest connection wins.
        if let Some(old) = current.take() {
            warn!("ipc: session {session} replaces the previous client; closing its connection");
            let _ = old.shutdown(Shutdown::Both);
        }

        match handshake(&stream, session) {
            Ok(shm) => {
                let started = stream.try_clone().and_then(|client| Ingest::spawn(shm.clone(), client));
                let (ingest, inbox) = match started {
                    Ok(pair) => pair,
                    Err(e) => {
                        error!("ipc: session {session}: cannot start scene ingest: {e}");
                        continue;
                    }
                };
                current = stream.try_clone().ok();
                let window = Box::new(Window::new(session, pid, shm, ingest, inbox, &pages));
                if tx.send(IpcEvent::Attached(window)).is_err() {
                    error!("ipc: render thread is gone, stopping accept loop");
                    return;
                }
                let tx2 = tx.clone();
                let spawned = thread::Builder::new()
                    .name(format!("ipc-session-{session}"))
                    .spawn(move || watch(stream, session, tx2));
                if let Err(e) = spawned {
                    error!("ipc: session {session}: cannot spawn watcher thread: {e}");
                }
            }
            Err(e) => error!("ipc: session {session}: handshake failed: {e}"),
        }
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

/// Blocks on the client socket; EOF or an error means the client is gone.
fn watch(mut stream: UnixStream, session: u64, tx: Sender<IpcEvent>) {
    let mut buf = [0u8; 256];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => {
                info!("ipc: session {session}: client closed the connection");
                break;
            }
            Ok(n) => debug!("ipc: session {session}: ignoring {n} unexpected bytes from client"),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                warn!("ipc: session {session}: socket error: {e}");
                break;
            }
        }
    }
    log_memory(&format!("before session {session} is freed"));
    let _ = tx.send(IpcEvent::Detached { session });
}
