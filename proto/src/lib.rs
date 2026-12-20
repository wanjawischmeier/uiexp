//! Shared protocol between `renderd` and client apps.
//!
//! Attach flow:
//!   1. the client connects to the UNIX socket at [`socket_path`]
//!   2. renderd creates a *sealed* memfd and sends [`Hello`] + the fd via SCM_RIGHTS
//!   3. the client maps the fd; from then on all data flows through the mapping:
//!        client  -> renderd : the scene (list of rects), protected by a seqlock
//!        renderd -> client  : window size, mouse state, frame counter (plain atomics)
//!   4. the socket stays open only as a liveness signal (EOF == peer is gone)
//!
//! Trust model: the client can scribble on the shared memory at any time, so renderd
//! never trusts anything it reads from it: counts are clamped, the seqlock reader has a
//! bounded number of retries, and the memfd is sealed against shrinking (a client that
//! truncated the file would otherwise SIGBUS the daemon).

use bytemuck::{Pod, Zeroable};
use log::{debug, warn};
use memmap2::{MmapMut, MmapOptions};
use std::{
    ffi::CString,
    fs::File,
    io,
    mem::size_of,
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    os::unix::net::UnixStream,
    path::PathBuf,
    ptr,
    sync::atomic::{fence, AtomicU32, AtomicU64, Ordering},
};

pub mod program;
pub mod scene;

pub const MAGIC: u32 = 0x5244_3031; // "RD01"
pub const VERSION: u32 = 6;
pub const MAX_RECTS: usize = 4096;
pub const HEADER_SIZE: usize = size_of::<Header>();
pub const SNAP_OFFSET: usize = HEADER_SIZE + MAX_RECTS * size_of::<Rect>();
pub const EVENT_OFFSET: usize = SNAP_OFFSET + size_of::<scene::SceneSnapshot>();
pub const EVENT_CAPACITY: usize = 32;
pub const REGION_SIZE: usize = EVENT_OFFSET + EVENT_CAPACITY * size_of::<BehaviorEnded>();
const MAX_READ_TRIES: u32 = 16;

// ---------------------------------------------------------------------------------------
// Data layout
// ---------------------------------------------------------------------------------------

/// A filled rectangle in logical pixels, colour is non-premultiplied sRGB-as-authored RGBA.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub color: [f32; 4],
    pub radius: f32,
    pub border_width: f32,
    pub border_color: [f32; 4],
}

#[repr(C)]
pub struct Header {
    pub magic: u32,
    pub version: u32,
    pub max_rects: u32,
    pub _pad0: u32,
    // ---- client -> renderd, guarded by `seq` (seqlock) ----
    pub seq: AtomicU64,
    pub generation: AtomicU64,
    pub commit_ns: AtomicU64, // CLOCK_MONOTONIC at commit time
    pub rect_count: AtomicU32,
    pub _pad1: u32,
    // ---- renderd -> client, plain atomics ----
    pub win_w: AtomicU32, // logical px
    pub win_h: AtomicU32,
    pub mouse_x: AtomicU32, // f32 bits, logical px
    pub mouse_y: AtomicU32,
    pub mouse_buttons: AtomicU32, // bit0 left, bit1 right, bit2 middle
    pub _pad2: u32,
    pub frames_presented: AtomicU64,
    // second seqlock for the scene snapshot (node tree + behaviors)
    pub snap_seq: AtomicU64,
    pub snap_generation: AtomicU64,
    pub snap_commit_ns: AtomicU64,
    pub ended_seq: AtomicU64,
    pub ended_id: AtomicU32,
    pub dropped_frames: AtomicU32,
    pub fps_milli: AtomicU32,
    pub _reserved: u32,
}

const _: () = assert!(size_of::<Header>() == 128);
const _: () = assert!(size_of::<Rect>() == 56);

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
pub struct EndedValue { pub node: u32, pub prop: u8, pub _pad: [u8; 3], pub value: f32 }

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct BehaviorEnded { pub seq: u64, pub id: u32, pub n_values: u32, pub values: [EndedValue; 8] }

impl Header {
    fn new() -> Header {
        Header {
            magic: MAGIC,
            version: VERSION,
            max_rects: MAX_RECTS as u32,
            _pad0: 0,
            seq: AtomicU64::new(0),
            generation: AtomicU64::new(0),
            commit_ns: AtomicU64::new(0),
            rect_count: AtomicU32::new(0),
            _pad1: 0,
            win_w: AtomicU32::new(0),
            win_h: AtomicU32::new(0),
            mouse_x: AtomicU32::new(0),
            mouse_y: AtomicU32::new(0),
            mouse_buttons: AtomicU32::new(0),
            _pad2: 0,
            frames_presented: AtomicU64::new(0),
            snap_seq: AtomicU64::new(0),
            snap_generation: AtomicU64::new(0),
            snap_commit_ns: AtomicU64::new(0),
            ended_seq: AtomicU64::new(0),
            ended_id: AtomicU32::new(0),
            dropped_frames: AtomicU32::new(0),
            fps_milli: AtomicU32::new(0),
            _reserved: 0,
        }
    }
}

