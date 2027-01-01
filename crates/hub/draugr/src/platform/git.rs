//! Where a system keeps a git that only root can change.

use std::path::{Path, PathBuf};

use eitri::{FsError, TrustedProgram};

/// The git to run, at a path only root can change, never looked up through `PATH`:
/// - Linux: `/usr/bin/git`;
/// - macOS: `<developer dir>/usr/bin/git`, the developer dir read from the root-owned link
///   `/private/var/db/xcode_select_link`, never the `/usr/bin/git` shim (it runs whatever developer dir is selected).
///   Xcode under the admin-writable `/Applications` is refused; the Command Line Tools pass.
///
/// The checks open and stat files, so the caller shows the [`saman::Blocking`] token.
pub fn git_program(b: &saman::Blocking) -> Result<TrustedProgram, FsError> {
    platform_git(b)
}

/// macOS: the active developer dir, the target of xcode-select's root-owned link (checked as for [`git_program`]),
/// whether or not its git is trusted: an Xcode under `/Applications` is selected even though its git is refused. What
/// a Seatbelt profile reads. Elsewhere none. The checks open files, so the caller shows the [`saman::Blocking`] token.
pub fn developer_dir(b: &saman::Blocking) -> Result<PathBuf, FsError> {
    #[cfg(target_os = "macos")]
    {
        developer_dir_from_link(b, Path::new("/private/var/db/xcode_select_link"))
    }
    #[cfg(not(target_os = "macos"))]
    {
        // the token is unused where there is no developer dir
        _ = b;
        Err(FsError::Unsupported("no developer dir on this OS"))
    }
}

// Linux: the distribution's git. Android: no git at a root-owned path, so the refusal at the end of the chain.
#[cfg(target_os = "linux")]
fn platform_git(b: &saman::Blocking) -> Result<TrustedProgram, FsError> {
    eitri::trusted_program(b, &[Path::new("/usr/bin/git")])
}

// macOS only (Android: the refusal below).
#[cfg(target_os = "macos")]
fn platform_git(b: &saman::Blocking) -> Result<TrustedProgram, FsError> {
    git_from_xcode_link(b, Path::new("/private/var/db/xcode_select_link"))
}

// Every other OS, Android included: no trusted git; fails closed.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn platform_git(_b: &saman::Blocking) -> Result<TrustedProgram, FsError> {
    Err(FsError::Unsupported(
        "no git at a root-owned path on this OS",
    ))
}

#[cfg(any(test, target_os = "macos"))]
const WHY_LINK_DIR: &str = "the link's directory, or one above it, is not root's alone";
#[cfg(any(test, target_os = "macos"))]
const WHY_NOT_A_LINK: &str = "not a link";
#[cfg(any(test, target_os = "macos"))]
const WHY_LINK_OWNER: &str = "the link is not owned by root";

/// The git under the developer dir that `link` (xcode-select's link) names ([`developer_dir_from_link`]):
/// `<target>/usr/bin/git` must pass `trusted_program`. Compiled for tests on every OS, so the resolver runs against a
/// fixture on Linux.
#[cfg(any(test, target_os = "macos"))]
pub(crate) fn git_from_xcode_link(
    b: &saman::Blocking,
    link: &Path,
) -> Result<TrustedProgram, FsError> {
    let dev = developer_dir_from_link(b, link)?;
    eitri::trusted_program(b, &[&dev.join("usr/bin/git")])
}

/// The developer dir `link` (xcode-select's link) names. Every directory from the link's own up to `/` is opened
/// without links and must be root's and not group- or world-writable; the link must be root's; the target must be
/// absolute with no `..`.
#[cfg(any(test, target_os = "macos"))]
pub(crate) fn developer_dir_from_link(
    b: &saman::Blocking,
    link: &Path,
) -> Result<PathBuf, FsError> {
    use std::ffi::{CString, OsString};
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};

    let untrusted = |why| FsError::Untrusted {
        path: link.to_path_buf(),
        why,
    };
    let (Some(dir), Some(name)) = (link.parent(), link.file_name()) else {
        return Err(untrusted(WHY_NOT_A_LINK));
    };
    let mut dir_fd = None;
    for d in dir.ancestors() {
        let pinned = eitri::open_path(b, d, eitri::Kind::Dir)?;
        let st = fstat_at(pinned.fd.as_raw_fd(), None)?;
        if st.st_uid != 0 || st.st_mode & 0o022 != 0 {
            return Err(untrusted(WHY_LINK_DIR));
        }
        dir_fd.get_or_insert(pinned.fd);
    }
    let dir_fd = dir_fd.ok_or_else(|| untrusted(WHY_NOT_A_LINK))?;
    let name = CString::new(name.as_bytes()).map_err(|_| untrusted(WHY_NOT_A_LINK))?;
    let st = fstat_at(dir_fd.as_raw_fd(), Some(&name))?;
    if st.st_mode & libc::S_IFMT != libc::S_IFLNK {
        return Err(untrusted(WHY_NOT_A_LINK));
    }
    if st.st_uid != 0 {
        return Err(untrusted(WHY_LINK_OWNER));
    }
    let mut buf = vec![0u8; 4096];
    // SAFETY: readlinkat(2) writes at most `buf.len()` bytes into `buf`.
    let n = unsafe {
        libc::readlinkat(
            dir_fd.as_raw_fd(),
            name.as_ptr(),
            buf.as_mut_ptr().cast(),
            buf.len(),
        )
    };
    let n = usize::try_from(n).map_err(|_| std::io::Error::last_os_error())?;
    if n >= buf.len() {
        return Err(untrusted(WHY_NOT_A_LINK));
    }
    buf.truncate(n);
    let dev = PathBuf::from(OsString::from_vec(buf));
    if !dev.is_absolute()
        || dev
            .components()
            .any(|c| c == std::path::Component::ParentDir)
    {
        return Err(untrusted(WHY_NOT_A_LINK));
    }
    Ok(dev)
}

/// `fstat` of `fd`, or with `name`, `fstatat(fd, name, AT_SYMLINK_NOFOLLOW)`.
#[cfg(any(test, target_os = "macos"))]
fn fstat_at(fd: std::os::fd::RawFd, name: Option<&std::ffi::CStr>) -> std::io::Result<libc::stat> {
    let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: fstat(2) / fstatat(2) fill `st` on success; `name` is NUL-terminated.
    let r = unsafe {
        match name {
            None => libc::fstat(fd, st.as_mut_ptr()),
            Some(n) => libc::fstatat(fd, n.as_ptr(), st.as_mut_ptr(), libc::AT_SYMLINK_NOFOLLOW),
        }
    };
    if r != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: the call succeeded, so `st` is initialised.
    Ok(unsafe { st.assume_init() })
}
