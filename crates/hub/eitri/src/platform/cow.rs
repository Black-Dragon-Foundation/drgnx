//! NOCOW on btrfs, the one file system that has the flag; elsewhere there is none.

use std::os::fd::BorrowedFd;

use crate::FsError;

/// `statfs`'s `f_type` of btrfs (`BTRFS_SUPER_MAGIC`).
#[cfg(target_os = "linux")]
const BTRFS_SUPER_MAGIC: i64 = 0x9123_683e;

/// Whether the file system of FD is btrfs.
#[cfg(target_os = "linux")]
fn on_btrfs(fd: BorrowedFd<'_>) -> Result<bool, FsError> {
    let magic = rustix::fs::fstatfs(fd)?.f_type;
    Ok(i128::from(magic) == i128::from(BTRFS_SUPER_MAGIC))
}

/// NOCOW set on the file FD holds: `Ok(true)` when it is set now (or was), `Ok(false)` when the file is not on btrfs.
/// An error is the file system's refusal of the flag on btrfs (a read-only mount, a missing right).
#[cfg(target_os = "linux")]
pub(crate) fn set_nocow(fd: BorrowedFd<'_>) -> Result<bool, FsError> {
    use rustix::fs::{IFlags, ioctl_getflags, ioctl_setflags};
    if !on_btrfs(fd)? {
        return Ok(false);
    }
    let flags = ioctl_getflags(fd)?;
    if !flags.contains(IFlags::NOCOW) {
        ioctl_setflags(fd, flags | IFlags::NOCOW)?;
    }
    Ok(true)
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn set_nocow(_fd: BorrowedFd<'_>) -> Result<bool, FsError> {
    Ok(false)
}

/// The flag of the file FD holds; none on a file system that has no such flag.
#[cfg(target_os = "linux")]
pub(crate) fn nocow_of_fd(fd: BorrowedFd<'_>) -> Result<Option<bool>, FsError> {
    if !on_btrfs(fd)? {
        return Ok(None);
    }
    Ok(Some(
        rustix::fs::ioctl_getflags(fd)?.contains(rustix::fs::IFlags::NOCOW),
    ))
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn nocow_of_fd(_fd: BorrowedFd<'_>) -> Result<Option<bool>, FsError> {
    Ok(None)
}

/// Whether DST could be made a clone of SRC (a test of shared extents); the call is Linux's own.
#[cfg(test)]
pub(crate) fn cloned(dst: BorrowedFd<'_>, src: BorrowedFd<'_>) -> bool {
    #[cfg(target_os = "linux")]
    return rustix::fs::ioctl_ficlone(dst, src).is_ok();
    #[cfg(not(target_os = "linux"))]
    {
        let _no_call_here = (dst, src);
        false
    }
}