/// Local (non-shared) copy of a scene snapshot.
pub struct Scene {
    pub generation: u64,
    pub commit_ns: u64,
    pub rects: Vec<Rect>,
}

impl Scene {
    pub fn new() -> Self {
        Scene { generation: 0, commit_ns: 0, rects: Vec::with_capacity(MAX_RECTS) }
    }
}

impl Default for Scene {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadOutcome {
    /// Nothing new since `last_gen`.
    Unchanged,
    /// `out` now holds a new consistent snapshot.
    Updated,
    /// Gave up after bounded retries (writer mid-commit or hostile); keep the old scene.
    Torn,
}

#[derive(Debug, Clone, Copy)]
pub struct CommitInfo {
    pub generation: u64,
    pub rects: usize,
    pub truncated: bool,
}

// ---------------------------------------------------------------------------------------
// Shared memory region
// ---------------------------------------------------------------------------------------

pub struct Shm {
    _map: MmapMut,
    base: *mut u8,
}

// The mapping is plain shared memory accessed through atomics / volatile copies.
unsafe impl Send for Shm {}
unsafe impl Sync for Shm {}

impl Shm {
    /// renderd side: create a fresh sealed memfd + mapping. Returns the fd to hand to the client.
    pub fn create() -> io::Result<(Shm, OwnedFd)> {
        let name = CString::new("renderd-scene").unwrap();
        let raw = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING) };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        let file = File::from(fd.try_clone()?);
        file.set_len(REGION_SIZE as u64)?;

