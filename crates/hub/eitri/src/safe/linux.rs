//! Linux: a read lease is refused while any program has the file open for writing, so the lease answers the question and
//! the close event of the watch owner ends the wait. No timer: a program that never closes holds the write.

use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::path::Path;

use saman::Blocking;

use super::Writers;
use crate::watch::{Kinds, Spec, watch};

/// `F_SETSIG` of `fcntl` (asm-generic): the signal that a broken lease sends.
const F_SETSIG: libc::c_int = 10;

/// Waits until no program has the file at PATH open for writing. WAITING is told before each wait and ends it with
/// false.
pub(super) fn writers_gone(
    b: &Blocking,
    path: &Path,
    waiting: &mut dyn FnMut() -> bool,
) -> Writers {
    // the watch before the first look, so that a close between the two is not missed
    let spec = Spec {
        path: path.to_path_buf(),
        kinds: Kinds::CLOSE_WRITE,
        recursive: false,
    };
    let (_watch, events) = match watch(spec) {
        Ok(w) => w,
        Err(e) => {
            tracing::warn!("a safe write cannot watch {}: {e}", path.display());
            return Writers::Unknown;
        }
    };
    loop {
        match leased(path) {
            Ok(true) => return Writers::Gone,
            Ok(false) => {}
            Err(e) => {
                tracing::warn!("a safe write gets no lease on {}: {e}", path.display());
                return Writers::Unknown;
            }
        }
        if !waiting() {
            return Writers::Stopped;
        }
        if saman::recv(b, &events).is_err() {
            return Writers::Unknown;
        }
    }
}

/// Takes and drops a read lease: false while a program has the file open for writing.
fn leased(path: &Path) -> io::Result<bool> {
    let file = File::open(path)?;
    let fd = file.as_raw_fd();
    // an open for writing while the lease is held sends a signal, by default SIGIO, which ends the process; SIGURG is
    // ignored by default
    // SAFETY: `fcntl` on a descriptor that this function holds, with an integer argument.
    if unsafe { libc::fcntl(fd, F_SETSIG, libc::SIGURG) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: as above.
    if unsafe { libc::fcntl(fd, libc::F_SETLEASE, libc::c_int::from(libc::F_RDLCK)) } != 0 {
        let e = io::Error::last_os_error();
        return match e.raw_os_error() {
            Some(libc::EAGAIN) => Ok(false),
            _ => Err(e),
        };
    }
    // SAFETY: as above. The close of the file ends the lease too.
    if unsafe { libc::fcntl(fd, libc::F_SETLEASE, libc::c_int::from(libc::F_UNLCK)) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(true)
}
