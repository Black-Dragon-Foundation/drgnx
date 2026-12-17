//! The end of a process as an event (`drgnx/AGENTS.md`, "Events, not timers"): a future that completes when the process
//! ends, so no task looks at the process on an interval; and the same for a thread that blocks ([`ends`], [`ready`], [`Watch`]).
//!
//! Linux and Android: `pidfd_open(2)` in an `AsyncFd` (the descriptor is readable when the process ends). macOS: a
//! `kqueue` with `EVFILT_PROC` and `NOTE_EXIT`. The pair (pid, start time) names one process: the start time is read
//! after the watch is open, so a reused pid is another process and counts as ended.

use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::time::Duration;
use tokio::io::unix::AsyncFd;

/// Complete when the process PID, started at START (the value of [`crate::start_time`]; none: any process with this pid),
/// has ended. A process that is already gone, or whose pid now names a process with another start time, is ended.
/// An error only when the watch cannot be made (a system without it, a limit of descriptors).
pub async fn ended(pid: i32, start: Option<u64>) -> io::Result<()> {
    let Some(fd) = open(pid)? else {
        return Ok(());
    };
    // after the watch is open: a process that ended before it is seen by its start time, never missed
    if let Some(start) = start {
        let now =
            saman::spawn_blocking("draugr-exit-start", move |b| crate::start_time(b, pid).ok())
                .await
                .map_err(|e| io::Error::other(e.to_string()))?;
        if now != Some(start) {
            return Ok(());
        }
    }
    // SAFETY: FD is an open pidfd (or kqueue) that the `AsyncFd` now owns for as long as it lives.
    let fd = unsafe { AsyncFd::register_with_interest(fd, tokio::io::Interest::READABLE) }?;
    let ready = fd.readable().await?;
    drop(ready);
    Ok(())
}

/// A watch on one process for a thread that blocks (the twin of [`ended`] for code with no async runtime): its descriptor
/// is readable when the process ends.
pub struct Watch {
    fd: OwnedFd,
}

impl Watch {
    /// The watch on PID; none when the process is gone already.
    pub fn of(pid: i32) -> io::Result<Option<Watch>> {
        Ok(open(pid)?.map(|fd| Watch { fd }))
    }
}

impl AsFd for Watch {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

/// Whether the process PID has ended, waiting up to WITHIN (none: for ever); the blocking twin of [`ended`]. A pid that is
/// gone already has ended. WITHIN is the caller's own bound, one wait, never a tick.
pub fn ends(pid: i32, within: Option<Duration>) -> io::Result<bool> {
    let Some(watch) = Watch::of(pid)? else {
        return Ok(true);
    };
    Ok(ready(&[watch.as_fd()], within)?[0])
}

/// Which of FDS are readable (a [`Watch`], a fifo, a socket), waiting up to WITHIN (none: for ever) for the first.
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
pub(crate) fn open(pid: i32) -> io::Result<Option<OwnedFd>> {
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
pub(crate) fn open(pid: i32) -> io::Result<Option<OwnedFd>> {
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
            std::os::fd::AsRawFd::as_raw_fd(&kq),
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
