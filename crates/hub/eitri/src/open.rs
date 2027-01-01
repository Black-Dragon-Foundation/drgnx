//! Opens that refuse every link (Task 1). Linux and Android: `openat2` with `RESOLVE_NO_SYMLINKS`
//! (`any(target_os = "linux", target_os = "android")`: a kernel fact); macOS: `O_NOFOLLOW_ANY`.

use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path};

use rustix::fs::{FileType, fstat};
use rustix::io::Errno;

use crate::FsError;

/// What `open_path` and `open_beneath` accept at the end of the path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Dir,
    File,
    Any,
}

/// An open file or directory and the identity it was checked under. The fd is what was checked: pass it on
/// (bind it by fd, read through it) instead of opening the path again.
#[derive(Debug)]
pub struct Pinned {
    pub fd: OwnedFd,
    pub dev: u64,
    pub ino: u64,
    pub is_dir: bool,
}

/// Opens the absolute path `abs` without following a link in any component, then checks the kind on the fd.
///
/// Linux and Android: `openat2(O_PATH | O_CLOEXEC [| O_DIRECTORY], RESOLVE_NO_SYMLINKS | RESOLVE_NO_MAGICLINKS)`.
/// macOS: `open(O_RDONLY | O_NONBLOCK | O_CLOEXEC | O_NOCTTY | O_NOFOLLOW_ANY [| O_DIRECTORY])`. A kernel without
/// `openat2` gives `Unsupported`: there is never a fallback that resolves by path.
pub(crate) fn open_path(abs: &Path, kind: Kind) -> Result<Pinned, FsError> {
    no_nul(abs)?;
    if !abs.is_absolute() {
        return Err(invalid("open_path needs an absolute path"));
    }
    pin(raw_open(None, abs, How::Pin(kind))?, kind)
}

/// Opens `rel` beneath `dir` without following a link in any component and without leaving `dir`. An absolute
/// `rel`, or one with a `..` component, is `Escapes` before any syscall.
pub fn open_beneath(dir: BorrowedFd<'_>, rel: &Path, kind: Kind) -> Result<Pinned, FsError> {
    checked_rel(rel)?;
    pin(raw_open(Some(dir), rel, How::Pin(kind))?, kind)
}

/// `rel` stays beneath its directory (no root, no `..`; checked on the components, before any syscall) and holds
/// no NUL byte.
pub(crate) fn checked_rel(rel: &Path) -> Result<(), FsError> {
    if !rel
        .components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return Err(FsError::Escapes);
    }
    no_nul(rel)
}

/// A NUL byte would end the C string early: refused here, so it is never mistaken for the kernel's `EINVAL`.
fn no_nul(p: &Path) -> Result<(), FsError> {
    if p.as_os_str().as_bytes().contains(&0) {
        Err(invalid("a NUL byte in the path"))
    } else {
        Ok(())
    }
}

pub(crate) fn invalid(why: &'static str) -> FsError {
    FsError::Io(io::Error::new(io::ErrorKind::InvalidInput, why))
}

fn pin(fd: OwnedFd, kind: Kind) -> Result<Pinned, FsError> {
    let st = fstat(&fd)?;
    let ft = FileType::from_raw_mode(st.st_mode);
    let is_dir = ft == FileType::Directory;
    #[allow(clippy::unnecessary_cast)] // st_dev is i32 on macOS, u64 on Linux and Android
    let (dev, ino) = (st.st_dev as u64, st.st_ino as u64);
    match kind {
        Kind::Dir if !is_dir => Err(FsError::NotDir),
        Kind::File if ft != FileType::RegularFile => Err(FsError::NotRegular),
        _ => Ok(Pinned {
            fd,
            dev,
            ino,
            is_dir,
        }),
    }
}

/// What [`stat_beneath`] tells of a file: enough to see that it changed (its identity, size, both times, and who may read
/// it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Meta {
    pub dev: u64,
    pub ino: u64,
    pub size: u64,
    /// Modification and status-change times, nanoseconds since the epoch.
    pub mtime_ns: i128,
    pub ctime_ns: i128,
    /// The type and permission bits, and the owner.
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub regular: bool,
}