        let seals = libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_SEAL;
        if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_ADD_SEALS, seals) } < 0 {
            return Err(io::Error::last_os_error());
        }

        let mut map = unsafe { MmapOptions::new().len(REGION_SIZE).map_mut(&file)? };
        let base = map.as_mut_ptr();
        unsafe { ptr::write(base as *mut Header, Header::new()) };
        debug!("shm created: {} bytes at {:p}, sealed against shrink/grow", REGION_SIZE, base);
        Ok((Shm { _map: map, base }, fd))
    }

    /// Client side: map the fd we received from renderd.
    pub fn from_fd(fd: OwnedFd) -> io::Result<Shm> {
        let seals = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GET_SEALS) };
        let file = File::from(fd);
        let len = file.metadata()?.len() as usize;
        debug!("received fd: size {} bytes, seals {:#x}", len, seals);
        if len < REGION_SIZE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("shared region too small: {len} < {REGION_SIZE}"),
            ));
        }
        let mut map = unsafe { MmapOptions::new().len(REGION_SIZE).map_mut(&file)? };
        let base = map.as_mut_ptr();
        let h = unsafe { &*(base as *const Header) };
        if h.magic != MAGIC || h.version != VERSION || h.max_rects as usize != MAX_RECTS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "bad header: magic {:#x} version {} max_rects {}",
                    h.magic, h.version, h.max_rects
                ),
            ));
        }
        debug!("shm mapped: {} bytes at {:p}", REGION_SIZE, base);
        Ok(Shm { _map: map, base })
    }

    pub fn header(&self) -> &Header {
        unsafe { &*(self.base as *const Header) }
    }

    fn rects_ptr(&self) -> *mut Rect {
        unsafe { self.base.add(HEADER_SIZE) as *mut Rect }
    }

    // ---- client -> renderd ----

    /// Publish a new scene. Wait-free; single writer only.
    ///
    /// Seqlock: seq is odd while writing. Payload accesses are volatile because another
    /// process reads them concurrently; a torn read is detected and discarded by the reader.
    pub fn commit(&self, rects: &[Rect]) -> CommitInfo {
        let h = self.header();
        let n = rects.len().min(MAX_RECTS);
        let seq = h.seq.load(Ordering::Relaxed) & !1;

        h.seq.store(seq.wrapping_add(1), Ordering::Relaxed);
        fence(Ordering::Release);

        let dst = self.rects_ptr();
        for (i, r) in rects[..n].iter().enumerate() {
            unsafe { ptr::write_volatile(dst.add(i), *r) };
        }
        h.rect_count.store(n as u32, Ordering::Relaxed);
        let generation = h.generation.load(Ordering::Relaxed) + 1;
        h.generation.store(generation, Ordering::Relaxed);
        h.commit_ns.store(now_ns(), Ordering::Relaxed);

        h.seq.store(seq.wrapping_add(2), Ordering::Release);
        CommitInfo { generation, rects: n, truncated: rects.len() > n }
    }

    /// renderd side: copy the latest consistent scene into `out`, if newer than `last_gen`.
    /// Never blocks; gives up after `MAX_READ_TRIES` attempts. Returns (outcome, retries).
    pub fn read_scene(&self, last_gen: u64, out: &mut Scene) -> (ReadOutcome, u32) {
        let h = self.header();
        let mut retries = 0;
        for _ in 0..MAX_READ_TRIES {
            let s1 = h.seq.load(Ordering::Acquire);
            if s1 & 1 == 1 {
                retries += 1;
                std::hint::spin_loop();
                continue;
            }
            let generation = h.generation.load(Ordering::Relaxed);
            if generation == last_gen {
                return (ReadOutcome::Unchanged, retries);
            }
            let n = (h.rect_count.load(Ordering::Relaxed) as usize).min(MAX_RECTS);
            let commit_ns = h.commit_ns.load(Ordering::Relaxed);

            out.rects.clear();
            let src = self.rects_ptr() as *const Rect;
            for i in 0..n {
                out.rects.push(unsafe { ptr::read_volatile(src.add(i)) });
            }

            fence(Ordering::Acquire);
            let s2 = h.seq.load(Ordering::Relaxed);
            if s1 == s2 {
                out.generation = generation;
                out.commit_ns = commit_ns;
                return (ReadOutcome::Updated, retries);
            }
            retries += 1;
        }
        (ReadOutcome::Torn, retries)
    }

    // ---- renderd -> client ----

    pub fn set_window(&self, w: u32, h: u32) {
        let hd = self.header();
        hd.win_w.store(w, Ordering::Relaxed);
        hd.win_h.store(h, Ordering::Relaxed);
    }

    pub fn window(&self) -> (u32, u32) {
        let hd = self.header();
        (hd.win_w.load(Ordering::Relaxed), hd.win_h.load(Ordering::Relaxed))
    }

    /// Publish a completion into this client's bounded, sequence-indexed event ring.
    pub fn publish_behavior_ended(&self, seq: u64, id: u32, values: &[(program::NodeId, u8, f32)]) {
        let h = self.header();
        let mut event = BehaviorEnded::zeroed();
        event.seq = seq;
        event.id = id;
        event.n_values = values.len().min(event.values.len()) as u32;
        for (i, (node, prop, value)) in values.iter().take(event.values.len()).enumerate() {
            event.values[i] = EndedValue { node: *node, prop: *prop, _pad: [0; 3], value: *value };
        }
        let words: &[u64] = bytemuck::cast_slice(bytemuck::bytes_of(&event));
        let dst = unsafe { self.base.add(EVENT_OFFSET + (seq as usize % EVENT_CAPACITY) * size_of::<BehaviorEnded>()) as *mut u64 };
        for (i, word) in words.iter().enumerate() { unsafe { ptr::write_volatile(dst.add(i), *word) }; }
        h.ended_id.store(id, Ordering::Relaxed);
        h.ended_seq.store(seq, Ordering::Release);
    }

    pub fn behavior_ended_since(&self, last_seq: u64) -> Vec<BehaviorEnded> {
        let h = self.header();
        let latest = h.ended_seq.load(Ordering::Acquire);
        let first = last_seq.saturating_add(1).max(latest.saturating_sub(EVENT_CAPACITY as u64 - 1));
        (first..=latest).filter_map(|seq| {
            let src = unsafe { self.base.add(EVENT_OFFSET + (seq as usize % EVENT_CAPACITY) * size_of::<BehaviorEnded>()) as *const u64 };
            let mut event = BehaviorEnded::zeroed();
            let dst: &mut [u64] = bytemuck::cast_slice_mut(bytemuck::bytes_of_mut(&mut event));
            for (i, word) in dst.iter_mut().enumerate() { *word = unsafe { ptr::read_volatile(src.add(i)) }; }
            (event.seq == seq).then_some(event)
        }).collect()
    }

    pub fn set_mouse(&self, x: f32, y: f32, buttons: u32) {
        let hd = self.header();
        hd.mouse_x.store(x.to_bits(), Ordering::Relaxed);
        hd.mouse_y.store(y.to_bits(), Ordering::Relaxed);
        hd.mouse_buttons.store(buttons, Ordering::Relaxed);
    }

    pub fn mouse(&self) -> (f32, f32, u32) {
        let hd = self.header();
        (
            f32::from_bits(hd.mouse_x.load(Ordering::Relaxed)),
            f32::from_bits(hd.mouse_y.load(Ordering::Relaxed)),
            hd.mouse_buttons.load(Ordering::Relaxed),
        )
    }
}

