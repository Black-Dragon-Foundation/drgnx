//! The end of a process as an event, for a thread that blocks (the twin of [`crate::exit::ended`] for code with no
//! async runtime; `drgnx/AGENTS.md`, "Events, not timers").
//!
//! Linux and Android: `pidfd_open(2)` (the descriptor is readable when the process ends). macOS: a `kqueue` with
//! `EVFILT_PROC` and `NOTE_EXIT`. A wait takes a bound, the caller's own limit, so a process that never ends still ends
//! the step; the bound is the only timer in here and it is one wait, never a tick.

use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::time::Duration;

/// A watch on one process: its descriptor is readable when the process ends.
pub struct Watch {
    fd: OwnedFd,
}

impl Watch {
    /// The watch on PID; none when the process is gone already (and not a zombie of ours).
    pub fn of(pid: i32) -> io::Result<Option<Watch>> {
        Ok(open(pid)?.map(|fd| Watch { fd }))
    }
}

impl AsFd for Watch {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

/// Whether the process PID has ended, waiting up to WITHIN (none: for ever). A pid that is gone already has ended.
pub fn ends(pid: i32, within: Option<Duration>) -> io::Result<bool> {
    let Some(watch) = Watch::of(pid)? else {
        return Ok(true);
    };
    Ok(ready(&[watch.as_fd()], within)?[0])
}

/// Which of FDS are readable, waiting up to WITHIN (none: for ever) for the first.
pub fn ready(fds: &[BorrowedFd<'_>], within: Option<Duration>) -> io::Result<Vec<bool>> {
    let mut polls: Vec<libc::pollfd> = fds
        .iter()
        .map(|f| libc::pollfd {
            fd: f.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        })
        .collect();
    let ms = within.map_or(-1, |d| i32::try_from(d.as_millis()).unwrap_or(i32::MAX));
    loop {
        // SAFETY: POLLS is a valid array of as many pollfd as the count says.
        let n = unsafe { libc::poll(polls.as_mut_ptr(), polls.len() as libc::nfds_t, ms) };
        if n >= 0 {
            break;
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
    Ok(polls.iter().map(|p| p.revents != 0).collect())
}

/// The watch on PID: none when the process is gone already.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn open(pid: i32) -> io::Result<Option<OwnedFd>> {
    // SAFETY: pidfd_open(2) with plain integers; the result is a new descriptor of ours.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) };
    if fd < 0 {
        let e = io::Error::last_os_error();
        return match e.raw_os_error() {
            Some(libc::ESRCH) => Ok(None),
            _ => Err(e),
        };
    }
    // SAFETY: FD is a descriptor that pidfd_open just made and nothing else owns.
    Ok(Some(unsafe { OwnedFd::from_raw_fd(fd as i32) }))
}

/// The watch on PID: none when the process is gone already.
#[cfg(target_os = "macos")]
fn open(pid: i32) -> io::Result<Option<OwnedFd>> {
    // SAFETY: kqueue(2) takes no argument; the result is a new descriptor of ours.
    let kq = unsafe { libc::kqueue() };
    if kq < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: KQ is a descriptor that kqueue just made and nothing else owns.
    let kq = unsafe { OwnedFd::from_raw_fd(kq) };
    let change = libc::kevent {
        ident: pid as libc::uintptr_t,
        filter: libc::EVFILT_PROC,
        flags: libc::EV_ADD | libc::EV_ONESHOT,
        fflags: libc::NOTE_EXIT,
        data: 0,
        udata: std::ptr::null_mut(),
    };
    // SAFETY: one valid change in, no event out, no timeout; KQ is open.
    let r = unsafe {
        libc::kevent(
            kq.as_raw_fd(),
            &change,
            1,
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
        )
    };
    if r < 0 {
        let e = io::Error::last_os_error();
        return match e.raw_os_error() {
            Some(libc::ESRCH) => Ok(None),
            _ => Err(e),
        };
    }
    Ok(Some(kq))
}
