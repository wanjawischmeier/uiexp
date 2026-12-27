//! Handshake: socket path, peer credentials, fd passing.

use crate::MAGIC;
use bytemuck::{Pod, Zeroable};
use log::warn;
use std::{
    io,
    mem::size_of,
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    os::unix::net::UnixStream,
    path::PathBuf,
    ptr,
};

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