// ---------------------------------------------------------------------------------------
// Clock
// ---------------------------------------------------------------------------------------

/// CLOCK_MONOTONIC in nanoseconds; shared by all processes on the machine.
pub fn now_ns() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

// ---------------------------------------------------------------------------------------
// Socket handshake
// ---------------------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct Hello {
    pub magic: u32,
    pub version: u32,
    pub region_size: u64,
    pub session_id: u64,
}

/// `$RENDERD_SOCKET`, else `$XDG_RUNTIME_DIR/renderd.sock`, else `/tmp/renderd-<uid>.sock`.
pub fn socket_path() -> PathBuf {
    if let Some(p) = std::env::var_os("RENDERD_SOCKET") {
        return PathBuf::from(p);
    }
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") {
        return PathBuf::from(dir).join("renderd.sock");
    }
    PathBuf::from(format!("/tmp/renderd-{}.sock", unsafe { libc::getuid() }))
}

/// (pid, uid, gid) of the process on the other end, via SO_PEERCRED.
pub fn peer_cred(sock: &UnixStream) -> io::Result<(i32, u32, u32)> {
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = size_of::<libc::ucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            sock.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut cred as *mut _ as *mut libc::c_void,
            &mut len,
        )
    };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((cred.pid, cred.uid, cred.gid))
}

pub fn send_hello(sock: &UnixStream, hello: &Hello, fd: RawFd) -> io::Result<()> {
    send_fd(sock, fd, bytemuck::bytes_of(hello))
}

pub fn recv_hello(sock: &UnixStream) -> io::Result<(Hello, OwnedFd)> {
    let mut buf = [0u8; size_of::<Hello>()];
    let (n, fd) = recv_fd(sock, &mut buf)?;
    if n == 0 {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "renderd closed the connection"));
    }
    if n != buf.len() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("short hello: {n} bytes")));
    }
    let fd = fd.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "hello carried no fd"))?;
    let hello: Hello = bytemuck::pod_read_unaligned(&buf);
    if hello.magic != MAGIC {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("bad hello magic {:#x}", hello.magic)));
    }
    Ok((hello, fd))
}

/// Send `payload` plus one file descriptor (SCM_RIGHTS) over a UNIX stream socket.
pub fn send_fd(sock: &UnixStream, fd: RawFd, payload: &[u8]) -> io::Result<()> {
    unsafe {
        let mut iov = libc::iovec { iov_base: payload.as_ptr() as *mut libc::c_void, iov_len: payload.len() };
        let mut cmsg_buf = [0u64; 8]; // 8-byte aligned, plenty for one fd
        let space = libc::CMSG_SPACE(size_of::<RawFd>() as u32) as usize;
        assert!(space <= size_of_val(&cmsg_buf));

        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = cmsg_buf.as_mut_ptr() as *mut libc::c_void;
        msg.msg_controllen = space as _;

        let cmsg = libc::CMSG_FIRSTHDR(&msg);
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        (*cmsg).cmsg_len = libc::CMSG_LEN(size_of::<RawFd>() as u32) as _;
        ptr::copy_nonoverlapping(&fd as *const RawFd as *const u8, libc::CMSG_DATA(cmsg), size_of::<RawFd>());

        let n = libc::sendmsg(sock.as_raw_fd(), &msg, libc::MSG_NOSIGNAL);
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        if n as usize != payload.len() {
            warn!("sendmsg wrote {} of {} bytes", n, payload.len());
        }
    }
    Ok(())
}

/// Receive bytes plus (optionally) one file descriptor.
pub fn recv_fd(sock: &UnixStream, buf: &mut [u8]) -> io::Result<(usize, Option<OwnedFd>)> {
    unsafe {
        let mut iov = libc::iovec { iov_base: buf.as_mut_ptr() as *mut libc::c_void, iov_len: buf.len() };
        let mut cmsg_buf = [0u64; 8];

        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = cmsg_buf.as_mut_ptr() as *mut libc::c_void;
        msg.msg_controllen = size_of_val(&cmsg_buf) as _;

        let n = libc::recvmsg(sock.as_raw_fd(), &mut msg, libc::MSG_CMSG_CLOEXEC);
        if n < 0 {
            return Err(io::Error::last_os_error());
        }

        let mut fd = None;
        let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
        while !cmsg.is_null() {
            if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                let mut raw: RawFd = -1;
                ptr::copy_nonoverlapping(
                    libc::CMSG_DATA(cmsg),
                    &mut raw as *mut RawFd as *mut u8,
                    size_of::<RawFd>(),
                );
                fd = Some(OwnedFd::from_raw_fd(raw));
            }
            cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
        }
        Ok((n as usize, fd))
    }
}

fn size_of_val<T>(v: &T) -> usize {
    std::mem::size_of_val(v)
}
