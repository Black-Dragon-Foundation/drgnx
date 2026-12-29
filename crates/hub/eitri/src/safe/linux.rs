//! Linux: a read lease is refused while any program has the file open for writing, so one try of a lease answers the
//! question. Nothing here waits.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use super::Writers;

/// `F_SETSIG` of `fcntl` (asm-generic): the signal that a broken lease sends.
const F_SETSIG: libc::c_int = 10;

/// Whether a program has the file at PATH open for writing now.
pub(super) fn writers(path: &Path) -> Writers {
    // nonblocking: the open of a file with another program's write lease fails at once, and that program writes it
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path);
    match file {
        Ok(file) => writers_on(&file, path),
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => Writers::Busy,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Writers::Gone,
        Err(e) => unknown(path, &e),
    }
}

/// [`writers`] for FILE, open for reading only, which PATH names in the log.
pub(super) fn writers_on(file: &File, path: &Path) -> Writers {
    match leased(file) {
        Ok(true) => Writers::Gone,
        Ok(false) => Writers::Busy,
        Err(e) => unknown(path, &e),
    }
}

fn unknown(path: &Path, e: &io::Error) -> Writers {
    tracing::warn!("a safe write gets no lease on {}: {e}", path.display());
    Writers::Unknown
}

/// The mount that PATH is in: two mounts of one file system share a device number, and no name moves between them.
pub(super) fn mount_of(path: &Path) -> Option<u64> {
    use rustix::fs::{AtFlags, CWD, StatxFlags, statx};
    statx(CWD, path, AtFlags::empty(), StatxFlags::MNT_ID)
        .ok()
        .map(|st| st.stx_mnt_id)
}

/// Takes and drops a read lease: false while a program has the file open for writing.
fn leased(file: &File) -> io::Result<bool> {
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
