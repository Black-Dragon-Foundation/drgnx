//! The end of a process as an event, for a thread that blocks (the twin of [`crate::exit::ended`] for code with no
//! async runtime). STUB: every wait says "not ended".

use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::time::Duration;

/// A watch on one process: its descriptor is readable when the process ends.
pub struct Watch {
    fd: OwnedFd,
}

impl Watch {
    /// The watch on PID; none when the process is gone already.
    pub fn of(_pid: i32) -> io::Result<Option<Watch>> {
        Ok(None)
    }
}

impl AsFd for Watch {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

/// Whether the process PID has ended, waiting up to WITHIN (none: for ever).
pub fn ends(_pid: i32, _within: Option<Duration>) -> io::Result<bool> {
    Ok(false)
}

/// Which of FDS are readable, waiting up to WITHIN (none: for ever) for the first.
pub fn ready(fds: &[BorrowedFd<'_>], _within: Option<Duration>) -> io::Result<Vec<bool>> {
    Ok(vec![false; fds.len()])
}
