//! What the service asks of the system: an abstract address for the service manager, a peer's user, the limit and the
//! folder of open descriptors, the threads of the process and the place of `errno`.

use std::os::unix::net::{UnixDatagram, UnixStream};

/// macOS caps the soft limit of open files at 10240.
pub(crate) const NOFILE_MOST: Option<u64> = if cfg!(target_os = "macos") {
    Some(10240)
} else {
    None
};

/// The folder with one entry for each open descriptor of this process.
pub(crate) const SELF_FD: &str = if cfg!(target_os = "linux") {
    "/proc/self/fd"
} else {
    "/dev/fd"
};

/// Whether the system lists the threads of a process as Linux does.
pub(crate) const HAS_THREAD_LIST: bool = cfg!(target_os = "linux");

/// The abstract address of a datagram socket (Linux only).
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) struct Abstract(Vec<u8>);

/// No abstract addresses off Linux: no value of this type exists.
#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub(crate) enum Abstract {}

#[cfg(any(target_os = "linux", target_os = "android"))]
impl Abstract {
    /// The address `@NAME` names.
    pub(crate) fn named(name: &str) -> Option<Abstract> {
        Some(Abstract(name.as_bytes().to_vec()))
    }

    /// MSG sent from SOCKET to this address.
    pub(crate) fn send(&self, socket: &UnixDatagram, msg: &[u8]) -> std::io::Result<usize> {
        use std::os::linux::net::SocketAddrExt;
        let addr = std::os::unix::net::SocketAddr::from_abstract_name(&self.0)?;
        socket.send_to_addr(msg, &addr)
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
impl Abstract {
    /// Nothing is sent.
    pub(crate) fn named(_name: &str) -> Option<Abstract> {
        None
    }

    pub(crate) fn send(&self, _socket: &UnixDatagram, _msg: &[u8]) -> std::io::Result<usize> {
        match *self {}
    }
}

/// The uid of the process at the other end of S.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) fn peer_uid(s: &UnixStream) -> std::io::Result<u32> {
    Ok(rustix::net::sockopt::socket_peercred(s)?.uid.as_raw())
}

/// The uid of the process at the other end of S.
#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub(crate) fn peer_uid(s: &UnixStream) -> std::io::Result<u32> {
    use std::os::fd::AsRawFd;
    let (mut uid, mut gid) = (0, 0);
    // SAFETY: getpeereid(3) writes the two ids of a connected socket
    if unsafe { libc::getpeereid(s.as_raw_fd(), &mut uid, &mut gid) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(uid)
}

/// The address of the calling thread's `errno`.
pub(crate) fn errno_place() -> *mut libc::c_int {
    // SAFETY: both functions return the address of the calling thread's own errno; they take no argument and cannot fail.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    unsafe {
        libc::__errno_location()
    }
    // SAFETY: as above.
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    unsafe {
        libc::__error()
    }
}

/// The folder that lists the threads of this process, and the name of thread TID (Linux).
pub(crate) const THREADS: &str = "/proc/self/task";

/// The file with the name of thread TID.
pub(crate) fn thread_name_file(tid: i64) -> String {
    format!("{THREADS}/{tid}/comm")
}
