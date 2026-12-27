//! The shared mapping: create, map, seal, and the renderd -> app atomics.

mod header;
mod legacy;
mod ring;
mod slot;

pub use header::Header;
pub use legacy::{CommitInfo, Rect, Scene};
pub use ring::{CommitConsumer, CommitProducer, RingError};
pub use slot::{ReadOutcome, SnapMeta};

use crate::{event::BehaviorEnded, scene::SceneSnapshot, EVENT_CAPACITY, MAGIC, MAX_RECTS, VERSION};
use log::debug;
use memmap2::{MmapMut, MmapOptions};
use std::{
    ffi::CString,
    fs::File,
    io,
    mem::size_of,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    ptr,
    sync::atomic::Ordering,
};

pub const HEADER_SIZE: usize = size_of::<Header>();
pub const SNAP_OFFSET: usize = HEADER_SIZE + MAX_RECTS * size_of::<Rect>();
pub const EVENT_OFFSET: usize = SNAP_OFFSET + size_of::<SceneSnapshot>();
pub const COMMIT_OFFSET: usize = (EVENT_OFFSET + EVENT_CAPACITY * size_of::<BehaviorEnded>() + 63) & !63;
pub const REGION_SIZE: usize = COMMIT_OFFSET + ring::RING_BYTES;

pub struct Shm {
    _map: MmapMut,
    pub(crate) base: *mut u8,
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
        // A newly created memfd is zero-filled, including the ring payload.
        unsafe { ring::initialize(base.add(COMMIT_OFFSET)) };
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
