//! What the terminal worker asks of the system: a shell's children, a new PTY, a peer's user and the memory a scope may
//! use.

use std::io;

use rustix::fd::OwnedFd;
use rustix::pty::{OpenptFlags, openpt};

/// The most `/proc/<pid>/task/<pid>/children` is read for (a pid is a few bytes, 4 MiB is a million of them).
#[cfg(target_os = "linux")]
const CHILDREN_CAP: u64 = 4 << 20;

/// Whether PID has a child process.
#[cfg(target_os = "linux")]
pub fn has_children(b: &saman::Blocking, pid: u32) -> bool {
    eitri::read_string(
        b,
        std::path::Path::new(&format!("/proc/{pid}/task/{pid}/children")),
        CHILDREN_CAP,
    )
    .is_ok_and(|s| !s.trim().is_empty())
}

/// Whether PID has a child process.
#[cfg(target_os = "macos")]
pub fn has_children(_b: &saman::Blocking, pid: u32) -> bool {
    let mut pids = [0 as libc::pid_t; 16];
    // SAFETY: the buffer and its size in bytes.
    let n = unsafe {
        libc::proc_listchildpids(
            pid as libc::pid_t,
            pids.as_mut_ptr().cast(),
            std::mem::size_of_val(&pids) as i32,
        )
    };
    n > 0
}

/// Whether PID has a child process (unknown here: no).
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn has_children(_b: &saman::Blocking, _pid: u32) -> bool {
    false
}

/// A new PTY's master side, closed on exec.
#[cfg(not(target_os = "macos"))]
pub(crate) fn master() -> io::Result<OwnedFd> {
    Ok(openpt(
        OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC,
    )?)
}

/// A new PTY's master side, closed on exec: macOS's posix_openpt takes no O_CLOEXEC, so the flag is set right after (no
/// other thread forks meanwhile).
#[cfg(target_os = "macos")]
pub(crate) fn master() -> io::Result<OwnedFd> {
    let m = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)?;
    rustix::io::fcntl_setfd(&m, rustix::io::FdFlags::CLOEXEC)?;
    Ok(m)
}

/// The uid of the process at the other end of C.
#[cfg(all(feature = "ghostty", any(target_os = "linux", target_os = "android")))]
pub(crate) fn peer_uid(c: &std::os::unix::net::UnixStream) -> io::Result<u32> {
    Ok(rustix::net::sockopt::socket_peercred(c)?.uid.as_raw())
}

/// The uid of the process at the other end of C.
#[cfg(all(
    feature = "ghostty",
    not(any(target_os = "linux", target_os = "android"))
))]
pub(crate) fn peer_uid(c: &std::os::unix::net::UnixStream) -> io::Result<u32> {
    use std::os::fd::AsRawFd;
    let (mut uid, mut gid) = (0, 0);
    // SAFETY: getpeereid(3) writes the two ids of a connected socket
    if unsafe { libc::getpeereid(c.as_raw_fd(), &mut uid, &mut gid) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(uid)
}

/// The most a cgroup file is read for (they hold a line or a number).
#[cfg(feature = "ghostty")]
const CGROUP_CAP: u64 = 64 << 10;

/// The memory a terminal's scope may use (`memory.max` of its cgroup), when there is one.
#[cfg(feature = "ghostty")]
pub(crate) fn memory_max(b: &saman::Blocking) -> Option<u64> {
    // /proc/self is a link, which eitri never follows: the process is named by its pid
    let cg = eitri::read_string(
        b,
        std::path::Path::new(&format!("/proc/{}/cgroup", std::process::id())),
        CGROUP_CAP,
    )
    .ok()?;
    let path = cg.lines().find_map(|l| l.strip_prefix("0::"))?;
    eitri::read_string(
        b,
        std::path::Path::new(&format!("/sys/fs/cgroup{path}/memory.max")),
        CGROUP_CAP,
    )
    .ok()?
    .trim()
    .parse()
    .ok()
}
