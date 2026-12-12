use std::ffi::CStr;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

pub(super) struct Namespace {
    uid_map: String,
    gid_map: String,
}

impl Namespace {
    pub(super) fn prepare() -> Self {
        // SAFETY: these calls take no arguments and return the caller's IDs.
        let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
        Self {
            uid_map: format!("{uid} {uid} 1\n"),
            gid_map: format!("{gid} {gid} 1\n"),
        }
    }

    /// After fork, only raw syscalls and buffers prepared by the parent are safe.
    pub(super) fn enter(&self) -> io::Result<()> {
        // SAFETY: the child is single-threaded. No pointer arguments are passed.
        if unsafe { libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNET) } != 0 {
            return Err(io::Error::last_os_error());
        }
        map(c"/proc/self/setgroups", b"deny")?;
        map(c"/proc/self/uid_map", self.uid_map.as_bytes())?;
        map(c"/proc/self/gid_map", self.gid_map.as_bytes())?;
        // SAFETY: this is a fresh datagram socket in the private network namespace.
        let socket =
            unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) };
        if socket < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the socket is owned here. Both flag ioctls use the same
        // initialized ifreq, whose interface name is NUL terminated.
        unsafe {
            let fd = OwnedFd::from_raw_fd(socket);
            let mut req: libc::ifreq = std::mem::zeroed();
            req.ifr_name[0] = b'l' as libc::c_char;
            req.ifr_name[1] = b'o' as libc::c_char;
            if libc::ioctl(fd.as_raw_fd(), libc::SIOCGIFFLAGS, &mut req) != 0 {
                return Err(io::Error::last_os_error());
            }
            req.ifr_ifru.ifru_flags |= libc::IFF_UP as libc::c_short;
            if libc::ioctl(fd.as_raw_fd(), libc::SIOCSIFFLAGS, &req) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }
}

fn map(path: &CStr, bytes: &[u8]) -> io::Result<()> {
    // SAFETY: path is terminated and bytes remains live for the single
    // write required by procfs. Only a successfully opened fd is owned.
    unsafe {
        let raw = libc::open(path.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        let fd = OwnedFd::from_raw_fd(raw);
        let written = libc::write(fd.as_raw_fd(), bytes.as_ptr().cast(), bytes.len());
        if written < 0 {
            return Err(io::Error::last_os_error());
        }
        if written as usize != bytes.len() {
            return Err(io::Error::from_raw_os_error(libc::EIO));
        }
    }
    Ok(())
}