/// The [`Meta`] of a status an `fstat` gave.
#[allow(clippy::unnecessary_cast)] // the fields' types differ between Linux, Android and macOS
pub(crate) fn meta_of(st: &rustix::fs::Stat) -> Meta {
    Meta {
        dev: st.st_dev as u64,
        ino: st.st_ino as u64,
        size: st.st_size as u64,
        mtime_ns: st.st_mtime as i128 * 1_000_000_000 + st.st_mtime_nsec as i128,
        ctime_ns: st.st_ctime as i128 * 1_000_000_000 + st.st_ctime_nsec as i128,
        mode: st.st_mode as u32,
        uid: st.st_uid as u32,
        gid: st.st_gid as u32,
        regular: FileType::from_raw_mode(st.st_mode) == FileType::RegularFile,
    }
}

/// The status of `rel` beneath `dir`, resolved as `open_beneath` resolves it (no link in any component, never outside
/// `dir`): its directory pinned, then [`stat_in`] there, so the file is never opened.
pub fn stat_beneath(dir: BorrowedFd<'_>, rel: &Path) -> Result<Meta, FsError> {
    checked_rel(rel)?;
    let name = rel
        .file_name()
        .ok_or_else(|| invalid("a path with no file name"))?;
    match rel.parent().filter(|p| !p.as_os_str().is_empty()) {
        Some(parent) => stat_in(
            open_beneath(dir, parent, Kind::Dir)?.fd.as_fd(),
            Path::new(name),
        ),
        None => stat_in(dir, Path::new(name)),
    }
}

/// The status of NAME, one component, in the directory `dir` (one `fstatat`, the link itself never followed): a link
/// is `Link`. With `dir` pinned by `open_beneath` this resolves as `stat_beneath` does, for a syscall a file.
pub fn stat_in(dir: BorrowedFd<'_>, name: &Path) -> Result<Meta, FsError> {
    let mut comps = name.components();
    if !matches!(
        (comps.next(), comps.next()),
        (Some(Component::Normal(_)), None)
    ) {
        return Err(invalid("stat_in takes one path component"));
    }
    no_nul(name)?;
    let st = rustix::fs::statat(dir, name, rustix::fs::AtFlags::SYMLINK_NOFOLLOW)?;
    if FileType::from_raw_mode(st.st_mode) == FileType::Symlink {
        return Err(FsError::Link {
            path: name.to_path_buf(),
        });
    }
    Ok(meta_of(&st))
}

/// How `raw_open` opens: an fd that pins the file (`O_PATH` where there is one), or one to read a regular file.
#[derive(Clone, Copy)]
pub(crate) enum How {
    Pin(Kind),
    Read,
}

/// The errno of a refused open, as eitri's error.
pub(crate) fn refused(e: Errno, path: &Path) -> FsError {
    match e {
        Errno::LOOP => FsError::Link {
            path: path.to_path_buf(),
        },
        Errno::NOTDIR => FsError::NotDir,
        _ => FsError::from(e),
    }
}

