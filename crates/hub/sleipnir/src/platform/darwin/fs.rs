//! A Mac's file system facts: APFS's `clonefile`, no overlay.

use std::fs;
use std::path::Path;

/// A Mac clones by making the destination ([`clone_new`]), not into an open file.
pub fn clone_file(_b: &saman::Blocking, _to: &fs::File, _from: &fs::File) -> bool {
    false
}

/// Makes TO a clone of FROM (APFS): false where the file system can't, and TO isn't made.
pub fn clone_new(from: &fs::File, to: &Path) -> bool {
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    unsafe extern "C" {
        fn fclonefileat(
            srcfd: libc::c_int,
            dst_dirfd: libc::c_int,
            dst: *const libc::c_char,
            flags: u32,
        ) -> libc::c_int;
    }
    let Ok(name) = std::ffi::CString::new(to.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: an open file, the current directory and a NUL-terminated path; no flags
    unsafe { fclonefileat(from.as_raw_fd(), libc::AT_FDCWD, name.as_ptr(), 0) == 0 }
}

/// A Mac has no overlay file system: no directory is opaque.
pub fn opaque_dir(_b: &saman::Blocking, _path: &Path) -> bool {
    false
}

/// A Mac mounts no overlay: none.
pub fn overlay_probe(_b: &saman::Blocking, _tmp: &Path) -> villa::Result<Option<u32>> {
    Ok(None)
}

/// The kernel's work folder of an overlay: there is no overlay here ([`crate::platform::HAS_OVERLAY`] is false), so there
/// is no such folder to open.
pub fn open_work(_b: &saman::Blocking, _w: &Path) {}

/// There is no overlay here, so no record of a removed file.
#[cfg(test)]
pub fn make_whiteout(_at: &Path) -> bool {
    false
}
