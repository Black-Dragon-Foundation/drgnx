//! Copy-on-write control of one file: NOCOW (`chattr +C`) on btrfs, the flag of a file that is rewritten in place all
//! day (a database that other code can make again). btrfs only: on any other file system, and on macOS, the flag is not
//! set and not asked for, and the answer says so, never an error. A flag set on a file that holds data has no defined
//! effect, so it is only ever set on a file this module's caller has just made empty (`create_new_nocow`).

use std::path::Path;

use crate::FsError;

/// `statfs`'s `f_type` of btrfs (`BTRFS_SUPER_MAGIC`).
#[cfg(target_os = "linux")]
const BTRFS_SUPER_MAGIC: i64 = 0x9123_683e;

/// Whether the file system of FD is btrfs.
#[cfg(target_os = "linux")]
fn on_btrfs(fd: std::os::fd::BorrowedFd<'_>) -> Result<bool, FsError> {
    let magic = rustix::fs::fstatfs(fd)?.f_type;
    Ok(i128::from(magic) == i128::from(BTRFS_SUPER_MAGIC))
}

/// NOCOW set on the file FD holds: `Ok(true)` when it is set now (or was), `Ok(false)` when the file is not on btrfs.
/// An error is the file system's refusal of the flag on btrfs (a read-only mount, a missing right).
#[cfg(target_os = "linux")]
pub(crate) fn set_nocow(fd: std::os::fd::BorrowedFd<'_>) -> Result<bool, FsError> {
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
pub(crate) fn set_nocow(_fd: std::os::fd::BorrowedFd<'_>) -> Result<bool, FsError> {
    Ok(false)
}

/// Whether the regular file at the absolute path `abs` has NOCOW: `Ok(Some(flag))` on btrfs, `Ok(None)` on a file
/// system that has no such flag (or on macOS). The parent is opened with `open_path` (a link in any component is
/// refused) and the file with `O_NOFOLLOW`. A name that is not there is an `Io` error (`NotFound`).
pub fn nocow_of(abs: &Path) -> Result<Option<bool>, FsError> {
    use crate::Kind;
    use crate::open::{invalid, open_path};
    use rustix::fs::{Mode, OFlags, openat};
    use std::os::fd::AsFd;
    let (Some(parent), Some(name)) = (abs.parent(), abs.file_name()) else {
        return Err(invalid("the path names no file"));
    };
    let parent = open_path(parent, Kind::Dir)?;
    let fd = openat(
        parent.fd.as_fd(),
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK,
        Mode::empty(),
    )?;
    nocow_of_fd(fd.as_fd())
}

#[cfg(target_os = "linux")]
fn nocow_of_fd(fd: std::os::fd::BorrowedFd<'_>) -> Result<Option<bool>, FsError> {
    if !on_btrfs(fd)? {
        return Ok(None);
    }
    Ok(Some(
        rustix::fs::ioctl_getflags(fd)?.contains(rustix::fs::IFlags::NOCOW),
    ))
}

#[cfg(not(target_os = "linux"))]
fn nocow_of_fd(_fd: std::os::fd::BorrowedFd<'_>) -> Result<Option<bool>, FsError> {
    Ok(None)
}
