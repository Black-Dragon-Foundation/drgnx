//! The open that follows no link, as each system makes it.

use std::os::fd::{BorrowedFd, OwnedFd};
use std::path::Path;

use crate::FsError;
use crate::open::{How, Kind, refused};
use crate::read::open_regular_direct;

/// The one platform function: open `path` (beneath `dir`, or absolute when `dir` is `None`) following no link.
/// Linux and Android: `openat2` (a Linux-kernel fact, so Android takes the same path).
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) fn raw_open(
    dir: Option<BorrowedFd<'_>>,
    path: &Path,
    how: How,
) -> Result<OwnedFd, FsError> {
    use rustix::fs::{OFlags, ResolveFlags};
    use rustix::io::Errno;
    // O_PATH takes only O_DIRECTORY, O_NOFOLLOW and O_CLOEXEC beside it (openat2 refuses the rest with EINVAL), so
    // no O_NOCTTY there: an O_PATH fd never opens the file, so never makes a controlling terminal.
    let oflags = match how {
        How::Pin(Kind::Dir) => OFlags::PATH | OFlags::CLOEXEC | OFlags::DIRECTORY,
        How::Pin(_) => OFlags::PATH | OFlags::CLOEXEC,
        How::Read => OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOCTTY,
    };
    let mut resolve = ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS;
    if dir.is_some() {
        resolve |= ResolveFlags::BENEATH;
    }
    // `path` is absolute when `dir` is None (open_path checks it), so the dirfd is not used then.
    openat2(dir.unwrap_or(rustix::fs::CWD), path, oflags, resolve).map_err(|e| match e {
        // No openat2 (ENOSYS), or one that does not know these flags (EINVAL): never a fallback by path.
        Errno::NOSYS | Errno::INVAL => FsError::Unsupported(
            "opening without following links needs openat2 (Linux 5.6 or later)",
        ),
        Errno::XDEV => FsError::Escapes,
        e => refused(e, path),
    })
}

/// The `openat2` call, with the test seam in front of it.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn openat2(
    dir: BorrowedFd<'_>,
    path: &Path,
    oflags: rustix::fs::OFlags,
    resolve: rustix::fs::ResolveFlags,
) -> Result<OwnedFd, rustix::io::Errno> {
    #[cfg(test)]
    if let Some(e) = seam::hit() {
        return Err(e);
    }
    rustix::fs::openat2(dir, path, oflags, rustix::fs::Mode::empty(), resolve)
}

/// macOS: `O_NOFOLLOW_ANY` refuses a link in any component (ELOOP). `..` and absolute paths are refused before
/// this for `open_beneath`, so with no link followed the path cannot leave `dir`. (Android takes the `openat2`
/// branch above.)
#[cfg(target_os = "macos")]
pub(crate) fn raw_open(
    dir: Option<BorrowedFd<'_>>,
    path: &Path,
    how: How,
) -> Result<OwnedFd, FsError> {
    use rustix::fs::{Mode, OFlags};
    let mut oflags =
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NOFOLLOW_ANY;
    if matches!(how, How::Pin(Kind::Dir)) {
        oflags |= OFlags::DIRECTORY;
    }
    rustix::fs::openat(dir.unwrap_or(rustix::fs::CWD), path, oflags, Mode::empty())
        .map_err(|e| refused(e, path))
}

/// Every other OS: no open that refuses links, so nothing opens (fails closed). Android never gets here (it takes
/// the `openat2` branch).
#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos")))]
pub(crate) fn raw_open(
    dir: Option<BorrowedFd<'_>>,
    path: &Path,
    how: How,
) -> Result<OwnedFd, FsError> {
    let _not_used_here = (dir, path, how, refused);
    Err(FsError::Unsupported(
        "no open that refuses links on this OS",
    ))
}

/// Opens `rel` for reading and returns it with its status, a regular file only.
///
/// Linux and Android: the file is pinned with `O_PATH` first, which opens nothing (a device node's or a FIFO's open
/// has side effects, GL-T1-2), its kind is read from that fd, and only a regular file is opened for reading, through
/// `/proc/self/fd/N` (the same inode, whatever happens to the path meanwhile). Without `/proc` the file is opened
/// directly and refused after the open, as it is elsewhere.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) fn open_regular(
    dir: BorrowedFd<'_>,
    rel: &Path,
) -> Result<(OwnedFd, rustix::fs::Stat), FsError> {
    use rustix::fs::{FileType, Mode, OFlags, fstat};
    use rustix::io::Errno;
    use std::os::fd::AsRawFd;
    let pin = raw_open(Some(dir), rel, How::Pin(Kind::File))?;
    let st = fstat(&pin)?;
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
        return Err(FsError::NotRegular);
    }
    let via = format!("{}/self/fd/{}", super::PROC, pin.as_raw_fd());
    let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOCTTY;
    match rustix::fs::open(&via, flags, Mode::empty()) {
        Ok(fd) => {
            // the same file, checked again on the fd that reads
            let st = fstat(&fd)?;
            if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
                return Err(FsError::NotRegular);
            }
            Ok((fd, st))
        }
        Err(Errno::NOENT) => open_regular_direct(dir, rel),
        Err(e) => Err(e.into()),
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub(crate) fn open_regular(
    dir: BorrowedFd<'_>,
    rel: &Path,
) -> Result<(OwnedFd, rustix::fs::Stat), FsError> {
    open_regular_direct(dir, rel)
}