pub(crate) use crate::platform::open::raw_open;

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::fs;
    use std::os::fd::AsFd;
    use std::os::unix::fs::{MetadataExt, symlink};

    pub(crate) fn tree() -> (tempfile::TempDir, OwnedFd) {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("a")).unwrap();
        fs::create_dir(root.path().join("b")).unwrap();
        fs::write(root.path().join("b/f"), b"x").unwrap();
        symlink("../b", root.path().join("a/l")).unwrap();
        symlink("../b/f", root.path().join("a/lf")).unwrap();
        let fd = fs::File::open(root.path()).unwrap().into();
        (root, fd)
    }

    #[test]
    fn a_link_in_any_component_is_refused() {
        let (root, fd) = tree();
        // The temporary root's own path without links (macOS: /var → /private/var).
        let base = root.path().canonicalize().unwrap();
        // The control: the same file through no link opens, and is the file the link points at.
        let p = open_beneath(fd.as_fd(), Path::new("b/f"), Kind::File).unwrap();
        let m = fs::metadata(base.join("b/f")).unwrap();
        assert_eq!((p.dev, p.ino, p.is_dir), (m.dev(), m.ino(), false));
        let p = open_path(&base.join("b/f"), Kind::File).unwrap();
        assert_eq!((p.dev, p.ino), (m.dev(), m.ino()));

        for rel in ["a/l/f", "a/l", "a/lf"] {
            match open_beneath(fd.as_fd(), Path::new(rel), Kind::Any) {
                Err(FsError::Link { path }) => assert_eq!(path, Path::new(rel)),
                other => panic!("{rel}: {other:?}"),
            }
            let abs = base.join(rel);
            match open_path(&abs, Kind::Any) {
                Err(FsError::Link { path }) => assert_eq!(path, abs),
                other => panic!("{rel} (absolute): {other:?}"),
            }
        }
    }

    #[test]
    fn stat_beneath_sees_the_file_and_refuses_a_link() {
        let (root, fd) = tree();
        let m = fs::metadata(root.path().join("b/f")).unwrap();
        let s = stat_beneath(fd.as_fd(), Path::new("b/f")).unwrap();
        assert_eq!(
            (s.dev, s.ino, s.size, s.regular),
            (m.dev(), m.ino(), 1, true)
        );
        assert_eq!(
            s.mtime_ns,
            m.mtime() as i128 * 1_000_000_000 + m.mtime_nsec() as i128
        );
        assert!(!stat_beneath(fd.as_fd(), Path::new("b")).unwrap().regular);
        for rel in ["a/l/f", "a/lf"] {
            assert!(
                matches!(
                    stat_beneath(fd.as_fd(), Path::new(rel)),
                    Err(FsError::Link { .. })
                ),
                "{rel}"
            );
        }
        assert!(matches!(
            stat_beneath(fd.as_fd(), Path::new("../b/f")),
            Err(FsError::Escapes)
        ));
        assert!(
            stat_in(fd.as_fd(), Path::new("b/f")).is_err(),
            "one component only"
        );
        assert!(stat_in(fd.as_fd(), Path::new("..")).is_err());
    }

    #[test]
    fn the_kind_is_checked() {
        let (_root, fd) = tree();
        assert!(matches!(
            open_beneath(fd.as_fd(), Path::new("b"), Kind::File),
            Err(FsError::NotRegular)
        ));
        assert!(matches!(
            open_beneath(fd.as_fd(), Path::new("b/f"), Kind::Dir),
            Err(FsError::NotDir)
        ));
        let d = open_beneath(fd.as_fd(), Path::new("b"), Kind::Dir).unwrap();
        assert!(d.is_dir);
        assert!(
            open_beneath(fd.as_fd(), Path::new("b"), Kind::Any)
                .unwrap()
                .is_dir
        );
        assert!(open_path(Path::new("/"), Kind::Dir).unwrap().is_dir);
    }

    #[test]
    fn open_path_needs_an_absolute_path() {
        assert!(matches!(
            open_path(Path::new("usr"), Kind::Any),
            Err(FsError::Io(_))
        ));
    }

    #[test]
    fn a_nul_byte_is_refused_not_unsupported() {
        use std::os::unix::ffi::OsStrExt;
        let (_root, fd) = tree();
        let bad = Path::new(std::ffi::OsStr::from_bytes(b"b/f\0x"));
        assert!(matches!(
            open_beneath(fd.as_fd(), bad, Kind::Any),
            Err(FsError::Io(_))
        ));
        let bad = Path::new(std::ffi::OsStr::from_bytes(b"/tmp\0x"));
        assert!(matches!(open_path(bad, Kind::Any), Err(FsError::Io(_))));
    }
}
