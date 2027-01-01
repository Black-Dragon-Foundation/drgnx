//! What eitri asks of the operating system (`docs/develop/standards/platform.md`): the opens that follow no link
//! ([`open`]), the commit of renames ([`commit`]), the copy-on-write flag ([`cow`]) and the small differences below.

use std::ffi::OsStr;
use std::io;
use std::os::fd::OwnedFd;

use rustix::fs::Mode;

pub(crate) mod commit;
pub(crate) mod cow;
pub(crate) mod open;

/// The folder of the kernel's process tree, where there is one.
pub(crate) const PROC: &str = "/proc";

/// Whether the system tells the close of a written file.
pub(crate) const CLOSE_IS_TOLD: bool = cfg!(any(target_os = "linux", target_os = "android"));

/// The temporary folder that is not a link (macOS: `/tmp` is a link to `/private/tmp`).
#[cfg(test)]
pub(crate) const TMP: &str = if cfg!(target_os = "macos") {
    "/private/tmp"
} else {
    "/tmp"
};

/// The call an exchange of two names makes, as an `Unsupported` error names it.
#[cfg(target_os = "linux")]
pub(crate) const EXCHANGE_CALL: &str = "renameat2(RENAME_EXCHANGE)";
#[cfg(target_os = "macos")]
pub(crate) const EXCHANGE_CALL: &str = "renameatx_np(RENAME_SWAP)";

/// MODE set on the folder NAME in DIR, never through a link. An `O_PATH` handle names the folder itself (a link there
/// fails the open), and the mode is set through it: `fchmodat(AT_SYMLINK_NOFOLLOW)` needs the `fchmodat2` call, which a
/// container's seccomp list may lack (the 2026-12-13 proof: `Unsupported`, os 95).
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) fn make_openable(dir: &OwnedFd, name: &OsStr, mode: Mode) -> io::Result<()> {
    use rustix::fs::{OFlags, openat};
    use std::os::fd::AsRawFd;
    let held = openat(
        dir,
        name,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    rustix::fs::chmod(format!("{PROC}/self/fd/{}", held.as_raw_fd()), mode)?;
    Ok(())
}

/// [`make_openable`] where the system has `fchmodat` with `AT_SYMLINK_NOFOLLOW` of its own (macOS).
#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub(crate) fn make_openable(dir: &OwnedFd, name: &OsStr, mode: Mode) -> io::Result<()> {
    rustix::fs::chmodat(dir, name, mode, rustix::fs::AtFlags::SYMLINK_NOFOLLOW)?;
    Ok(())
}

/// A unix stream socket that a child does not inherit (macOS has no such socket flag, so it is set after).
pub(crate) fn unix_stream_socket() -> rustix::io::Result<OwnedFd> {
    use rustix::net::{AddressFamily, SocketType};
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let s = rustix::net::socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        rustix::net::SocketFlags::CLOEXEC,
        None,
    )?;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let s = {
        let s = rustix::net::socket(AddressFamily::UNIX, SocketType::STREAM, None)?;
        rustix::io::fcntl_setfd(&s, rustix::io::FdFlags::CLOEXEC)?;
        s
    };
    Ok(s)
}

/// Sets `system.posix_acl_access` to: owner rwx, user `uid` rwx, group r-x, mask `mask`, other r-x. False when the
/// filesystem takes no ACLs (the test is skipped, never passed).
#[cfg(all(test, any(target_os = "linux", target_os = "android")))]
pub(crate) fn set_acl(p: &std::path::Path, uid: u32, mask: u16) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let mut v = 2u32.to_le_bytes().to_vec(); // POSIX_ACL_XATTR_VERSION
    for (tag, perm, id) in [
        (0x01u16, 7u16, u32::MAX), // USER_OBJ
        (0x02, 7, uid),            // USER
        (0x04, 5, u32::MAX),       // GROUP_OBJ
        (0x10, mask, u32::MAX),    // MASK
        (0x20, 5, u32::MAX),       // OTHER
    ] {
        v.extend_from_slice(&tag.to_le_bytes());
        v.extend_from_slice(&perm.to_le_bytes());
        v.extend_from_slice(&id.to_le_bytes());
    }
    let c = std::ffi::CString::new(p.as_os_str().as_bytes()).unwrap();
    let name = c"system.posix_acl_access";
    // SAFETY: valid NUL-terminated strings and a buffer of the stated length.
    unsafe { libc::setxattr(c.as_ptr(), name.as_ptr(), v.as_ptr().cast(), v.len(), 0) == 0 }
}

/// No POSIX ACLs here: the ACL test is skipped.
#[cfg(all(test, not(any(target_os = "linux", target_os = "android"))))]
pub(crate) fn set_acl(_p: &std::path::Path, _uid: u32, _mask: u16) -> bool {
    false
}