/// The test seam on the `openat2` wrapper: an errno to return instead of making the call, and a count of the
/// calls made, per thread. Linux and Android only (the only `openat2` targets).
#[cfg(all(test, any(target_os = "linux", target_os = "android")))]
pub(crate) mod seam {
    use rustix::io::Errno;
    use std::cell::Cell;

    thread_local! {
        static INJECT: Cell<Option<Errno>> = const { Cell::new(None) };
        static CALLS: Cell<u32> = const { Cell::new(0) };
    }

    /// Sets the errno every later `openat2` on this thread returns (`None`: make real calls), and zeroes the count.
    pub(crate) fn inject(errno: Option<Errno>) {
        INJECT.with(|c| c.set(errno));
        CALLS.with(|c| c.set(0));
    }

    pub(crate) fn calls() -> u32 {
        CALLS.with(Cell::get)
    }

    /// Counts the call; `Some(errno)` when one is injected.
    pub(crate) fn hit() -> Option<Errno> {
        CALLS.with(|c| c.set(c.get() + 1));
        INJECT.with(Cell::get)
    }
}

// The seam's tests: Linux and Android (openat2). Android: same kernel interface, same tests.
#[cfg(all(test, any(target_os = "linux", target_os = "android")))]
mod no_link_syscall {
    use std::os::fd::AsFd;

    use rustix::io::Errno;

    use super::seam;
    use crate::open::tests::tree;
    use crate::open::{open_beneath, open_path};
    use crate::{FsError, Kind};
    use std::path::Path;

    #[test]
    fn dotdot_is_escapes_before_any_syscall() {
        let (_root, fd) = tree();
        seam::inject(Some(Errno::IO));
        // The control: a path that passes the check reaches the (failing) syscall.
        assert!(matches!(
            open_beneath(fd.as_fd(), Path::new("b/f"), Kind::Any),
            Err(FsError::Io(_))
        ));
        assert_eq!(seam::calls(), 1);
        for rel in ["..", "a/../b", "b/f/..", "/etc", "/"] {
            let r = open_beneath(fd.as_fd(), Path::new(rel), Kind::Any);
            assert!(matches!(r, Err(FsError::Escapes)), "{rel}: {r:?}");
            let r = crate::read::read_regular(fd.as_fd(), Path::new(rel), 16);
            assert!(matches!(r, Err(FsError::Escapes)), "read {rel}: {r:?}");
            let r = crate::write::write_regular(fd.as_fd(), Path::new(rel), b"x", 0o644);
            assert!(matches!(r, Err(FsError::Escapes)), "write {rel}: {r:?}");
        }
        assert_eq!(seam::calls(), 1, "a refused path made a syscall");
        seam::inject(None);
    }

    #[test]
    fn no_openat2_is_unsupported_not_a_fallback() {
        let (root, fd) = tree();
        for errno in [Errno::NOSYS, Errno::INVAL] {
            seam::inject(Some(errno));
            let unsupported = |r: Result<(), FsError>, what: &str| match r {
                Err(FsError::Unsupported(why)) => {
                    assert!(why.contains("openat2"), "{what}: {why}")
                }
                other => panic!("{what} with {errno:?}: {other:?}"),
            };
            unsupported(
                open_path(&root.path().join("b/f"), Kind::File).map(drop),
                "open_path",
            );
            unsupported(
                open_path(Path::new("/"), Kind::Dir).map(drop),
                "open_path /",
            );
            unsupported(
                open_beneath(fd.as_fd(), Path::new("b/f"), Kind::File).map(drop),
                "open_beneath",
            );
            unsupported(
                crate::read::read_regular(fd.as_fd(), Path::new("b/f"), 16).map(drop),
                "read_regular",
            );
            unsupported(
                crate::write::write_regular(fd.as_fd(), Path::new("b/g"), b"x", 0o644),
                "write_regular",
            );
            unsupported(
                crate::trusted::trusted_program(&[Path::new("/usr/bin/env")]).map(drop),
                "trusted_program",
            );
            assert!(
                !root.path().join("b/g").exists(),
                "a write went through another path"
            );
        }
        seam::inject(None);
        // The control: without the injected errno the same calls work.
        open_path(&root.path().join("b/f"), Kind::File).unwrap();
        assert_eq!(
            crate::read::read_regular(fd.as_fd(), Path::new("b/f"), 16).unwrap(),
            b"x"
        );
    }
}
