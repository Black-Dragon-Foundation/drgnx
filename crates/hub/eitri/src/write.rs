//! Writes by a temporary file, `fsync` and `renameat`; a link at the target is replaced, never followed (Task 1).

use std::collections::hash_map::RandomState;
use std::ffi::OsStr;
use std::hash::{BuildHasher, Hasher};
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use rustix::fs::{
    AtFlags, FileType, FlockOperation, Mode, OFlags, RawMode, flock, fsync, openat, renameat,
    statat, unlinkat,
};
use rustix::io::Errno;

use crate::open::{Pinned, checked_rel, invalid, open_beneath, open_path};
use crate::{FsError, Kind};

/// Writes `bytes` to `rel` beneath `dir` through a temporary file and a rename.
///
/// The parent is opened with `open_beneath` (a link in it is refused); `.eitri-<16 hex>` is created in it with
/// `O_CREAT | O_EXCL | O_NOFOLLOW` and `mode` (less the umask), written, `fsync`ed and `renameat`ed over `rel`. An
/// existing `rel` that is neither absent, a link nor a regular file is `NotRegular`; a link at `rel` is replaced,
/// never followed. The temporary file is removed on every error. `mode` above 0o777 is refused.
pub fn write_regular(
    dir: BorrowedFd<'_>,
    rel: &Path,
    bytes: &[u8],
    mode: u32,
) -> Result<(), FsError> {
    write_with(dir, rel, mode, |file| write_all(file, bytes))
}

/// [`write_regular`] of every byte of `from`, a part at a time.
pub(crate) fn write_regular_from(
    dir: BorrowedFd<'_>,
    rel: &Path,
    from: &mut dyn io::Read,
    mode: u32,
) -> Result<(), FsError> {
    write_with(dir, rel, mode, |file| {
        crate::in_parts(from, |part| write_all(file, part)).map(|_| ())
    })
}

/// The one writer of both: `fill` writes the temporary file's bytes.
fn write_with(
    dir: BorrowedFd<'_>,
    rel: &Path,
    mode: u32,
    fill: impl FnOnce(&OwnedFd) -> Result<(), FsError>,
) -> Result<(), FsError> {
    checked_rel(rel)?;
    if mode & !0o777 != 0 {
        return Err(invalid("a mode beyond 0o777"));
    }
    // The last segment of the bytes as given (Path::components would drop a trailing `.` or `/`).
    let raw = rel.as_os_str().as_bytes();
    let last = raw.rsplit(|b| *b == b'/').next().unwrap_or_default();
    if last.is_empty() || last == b"." {
        return Err(invalid("the path names no file"));
    }
    let name = OsStr::from_bytes(last);
    let parent = match &raw[..raw.len() - last.len()] {
        [] => Path::new("."),
        p => Path::new(OsStr::from_bytes(p)),
    };
    let parent = open_beneath(dir, parent, Kind::Dir)?;
    let parent = parent.fd.as_fd();
    let (tmp, file) = create_temp(parent, mode)?;
    let done = fill(&file)
        .and_then(|()| fsync(&file).map_err(FsError::from))
        .and_then(|()| replaceable(parent, name))
        .and_then(|()| renameat(parent, &tmp, parent, name).map_err(FsError::from));
    if done.is_err() {
        if let Err(e) = unlinkat(parent, &tmp, AtFlags::empty()) {
            tracing::debug!(error = %e, "a temporary file was not removed");
        }
        return done;
    }
    // the file is `name` now, whose own locks are not this writer's: its lock goes before the sync, which can be long
    drop(file);
    sync_dir(parent)
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// How many times this thread synced a directory after a rename or a write.
    static DIR_SYNCS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    /// How many times this thread synced a whole file system ([`sync_fs`]).
    static FS_SYNCS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    /// How many metadata commits this thread made ([`crate::commit_metadata`]).
    pub(crate) static COMMITS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    /// How many files' data this thread flushed ([`crate::sync::data`]).
    pub(crate) static DATA_SYNCS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// How many files' data this thread has flushed with [`crate::sync::data`] (a test counts the difference over a step).
#[cfg(any(test, feature = "test-support"))]
pub fn data_syncs() -> u32 {
    DATA_SYNCS.with(std::cell::Cell::get)
}

/// N flushes that helper threads made for this thread's step, counted here, so [`data_syncs`] reads the step's whole
/// count (a caller that spreads its flushes over threads).
#[cfg(any(test, feature = "test-support"))]
pub fn count_data_syncs(n: u32) {
    DATA_SYNCS.with(|c| c.set(c.get() + n));
}

/// How many directory syncs this thread has made (a test counts the difference over a step).
#[cfg(any(test, feature = "test-support"))]
pub fn dir_syncs() -> u32 {
    DIR_SYNCS.with(std::cell::Cell::get)
}

/// How many syncs of a whole file system this thread has made (a test counts the difference over a step).
#[cfg(any(test, feature = "test-support"))]
pub fn fs_syncs() -> u32 {
    FS_SYNCS.with(std::cell::Cell::get)
}

/// How many metadata commits this thread has made (a test counts the difference over a step).
#[cfg(any(test, feature = "test-support"))]
pub fn metadata_commits() -> u32 {
    COMMITS.with(std::cell::Cell::get)
}

/// `fsync` of the directory itself, so a crash cannot lose the rename (GL-T1-3). The held parent may be an `O_PATH`
/// fd, which cannot `fsync`: the directory is opened again through it. A filesystem with no directory sync
/// (`EINVAL`, `ENOTSUP`) is fine.
fn sync_dir(parent: BorrowedFd<'_>) -> Result<(), FsError> {
    #[cfg(any(test, feature = "test-support"))]
    DIR_SYNCS.with(|c| c.set(c.get() + 1));
    let dir = openat(
        parent,
        ".",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    match fsync(&dir) {
        Ok(()) | Err(Errno::INVAL | Errno::NOTSUP) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// The parent of `rel`, opened beneath `dir` with `open_beneath` (a link in it is refused), and `rel`'s last name.
fn parent_of<'r>(
    dir: BorrowedFd<'_>,
    rel: &'r Path,
) -> Result<(crate::Pinned, &'r OsStr), FsError> {
    checked_rel(rel)?;
    let raw = rel.as_os_str().as_bytes();
    let last = raw.rsplit(|b| *b == b'/').next().unwrap_or_default();
    if last.is_empty() || last == b"." {
        return Err(invalid("the path names no file"));
    }
    let parent = match &raw[..raw.len() - last.len()] {
        [] => Path::new("."),
        p => Path::new(OsStr::from_bytes(p)),
    };
    Ok((
        open_beneath(dir, parent, Kind::Dir)?,
        OsStr::from_bytes(last),
    ))
}

/// Removes the leaf `rel` beneath `dir`: every component before it through `open_beneath` (a link there is refused),
/// the leaf unlinked at the parent's held fd, so a leaf that is a link is removed as a link and what it names is never
/// touched.  A leaf that is gone already is done; a directory is `NotRegular`.
pub(crate) fn remove_beneath(dir: BorrowedFd<'_>, rel: &Path) -> Result<(), FsError> {
    let (parent, name) = parent_of(dir, rel)?;
    match unlinkat(parent.fd.as_fd(), name, AtFlags::empty()) {
        Ok(()) | Err(Errno::NOENT) => Ok(()),
        Err(Errno::ISDIR) => Err(FsError::NotRegular),
        Err(e) => Err(e.into()),
    }
}

/// Makes `rel` beneath `dir` a link holding the bytes `target`, never resolved: the parent through `open_beneath` (a
/// link in it is refused), the link made at a temporary name with `symlinkat` at the parent's held fd, then
/// `renameat`ed over `rel`.  An old leaf that is a link or a regular file is replaced, never followed; anything else is
/// `NotRegular`.  An empty target, or one with a NUL byte, is refused.
pub fn symlink_beneath(dir: BorrowedFd<'_>, rel: &Path, target: &[u8]) -> Result<(), FsError> {
    if target.is_empty() || target.contains(&0) {
        return Err(invalid("a link target that is empty or holds a NUL byte"));
    }
    let (parent, name) = parent_of(dir, rel)?;
    let parent = parent.fd.as_fd();
    let mut made = None;
    for _ in 0..16 {
        let tmp = temp_name();
        match rustix::fs::symlinkat(OsStr::from_bytes(target), parent, tmp.as_str()) {
            Ok(()) => {
                made = Some(tmp);
                break;
            }
            Err(Errno::EXIST) => continue,
            Err(e) => return Err(e.into()),
        }
    }
    let tmp = made.ok_or_else(|| {
        FsError::Io(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "no free temporary name",
        ))
    })?;
    let done = replaceable(parent, name)
        .and_then(|()| renameat(parent, tmp.as_str(), parent, name).map_err(FsError::from));
    if done.is_err()
        && let Err(e) = unlinkat(parent, tmp.as_str(), AtFlags::empty())
    {
        tracing::debug!(error = %e, "a temporary symlink was not removed");
    }
    done
}

/// Replaces the file at the absolute path `abs` with `bytes`: the parent opened with `open_path` (a link in any
/// component is refused), then [`write_regular`] there, so a link at `abs` is replaced and never followed, and a
/// reader sees the old bytes or the new ones, never a part. An existing regular file keeps its permission bits; a new
/// file gets 0o666 less the umask (as `std::fs::write`). On an error the old file is left as it was.
pub fn replace_file(abs: &Path, bytes: &[u8]) -> Result<(), FsError> {
    let (Some(parent), Some(name)) = (abs.parent(), abs.file_name()) else {
        return Err(invalid("the path names no file"));
    };
    let parent = open_path(parent, Kind::Dir)?;
    let dir = parent.fd.as_fd();
    let old = statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)
        .ok()
        .filter(|st| FileType::from_raw_mode(st.st_mode) == FileType::RegularFile);
    #[allow(clippy::unnecessary_cast)] // st_mode is u16 on macOS, u32 on Linux and Android
    let mode = old.map_or(0o666, |st| st.st_mode as u32 & 0o777);
    write_regular(dir, Path::new(name), bytes, mode)
}

/// [`replace_file`] for a file that must not be readable by others (a token, a key, a private config): the new file has
/// exactly `mode` (less the umask), whatever the old one had. `mode` above 0o777 is refused.
pub fn replace_file_mode(abs: &Path, bytes: &[u8], mode: u32) -> Result<(), FsError> {
    let (Some(parent), Some(name)) = (abs.parent(), abs.file_name()) else {
        return Err(invalid("the path names no file"));
    };
    let parent = open_path(parent, Kind::Dir)?;
    write_regular(parent.fd.as_fd(), Path::new(name), bytes, mode)
}

/// Makes the regular file at the absolute path `abs` with `mode` (less the umask) and opens it for writing: for a file
/// the caller streams into (an archive's member, a copy). The parent is opened with `open_path` (a link in any
/// component is refused); the file is made with `O_CREAT | O_EXCL | O_NOFOLLOW`, so a name that exists, a link
/// included, is `Io` of kind `AlreadyExists` and is not touched. `mode` above 0o777 is refused.
pub fn create_exclusive(abs: &Path, mode: u32) -> Result<std::fs::File, FsError> {
    if mode & !0o777 != 0 {
        return Err(invalid("a mode beyond 0o777"));
    }
    let (Some(parent), Some(name)) = (abs.parent(), abs.file_name()) else {
        return Err(invalid("the path names no file"));
    };
    let parent = open_path(parent, Kind::Dir)?;
    let flags = OFlags::WRONLY
        | OFlags::CREATE
        | OFlags::EXCL
        | OFlags::NOFOLLOW
        | OFlags::CLOEXEC
        | OFlags::NOCTTY;
    let fd = openat(
        parent.fd.as_fd(),
        name,
        flags,
        Mode::from_raw_mode(mode as RawMode),
    )?;
    Ok(std::fs::File::from(fd))
}

/// Opens the regular file at the absolute path `abs` for reading, and keeps it open. The parent is opened with
/// `open_path` (a link in any component is refused); the open is `O_NOFOLLOW`, so a link at `abs` is `Link`, a file
/// that is not there is an `Io` error of kind `NotFound`, and anything that is not a regular file is `NotRegular`.
pub fn open_read(abs: &Path) -> Result<std::fs::File, FsError> {
    let (Some(parent), Some(name)) = (abs.parent(), abs.file_name()) else {
        return Err(invalid("the path names no file"));
    };
    let parent = open_path(parent, Kind::Dir)?;
    let flags =
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK;
    let fd = match openat(parent.fd.as_fd(), name, flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(Errno::LOOP) => {
            return Err(FsError::Link {
                path: abs.to_path_buf(),
            });
        }
        Err(e) => return Err(e.into()),
    };
    if FileType::from_raw_mode(rustix::fs::fstat(&fd)?.st_mode) != FileType::RegularFile {
        return Err(FsError::NotRegular);
    }
    Ok(std::fs::File::from(fd))
}

/// Opens the file at `path` for reading without waiting, following links: for a file the user links on purpose (a
/// settings file kept in a dotfiles repository, a notebook). What it opened may be a FIFO or a device (it is not
/// waited for): the caller looks at `metadata()` of the open file and refuses what it will not read.
pub fn open_following(path: &Path) -> Result<std::fs::File, FsError> {
    let abs = std::path::absolute(path)?;
    let fd = openat(
        rustix::fs::CWD,
        &abs,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK,
        Mode::empty(),
    )?;
    Ok(std::fs::File::from(fd))
}

/// Creates the empty regular file at the absolute path `abs` with exactly `mode` (the umask does not narrow it; the
/// file is born with that mode, never widened first), for a file another program fills (a database). The parent is
/// opened with `open_path` (a link in any component is refused); the file is made with `O_CREAT | O_EXCL | O_NOFOLLOW`.
/// `Ok(true)` when it was made, `Ok(false)` when the name was taken already (whatever it is: it is not touched).
/// `mode` above 0o777 is refused.
pub fn create_new(abs: &Path, mode: u32) -> Result<bool, FsError> {
    create_new_with(abs, mode, false)
}

/// [`create_new`] for a file that is rewritten in place all day and that another program can make again (a derived
/// store's database or its `-wal` and `-shm`): on btrfs the new, empty file gets NOCOW before anything is written to it
/// (`chattr +C`: no copy-on-write, so no extents scattered by in-place writes; it also means no data checksums and no
/// compression for the file). On any other file system the file is made as `create_new` makes it. An error of the flag
/// leaves the file made (empty, copy-on-write): the caller tells it and goes on.
pub fn create_new_nocow(abs: &Path, mode: u32) -> Result<bool, FsError> {
    create_new_with(abs, mode, true)
}

fn create_new_with(abs: &Path, mode: u32, nocow: bool) -> Result<bool, FsError> {
    if mode & !0o777 != 0 {
        return Err(invalid("a mode beyond 0o777"));
    }
    let (Some(parent), Some(name)) = (abs.parent(), abs.file_name()) else {
        return Err(invalid("the path names no file"));
    };
    let parent = open_path(parent, Kind::Dir)?;
    let dir = parent.fd.as_fd();
    let flags = OFlags::WRONLY
        | OFlags::CREATE
        | OFlags::EXCL
        | OFlags::NOFOLLOW
        | OFlags::CLOEXEC
        | OFlags::NOCTTY;
    match openat(dir, name, flags, Mode::from_raw_mode(mode as RawMode)) {
        Ok(fd) => {
            // the umask may have narrowed the mode `openat` was given
            rustix::fs::fchmod(&fd, Mode::from_raw_mode(mode as RawMode))?;
            if nocow {
                crate::cow::set_nocow(fd.as_fd())?;
            }
            Ok(true)
        }
        Err(Errno::EXIST) => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// Opens the regular file at the absolute path `abs` for reading and writing, creating it with `mode` (less the umask)
/// when it is absent, and never truncating it: the file a process holds a lock on (`File::try_lock`). The parent is
/// opened with `open_path` (a link in any component is refused); the open is `O_NOFOLLOW`, so a link at `abs` is
/// `Link`, and anything that is not a regular file is `NotRegular`. `mode` above 0o777 is refused.
pub fn open_lock(abs: &Path, mode: u32) -> Result<std::fs::File, FsError> {
    if mode & !0o777 != 0 {
        return Err(invalid("a mode beyond 0o777"));
    }
    let (Some(parent), Some(name)) = (abs.parent(), abs.file_name()) else {
        return Err(invalid("the path names no file"));
    };
    let parent = open_path(parent, Kind::Dir)?;
    let flags = OFlags::RDWR
        | OFlags::CREATE
        | OFlags::NOFOLLOW
        | OFlags::CLOEXEC
        | OFlags::NOCTTY
        | OFlags::NONBLOCK;
    let fd = match openat(
        parent.fd.as_fd(),
        name,
        flags,
        Mode::from_raw_mode(mode as RawMode),
    ) {
        Ok(fd) => fd,
        Err(Errno::LOOP) => {
            return Err(FsError::Link {
                path: abs.to_path_buf(),
            });
        }
        // A directory refuses a read-write open at once (before the `fstat` below): it is the same answer.
        Err(Errno::ISDIR) => return Err(FsError::NotRegular),
        Err(e) => return Err(e.into()),
    };
    let st = rustix::fs::fstat(&fd)?;
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
        return Err(FsError::NotRegular);
    }
    Ok(std::fs::File::from(fd))
}

/// Opens the regular file at the absolute path `abs` for appending (a log): made with `create` as its mode (less the
/// umask) when it is absent, and left as it is when it is not; never truncated. The parent is opened with `open_path`
/// (a link in any component is refused); the open is `O_NOFOLLOW`, so a link at `abs` is `Link`, and anything that is not a
/// regular file is `NotRegular`. With `create` `None` an absent file is an `Io` error of kind `NotFound`; a mode above
/// 0o777 is refused.
pub fn open_append(abs: &Path, create: Option<u32>) -> Result<std::fs::File, FsError> {
    if create.is_some_and(|m| m & !0o777 != 0) {
        return Err(invalid("a mode beyond 0o777"));
    }
    let (Some(parent), Some(name)) = (abs.parent(), abs.file_name()) else {
        return Err(invalid("the path names no file"));
    };
    let parent = open_path(parent, Kind::Dir)?;
    let mut flags = OFlags::WRONLY
        | OFlags::APPEND
        | OFlags::NOFOLLOW
        | OFlags::CLOEXEC
        | OFlags::NOCTTY
        | OFlags::NONBLOCK;
    if create.is_some() {
        flags |= OFlags::CREATE;
    }
    let mode = Mode::from_raw_mode(create.unwrap_or(0) as RawMode);
    let fd = match openat(parent.fd.as_fd(), name, flags, mode) {
        Ok(fd) => fd,
        Err(Errno::LOOP) => {
            return Err(FsError::Link {
                path: abs.to_path_buf(),
            });
        }
        Err(e) => return Err(e.into()),
    };
    if FileType::from_raw_mode(rustix::fs::fstat(&fd)?.st_mode) != FileType::RegularFile {
        return Err(FsError::NotRegular);
    }
    Ok(std::fs::File::from(fd))
}

/// Renames the directory `from` to `to` (absolute paths, each parent opened with `open_path`, so a link in either is
/// refused). `from` must be a directory itself: a link (even to a directory) is `Link`, anything else `NotDir`. As
/// `rename(2)`, `to` is replaced when it is an empty directory; both parents are synced.
pub fn rename_dir(from: &Path, to: &Path) -> Result<(), FsError> {
    rename_entry(from, to, FileType::Directory, FsError::NotDir)
}

/// Renames the regular file `from` to `to` (absolute paths, each parent opened with `open_path`, so a link in either
/// is refused), for a file too large to rewrite through [`replace_file`]. `from` must be a regular file itself: a link
/// is `Link`, anything else `NotRegular`. As `rename(2)`, `to` is replaced; both parents are synced.
pub fn rename_file(from: &Path, to: &Path) -> Result<(), FsError> {
    rename_entry(from, to, FileType::RegularFile, FsError::NotRegular)
}

/// Swaps the regular files `a` and `b` in one step (absolute paths, each parent opened with `open_path`, so a link in
/// either is refused): `renameat2(RENAME_EXCHANGE)` on Linux, `renameatx_np(RENAME_SWAP)` on macOS. Whatever `b` held
/// is at `a` afterwards, so a writer that swaps its new bytes in never loses the bytes it displaced. Where the call is
/// missing (an old kernel, a file system without it), `Unsupported` names it; there is no fallback. Both parents are
/// synced.
pub(crate) fn exchange(a: &Path, b: &Path) -> Result<(), FsError> {
    let (a_dir, b_dir) = exchange_dirs(a, b, FileType::RegularFile)?;
    sync_dir(b_dir.fd.as_fd())?;
    sync_dir(a_dir.fd.as_fd())
}

/// [`exchange`] with no sync: an error says that nothing moved. The caller syncs both parents.
pub(crate) fn exchange_unsynced(a: &Path, b: &Path) -> Result<(), FsError> {
    exchange_dirs(a, b, FileType::RegularFile).map(|_| ())
}

/// [`exchange`] of two folders: a tree takes another's place with no moment with none.
pub(crate) fn exchange_folders(a: &Path, b: &Path) -> Result<(), FsError> {
    let (a_dir, b_dir) = exchange_dirs(a, b, FileType::Directory)?;
    sync_dir(b_dir.fd.as_fd())?;
    sync_dir(a_dir.fd.as_fd())
}

/// The exchange of [`exchange`]: the two parents.
fn exchange_dirs(a: &Path, b: &Path, kind: FileType) -> Result<(Pinned, Pinned), FsError> {
    let (Some(a_parent), Some(a_name), Some(b_parent), Some(b_name)) =
        (a.parent(), a.file_name(), b.parent(), b.file_name())
    else {
        return Err(invalid("a path names nothing to exchange"));
    };
    let a_dir = open_path(a_parent, Kind::Dir)?;
    let b_dir = open_path(b_parent, Kind::Dir)?;
    let (a_fd, b_fd) = (a_dir.fd.as_fd(), b_dir.fd.as_fd());
    for (fd, name, path) in [(a_fd, a_name, a), (b_fd, b_name, b)] {
        let st = statat(fd, name, AtFlags::SYMLINK_NOFOLLOW)?;
        match FileType::from_raw_mode(st.st_mode) {
            found if found == kind => {}
            FileType::Symlink => {
                return Err(FsError::Link {
                    path: path.to_path_buf(),
                });
            }
            _ => return Err(FsError::NotRegular),
        }
    }
    match rustix::fs::renameat_with(
        a_fd,
        a_name,
        b_fd,
        b_name,
        rustix::fs::RenameFlags::EXCHANGE,
    ) {
        Ok(()) => {}
        Err(Errno::INVAL | Errno::NOSYS | Errno::NOTSUP) => {
            return Err(FsError::Unsupported(EXCHANGE_CALL));
        }
        Err(e) => return Err(e.into()),
    }
    Ok((a_dir, b_dir))
}

/// Renames the regular file `from` to `to` only when nothing has that name, a link included (absolute paths, each parent
/// opened with `open_path`): `renameat2(RENAME_NOREPLACE)` on Linux, `renameatx_np(RENAME_EXCL)` on macOS. `Ok(true)` when
/// it did, `Ok(false)` when the name is taken: then nothing moved. A file system without that call gets a hard link and the
/// removal of `from`, which refuses a taken name too; where it has no hard links either, `Unsupported` says so. There is
/// no plain rename, which would replace what another program made in that moment. Both parents are synced.
pub(crate) fn rename_new(from: &Path, to: &Path) -> Result<bool, FsError> {
    let Some((from_dir, to_dir)) = rename_new_dirs(from, to)? else {
        return Ok(false);
    };
    sync_dir(to_dir.fd.as_fd())?;
    sync_dir(from_dir.fd.as_fd())?;
    Ok(true)
}

/// [`rename_new`] with no sync: an error says that nothing moved. The caller syncs both parents.
pub(crate) fn rename_new_unsynced(from: &Path, to: &Path) -> Result<bool, FsError> {
    Ok(rename_new_dirs(from, to)?.is_some())
}

/// The rename of [`rename_new`]: the two parents, or none when the name is taken.
fn rename_new_dirs(from: &Path, to: &Path) -> Result<Option<(Pinned, Pinned)>, FsError> {
    let (Some(from_parent), Some(from_name), Some(to_parent), Some(to_name)) =
        (from.parent(), from.file_name(), to.parent(), to.file_name())
    else {
        return Err(invalid("a path names nothing to rename"));
    };
    let from_dir = open_path(from_parent, Kind::Dir)?;
    let to_dir = open_path(to_parent, Kind::Dir)?;
    let (from_fd, to_fd) = (from_dir.fd.as_fd(), to_dir.fd.as_fd());
    match FileType::from_raw_mode(statat(from_fd, from_name, AtFlags::SYMLINK_NOFOLLOW)?.st_mode) {
        FileType::RegularFile => {}
        FileType::Symlink => {
            return Err(FsError::Link {
                path: from.to_path_buf(),
            });
        }
        _ => return Err(FsError::NotRegular),
    }
    let flags = rustix::fs::RenameFlags::NOREPLACE;
    match rustix::fs::renameat_with(from_fd, from_name, to_fd, to_name, flags) {
        Ok(()) => {}
        Err(Errno::EXIST) => return Ok(None),
        Err(Errno::INVAL | Errno::NOSYS | Errno::NOTSUP) => {
            if !rename_by_link(from_fd, from_name, to_fd, to_name)? {
                return Ok(None);
            }
        }
        Err(e) => return Err(e.into()),
    }
    Ok(Some((from_dir, to_dir)))
}

/// [`rename_new`] on a file system without that rename: a hard link, which takes only a free name, then the old name gone.
fn rename_by_link(
    from_dir: BorrowedFd<'_>,
    from: &OsStr,
    to_dir: BorrowedFd<'_>,
    to: &OsStr,
) -> Result<bool, FsError> {
    match rustix::fs::linkat(from_dir, from, to_dir, to, AtFlags::empty()) {
        Ok(()) => {
            if let Err(e) = unlinkat(from_dir, from, AtFlags::empty()) {
                // the file has both names: the new one goes, so an error says that nothing moved
                unlinkat(to_dir, to, AtFlags::empty())?;
                return Err(e.into());
            }
            Ok(true)
        }
        Err(Errno::EXIST) => Ok(false),
        Err(Errno::PERM | Errno::NOSYS | Errno::NOTSUP) => {
            Err(FsError::Unsupported("a rename that replaces nothing"))
        }
        Err(e) => Err(e.into()),
    }
}

/// The call [`exchange`] makes, as an `Unsupported` error names it.
#[cfg(target_os = "linux")]
const EXCHANGE_CALL: &str = "renameat2(RENAME_EXCHANGE)";
#[cfg(target_os = "macos")]
const EXCHANGE_CALL: &str = "renameatx_np(RENAME_SWAP)";

/// Replaces the file at `dest` with `bytes` through the temporary file `tmp` the caller names (its name is part of a
/// protocol: an editor's own save ignores `<file>.drgnx-tmp`, a test holds a pipe there to make the disk slow): `tmp` is
/// opened for writing (made when absent, emptied, a link at it refused; the open waits for what is there, a pipe
/// included), written whole, synced where the file system can, and renamed over `dest`. Both parents are opened with
/// `open_path` (a link in any component is refused) and synced. Where `tmp` stays is a failure's: it is not removed.
pub fn replace_via(tmp: &Path, dest: &Path, bytes: &[u8]) -> Result<(), FsError> {
    let (Some(tmp_parent), Some(tmp_name), Some(dest_parent), Some(dest_name)) = (
        tmp.parent(),
        tmp.file_name(),
        dest.parent(),
        dest.file_name(),
    ) else {
        return Err(invalid("a path names no file"));
    };
    let tmp_dir = open_path(tmp_parent, Kind::Dir)?;
    let dest_dir = open_path(dest_parent, Kind::Dir)?;
    let flags = OFlags::WRONLY
        | OFlags::CREATE
        | OFlags::TRUNC
        | OFlags::NOFOLLOW
        | OFlags::CLOEXEC
        | OFlags::NOCTTY;
    let fd = match openat(
        tmp_dir.fd.as_fd(),
        tmp_name,
        flags,
        Mode::from_raw_mode(0o644),
    ) {
        Ok(fd) => fd,
        Err(Errno::LOOP) => {
            return Err(FsError::Link {
                path: tmp.to_path_buf(),
            });
        }
        Err(e) => return Err(e.into()),
    };
    let mut rest = bytes;
    while !rest.is_empty() {
        match rustix::io::write(&fd, rest) {
            Ok(n) => rest = &rest[n..],
            Err(Errno::INTR) => continue,
            Err(e) => return Err(e.into()),
        }
    }
    // a pipe or a file system with no sync says so with EINVAL: nothing to wait for there
    match fsync(&fd) {
        Ok(()) | Err(Errno::INVAL) => {}
        Err(e) => return Err(e.into()),
    }
    drop(fd);
    renameat(tmp_dir.fd.as_fd(), tmp_name, dest_dir.fd.as_fd(), dest_name)?;
    sync_dir(dest_dir.fd.as_fd())?;
    sync_dir(tmp_dir.fd.as_fd())
}

/// Renames the unix socket `from` to `to` (absolute paths, each parent opened with `open_path`, so a link in either is
/// refused): a bound socket's path moved to the name clients dial. `from` must be a socket itself: a link is `Link`,
/// anything else `NotRegular`. As `rename(2)`, `to` is replaced; both parents are synced.
pub fn rename_socket(from: &Path, to: &Path) -> Result<(), FsError> {
    rename_entry(from, to, FileType::Socket, FsError::NotRegular)
}

/// Writes `bytes` into the existing regular file at the absolute path `abs`, in place: no temporary file and no rename,
/// the file is neither created nor replaced (its inode, and any lock held on it, stay; its old content is emptied first). For a file that is a control (a cgroup's `cpuset.cpus`), where a temporary
/// file cannot be made beside it and one `write(2)` is the whole change. The parent is opened with `open_path` (a link
/// in any component is refused); the open is `O_NOFOLLOW`, so a link at `abs` is `Link`, a file that is not there is
/// an `Io` error of kind `NotFound`, and anything that is not a regular file is `NotRegular`.
pub fn write_in_place(abs: &Path, bytes: &[u8]) -> Result<(), FsError> {
    let (Some(parent), Some(name)) = (abs.parent(), abs.file_name()) else {
        return Err(invalid("the path names no file"));
    };
    let parent = open_path(parent, Kind::Dir)?;
    let flags = OFlags::WRONLY
        | OFlags::TRUNC
        | OFlags::NOFOLLOW
        | OFlags::CLOEXEC
        | OFlags::NOCTTY
        | OFlags::NONBLOCK;
    let fd = match openat(parent.fd.as_fd(), name, flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(Errno::LOOP) => {
            return Err(FsError::Link {
                path: abs.to_path_buf(),
            });
        }
        Err(e) => return Err(e.into()),
    };
    if FileType::from_raw_mode(rustix::fs::fstat(&fd)?.st_mode) != FileType::RegularFile {
        return Err(FsError::NotRegular);
    }
    let mut rest = bytes;
    while !rest.is_empty() {
        match rustix::io::write(&fd, rest) {
            Ok(n) => rest = &rest[n..],
            Err(Errno::INTR) => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

/// Opens the existing regular file at the absolute path `abs` for reading and writing without blocking, and keeps it
/// open: a kernel trigger file (`/proc/pressure/memory`, a cgroup's `memory.pressure`), which is armed by a write and
/// then polled on the same descriptor, or a file another step made that is filled or touched in place. The parent is opened with `open_path` (a link in any component is refused); the
/// open is `O_NOFOLLOW`, so a link at `abs` is `Link`, a file that is not there is an `Io` error of kind `NotFound`, and
/// anything that is not a regular file is `NotRegular`. Nothing is created or truncated.
pub fn open_existing(abs: &Path) -> Result<std::fs::File, FsError> {
    let (Some(parent), Some(name)) = (abs.parent(), abs.file_name()) else {
        return Err(invalid("the path names no file"));
    };
    let parent = open_path(parent, Kind::Dir)?;
    let flags =
        OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK;
    let fd = match openat(parent.fd.as_fd(), name, flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(Errno::LOOP) => {
            return Err(FsError::Link {
                path: abs.to_path_buf(),
            });
        }
        // a directory refuses a write open before any type check can name it
        Err(Errno::ISDIR) => return Err(FsError::NotRegular),
        Err(e) => return Err(e.into()),
    };
    if FileType::from_raw_mode(rustix::fs::fstat(&fd)?.st_mode) != FileType::RegularFile {
        return Err(FsError::NotRegular);
    }
    Ok(std::fs::File::from(fd))
}

/// Renames the regular file `from` to `to` as [`rename_file`] does, with NO directory sync: the caller makes a whole tree
/// durable in one step ([`sync_fs`]) instead of two `fsync`s a file (proof ipf9: a fetch's 40,934 files took 10 minutes).
pub fn rename_file_unsynced(from: &Path, to: &Path) -> Result<(), FsError> {
    rename_entry_with(from, to, FileType::RegularFile, FsError::NotRegular, false)
}

/// Renames the directory `from` to `to` as [`rename_dir`] does, with NO directory sync: the caller makes its many renames
/// durable in one step ([`sync_fs`]). On btrfs each directory sync waits for the tree log and a device flush (desktop,
/// 2026-12-21: a merge of 1,059 entries spent 238 s in the four syncs each entry cost).
pub fn rename_dir_unsynced(from: &Path, to: &Path) -> Result<(), FsError> {
    rename_entry_with(from, to, FileType::Directory, FsError::NotDir, false)
}

/// The link `from` moved to `to` as a link, with NO directory sync (the caller commits both parents, as for
/// [`rename_file_unsynced`]): the narrow door through the rule that no rename moves a link. Its text, read at `from`'s
/// parent fd and never resolved, must be TARGET (the text the caller checked: a link that changed after the check is
/// `Escapes`); `from` that is no link is `NotRegular`; `to` must be free (an entry there is `AlreadyExists`, never
/// replaced). Each parent is opened with `open_path` (a link in any component is refused).
pub fn place_link_unsynced(from: &Path, to: &Path, target: &[u8]) -> Result<(), FsError> {
    let (Some(from_parent), Some(from_name), Some(to_parent), Some(to_name)) =
        (from.parent(), from.file_name(), to.parent(), to.file_name())
    else {
        return Err(invalid("a path names nothing to place"));
    };
    let from_dir = open_path(from_parent, Kind::Dir)?;
    let to_dir = open_path(to_parent, Kind::Dir)?;
    let (from_fd, to_fd) = (from_dir.fd.as_fd(), to_dir.fd.as_fd());
    let st = statat(from_fd, from_name, AtFlags::SYMLINK_NOFOLLOW)?;
    if FileType::from_raw_mode(st.st_mode) != FileType::Symlink {
        return Err(FsError::NotRegular);
    }
    let text = rustix::fs::readlinkat(from_fd, from_name, Vec::new())?;
    if text.as_bytes() != target {
        return Err(FsError::Escapes);
    }
    match statat(to_fd, to_name, AtFlags::SYMLINK_NOFOLLOW) {
        Err(Errno::NOENT) => {}
        Ok(_) => {
            return Err(FsError::Io(io::Error::from(io::ErrorKind::AlreadyExists)));
        }
        Err(e) => return Err(e.into()),
    }
    renameat(from_fd, from_name, to_fd, to_name)?;
    Ok(())
}

/// The directory DIR opened for a sync or a `statfs` (read only, no link followed on the way).
pub(crate) fn open_dir_fd(dir: &Path) -> Result<rustix::fd::OwnedFd, FsError> {
    let dir = open_path(dir, Kind::Dir)?;
    Ok(openat(
        dir.fd.as_fd(),
        ".",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?)
}

/// Everything written so far on the file system that holds DIR is on disk when this returns: one `syncfs` (Linux), or an
/// `fsync` of DIR itself where there is none. A filesystem with no sync (`EINVAL`, `ENOTSUP`) is fine.
pub fn sync_fs(dir: &Path) -> Result<(), FsError> {
    #[cfg(any(test, feature = "test-support"))]
    FS_SYNCS.with(|c| c.set(c.get() + 1));
    let fd = open_dir_fd(dir)?;
    #[cfg(target_os = "linux")]
    let done = rustix::fs::syncfs(&fd);
    #[cfg(not(target_os = "linux"))]
    let done = fsync(&fd);
    match done {
        Ok(()) | Err(Errno::INVAL | Errno::NOTSUP) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// `from` renamed to `to` when `from` is itself of type WANT (else a link is `Link` and any other type REFUSED).
fn rename_entry(from: &Path, to: &Path, want: FileType, refused: FsError) -> Result<(), FsError> {
    rename_entry_with(from, to, want, refused, true)
}

/// [`rename_entry`], with both parents synced after the rename when SYNC.
fn rename_entry_with(
    from: &Path,
    to: &Path,
    want: FileType,
    refused: FsError,
    sync: bool,
) -> Result<(), FsError> {
    let (Some(from_parent), Some(from_name), Some(to_parent), Some(to_name)) =
        (from.parent(), from.file_name(), to.parent(), to.file_name())
    else {
        return Err(invalid("a path names nothing to rename"));
    };
    let from_dir = open_path(from_parent, Kind::Dir)?;
    let to_dir = open_path(to_parent, Kind::Dir)?;
    let (from_fd, to_fd) = (from_dir.fd.as_fd(), to_dir.fd.as_fd());
    let st = statat(from_fd, from_name, AtFlags::SYMLINK_NOFOLLOW)?;
    match FileType::from_raw_mode(st.st_mode) {
        t if t == want => {}
        FileType::Symlink => {
            return Err(FsError::Link {
                path: from.to_path_buf(),
            });
        }
        _ => return Err(refused),
    }
    renameat(from_fd, from_name, to_fd, to_name)?;
    if !sync {
        return Ok(());
    }
    sync_dir(to_fd)?;
    sync_dir(from_fd)
}

/// A fresh `.eitri-<16 hex>` name.
fn temp_name() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut h = RandomState::new().build_hasher();
    h.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
    h.write_u32(std::process::id());
    format!(".eitri-{:016x}", h.finish())
}

/// `.eitri-<16 hex>`, made with `O_EXCL` (a name that exists, a link included, is never opened: another is tried).
fn create_temp(parent: BorrowedFd<'_>, mode: u32) -> Result<(String, OwnedFd), FsError> {
    let flags = OFlags::WRONLY
        | OFlags::CREATE
        | OFlags::EXCL
        | OFlags::NOFOLLOW
        | OFlags::CLOEXEC
        | OFlags::NOCTTY;
    for _ in 0..16 {
        let name = temp_name();
        match openat(parent, &name, flags, Mode::from_raw_mode(mode as RawMode)) {
            Ok(fd) if own_temp(&fd)? => return Ok((name, fd)),
            // a sweep took it before its lock was held
            Ok(_) => continue,
            Err(Errno::EXIST) => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Err(FsError::Io(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no free temporary name",
    )))
}

/// Takes the lock that says that the new temporary file FD has a live writer ([`sweep_temps`]): whether the file still has its
/// name (a sweep that came between its making and this lock removed it). On a file system with no such lock the file is its
/// writer's all the same, as a sweep there takes nothing.
fn own_temp(fd: &OwnedFd) -> Result<bool, FsError> {
    if let Err(e) = flock(fd, FlockOperation::LockShared) {
        tracing::debug!(error = %e, "a temporary file takes no lock");
    }
    Ok(rustix::fs::fstat(fd)?.st_nlink > 0)
}

/// The temporary files in DIR that no live writer owns, removed; how many. A writer holds the lock of its file from its
/// making to its rename, and the kernel ends the lock with the process. A name of another form, a link and a folder stay.
pub fn sweep_temps(dir: &Path) -> io::Result<usize> {
    let dir = open_dir_fd(dir).map_err(io::Error::from)?;
    let mut names = vec![];
    for e in rustix::fs::Dir::read_from(&dir)? {
        let e = e?;
        let name = OsStr::from_bytes(e.file_name().to_bytes()).to_os_string();
        if is_temp_name(&name) {
            names.push(name);
        }
    }
    let flags =
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK;
    let mut gone = 0;
    for name in names {
        // a link, or a file whose writer renamed or removed it since the list
        let Ok(fd) = openat(&dir, &name, flags, Mode::empty()) else {
            continue;
        };
        let file = FileType::from_raw_mode(rustix::fs::fstat(&fd)?.st_mode);
        if file != FileType::RegularFile
            || flock(&fd, FlockOperation::NonBlockingLockExclusive).is_err()
        {
            continue;
        }
        match unlinkat(&dir, &name, AtFlags::empty()) {
            Ok(()) => gone += 1,
            Err(Errno::NOENT) => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(gone)
}

/// Whether NAME has the form of [`temp_name`].
fn is_temp_name(name: &OsStr) -> bool {
    name.as_bytes()
        .strip_prefix(b".eitri-")
        .is_some_and(|hex| hex.len() == 16 && hex.iter().all(u8::is_ascii_hexdigit))
}

fn write_all(fd: &OwnedFd, mut bytes: &[u8]) -> Result<(), FsError> {
    while !bytes.is_empty() {
        match rustix::io::write(fd, bytes) {
            Ok(0) => return Err(FsError::Io(io::ErrorKind::WriteZero.into())),
            Ok(n) => bytes = &bytes[n..],
            Err(Errno::INTR) => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

/// What is at `name` now may be replaced: nothing, a link (replaced, not followed) or a regular file.
fn replaceable(parent: BorrowedFd<'_>, name: &OsStr) -> Result<(), FsError> {
    match statat(parent, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(st) => match FileType::from_raw_mode(st.st_mode) {
            FileType::RegularFile | FileType::Symlink => Ok(()),
            _ => Err(FsError::NotRegular),
        },
        Err(Errno::NOENT) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::fd::{AsFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{FileTypeExt, PermissionsExt, symlink};

    fn root() -> (tempfile::TempDir, OwnedFd) {
        let root = tempfile::tempdir().unwrap();
        let fd = fs::File::open(root.path()).unwrap().into();
        (root, fd)
    }

    /// A file system without a rename that replaces nothing: the way by a link takes only a free name too.
    #[test]
    fn a_rename_by_a_link_takes_only_a_free_name() {
        let (root, fd) = root();
        let [from, taken, free] = ["from", "taken", "free"].map(|n| root.path().join(n));
        fs::write(&from, "the hub's render").unwrap();
        fs::write(&taken, "the user's save").unwrap();
        let to =
            |name: &str| rename_by_link(fd.as_fd(), "from".as_ref(), fd.as_fd(), name.as_ref());
        assert!(!to("taken").unwrap());
        assert_eq!(fs::read_to_string(&taken).unwrap(), "the user's save");
        assert!(to("free").unwrap());
        assert_eq!(fs::read_to_string(&free).unwrap(), "the hub's render");
        assert!(!from.exists());
    }

    #[test]
    fn a_write_syncs_the_parent_directory() {
        let (root, fd) = root();
        fs::create_dir(root.path().join("d")).unwrap();
        let before = DIR_SYNCS.with(std::cell::Cell::get);
        write_regular(fd.as_fd(), Path::new("d/f"), b"one", 0o600).unwrap();
        assert_eq!(DIR_SYNCS.with(std::cell::Cell::get), before + 1);
        // a refused write syncs nothing
        let r = write_regular(fd.as_fd(), Path::new("d"), b"x", 0o600);
        assert!(matches!(r, Err(FsError::NotRegular)), "{r:?}");
        assert_eq!(DIR_SYNCS.with(std::cell::Cell::get), before + 1);
    }

    #[test]
    fn rename_dir_moves_a_directory_with_its_contents() {
        let root = tempfile::tempdir().unwrap();
        let (from, to) = (root.path().join("a"), root.path().join("b"));
        fs::create_dir_all(from.join("sub")).unwrap();
        fs::write(from.join("sub/x"), b"x").unwrap();
        rename_dir(&from, &to).unwrap();
        assert!(!from.exists());
        assert_eq!(fs::read(to.join("sub/x")).unwrap(), b"x");
        // into another folder
        fs::create_dir(root.path().join("other")).unwrap();
        rename_dir(&to, &root.path().join("other/c")).unwrap();
        assert!(root.path().join("other/c/sub/x").is_file());
    }

    #[test]
    fn rename_dir_refuses_what_is_not_a_plain_directory() {
        let root = tempfile::tempdir().unwrap();
        let real = root.path().join("real");
        fs::create_dir(&real).unwrap();
        symlink(&real, root.path().join("l")).unwrap();
        fs::write(root.path().join("file"), b"f").unwrap();
        let r = rename_dir(&root.path().join("l"), &root.path().join("m"));
        assert!(matches!(r, Err(FsError::Link { .. })), "{r:?}");
        assert!(
            fs::symlink_metadata(root.path().join("l"))
                .unwrap()
                .is_symlink()
        );
        assert!(!root.path().join("m").exists());
        let r = rename_dir(&root.path().join("file"), &root.path().join("m"));
        assert!(matches!(r, Err(FsError::NotDir)), "{r:?}");
        let r = rename_dir(&root.path().join("absent"), &root.path().join("m"));
        assert!(
            matches!(&r, Err(FsError::Io(e)) if e.kind() == io::ErrorKind::NotFound),
            "{r:?}"
        );
    }

    #[test]
    fn rename_dir_refuses_a_link_in_either_parent() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::create_dir(outside.path().join("a")).unwrap();
        symlink(outside.path(), root.path().join("ldir")).unwrap();
        let r = rename_dir(&root.path().join("ldir/a"), &root.path().join("b"));
        assert!(matches!(r, Err(FsError::Link { .. })), "{r:?}");
        fs::create_dir(root.path().join("a")).unwrap();
        let r = rename_dir(&root.path().join("a"), &root.path().join("ldir/b"));
        assert!(matches!(r, Err(FsError::Link { .. })), "{r:?}");
        assert!(root.path().join("a").is_dir() && !outside.path().join("b").exists());
    }

    #[test]
    fn rename_file_moves_a_regular_file_and_refuses_the_rest() {
        let root = tempfile::tempdir().unwrap();
        let p = root.path();
        fs::write(p.join("part"), b"bytes").unwrap();
        fs::write(p.join("old"), b"old").unwrap();
        rename_file(&p.join("part"), &p.join("old")).unwrap();
        assert!(!p.join("part").exists());
        assert_eq!(
            fs::read(p.join("old")).unwrap(),
            b"bytes",
            "replaces the target"
        );
        fs::create_dir(p.join("d")).unwrap();
        let r = rename_file(&p.join("d"), &p.join("e"));
        assert!(matches!(r, Err(FsError::NotRegular)), "{r:?}");
        symlink(p.join("old"), p.join("l")).unwrap();
        let r = rename_file(&p.join("l"), &p.join("m"));
        assert!(matches!(r, Err(FsError::Link { .. })), "{r:?}");
        assert!(p.join("old").is_file() && !p.join("m").exists());
        fs::create_dir(p.join("sub")).unwrap();
        let r = rename_file(&p.join("sub/absent"), &p.join("x"));
        assert!(
            matches!(&r, Err(FsError::Io(e)) if e.kind() == io::ErrorKind::NotFound),
            "{r:?}"
        );
    }

    // [D] tmpfs (the symlink merge, option 1): a link moves as a link with its text, never followed; a link whose text
    // changed after the caller's check, a target that is taken, and an entry that is no link are refused
    #[test]
    fn place_link_moves_a_link_as_a_link_and_refuses_the_rest() {
        let root = tempfile::tempdir().unwrap();
        let p = root.path();
        fs::create_dir(p.join("b")).unwrap();
        symlink("libfoo.so.1", p.join("l")).unwrap();
        place_link_unsynced(&p.join("l"), &p.join("b/l"), b"libfoo.so.1").unwrap();
        assert_eq!(
            fs::read_link(p.join("b/l")).unwrap(),
            Path::new("libfoo.so.1")
        );
        assert!(
            fs::symlink_metadata(p.join("l")).is_err(),
            "the old name is gone"
        );
        symlink("x", p.join("m")).unwrap();
        let r = place_link_unsynced(&p.join("m"), &p.join("n"), b"y");
        assert!(matches!(r, Err(FsError::Escapes)), "{r:?}");
        let r = place_link_unsynced(&p.join("m"), &p.join("b/l"), b"x");
        assert!(
            matches!(&r, Err(FsError::Io(e)) if e.kind() == io::ErrorKind::AlreadyExists),
            "{r:?}"
        );
        fs::write(p.join("f"), b"f").unwrap();
        let r = place_link_unsynced(&p.join("f"), &p.join("g"), b"f");
        assert!(matches!(r, Err(FsError::NotRegular)), "{r:?}");
    }

    #[test]
    fn rename_dir_syncs_both_parents() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("p/a")).unwrap();
        fs::create_dir(root.path().join("q")).unwrap();
        let before = DIR_SYNCS.with(std::cell::Cell::get);
        rename_dir(&root.path().join("p/a"), &root.path().join("q/a")).unwrap();
        assert_eq!(DIR_SYNCS.with(std::cell::Cell::get), before + 2);
    }

    /// The names in `dir` that look like eitri's temporary files.
    fn temps(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(".eitri-"))
            .collect()
    }

    // [D] a writer that a kill or a power loss ended leaves its temporary file; the sweep takes that one, and never the file
    // of a writer that lives, a name that is not ours, a link or a folder
    #[test]
    fn a_sweep_takes_only_the_temporary_files_of_dead_writers() {
        let (root, fd) = root();
        let (dead, file) = create_temp(fd.as_fd(), 0o600).unwrap();
        drop(file);
        let (live, _file) = create_temp(fd.as_fd(), 0o600).unwrap();
        fs::write(root.path().join(".eitri-notes"), b"n").unwrap();
        fs::create_dir(root.path().join(".eitri-00000000000000aa")).unwrap();
        symlink("x", root.path().join(".eitri-00000000000000bb")).unwrap();
        assert_eq!(sweep_temps(root.path()).unwrap(), 1);
        let left = temps(root.path());
        assert!(!left.contains(&dead) && left.contains(&live), "{left:?}");
        assert_eq!(left.len(), 4, "{left:?}");
    }

    // [D] a sweep that comes between the making of a temporary file and its lock takes the file: its writer sees that and
    // makes another, so no write is lost
    #[test]
    fn a_writer_sees_that_a_sweep_took_its_temporary_file() {
        let root = tempfile::tempdir().unwrap();
        let at = root.path().join("t");
        let file: OwnedFd = fs::File::create(&at).unwrap().into();
        assert!(own_temp(&file).unwrap());
        fs::remove_file(&at).unwrap();
        assert!(!own_temp(&file).unwrap());
    }

    #[test]
    fn writes_create_and_replace_a_regular_file() {
        let (root, fd) = root();
        fs::create_dir(root.path().join("d")).unwrap();
        write_regular(fd.as_fd(), Path::new("d/f"), b"one", 0o600).unwrap();
        assert_eq!(fs::read(root.path().join("d/f")).unwrap(), b"one");
        let mode = fs::metadata(root.path().join("d/f"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        write_regular(fd.as_fd(), Path::new("d/f"), b"two!", 0o600).unwrap();
        assert_eq!(fs::read(root.path().join("d/f")).unwrap(), b"two!");
        write_regular(fd.as_fd(), Path::new("top"), b"", 0o644).unwrap();
        assert_eq!(fs::read(root.path().join("top")).unwrap(), b"");
        assert!(temps(root.path()).is_empty() && temps(&root.path().join("d")).is_empty());
    }

    #[test]
    fn write_replaces_a_link_without_following_it() {
        let (root, fd) = root();
        let outside = tempfile::tempdir().unwrap();
        let canary = outside.path().join("canary");
        let text = format!("canary-{}", std::process::id());
        fs::write(&canary, &text).unwrap();
        symlink(&canary, root.path().join("rel")).unwrap();
        symlink(outside.path(), root.path().join("ldir")).unwrap();

        write_regular(fd.as_fd(), Path::new("rel"), b"bytes", 0o644).unwrap();
        let m = fs::symlink_metadata(root.path().join("rel")).unwrap();
        assert!(m.file_type().is_file(), "{m:?}");
        assert_eq!(fs::read(root.path().join("rel")).unwrap(), b"bytes");
        assert_eq!(fs::read_to_string(&canary).unwrap(), text);

        // A link in the parent is refused, and nothing is made behind it.
        let r = write_regular(fd.as_fd(), Path::new("ldir/new"), b"bytes", 0o644);
        assert!(matches!(r, Err(FsError::Link { .. })), "{r:?}");
        assert!(!outside.path().join("new").exists());
        assert!(temps(outside.path()).is_empty() && temps(root.path()).is_empty());
    }

    #[test]
    fn a_target_that_is_not_regular_is_refused() {
        let (root, fd) = root();
        fs::create_dir(root.path().join("d")).unwrap();
        let r = write_regular(fd.as_fd(), Path::new("d"), b"x", 0o644);
        assert!(matches!(r, Err(FsError::NotRegular)), "{r:?}");
        let c = std::ffi::CString::new(root.path().join("p").as_os_str().as_bytes()).unwrap();
        // SAFETY: a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let r = write_regular(fd.as_fd(), Path::new("p"), b"x", 0o644);
        assert!(matches!(r, Err(FsError::NotRegular)), "{r:?}");
        assert!(
            fs::symlink_metadata(root.path().join("p"))
                .unwrap()
                .file_type()
                .is_fifo()
        );
        assert!(
            fs::symlink_metadata(root.path().join("d"))
                .unwrap()
                .is_dir()
        );
    }

    #[test]
    fn write_leaves_no_temp_on_error() {
        let (root, fd) = root();
        // A target that is a directory: the write fails after the temporary file exists.
        fs::create_dir(root.path().join("d")).unwrap();
        fs::write(root.path().join("d/keep"), b"k").unwrap();
        assert!(write_regular(fd.as_fd(), Path::new("d"), b"x", 0o644).is_err());
        assert!(temps(root.path()).is_empty(), "{:?}", temps(root.path()));

        // A read-only parent: uid 0 writes through it (CAP_DAC_OVERRIDE), so only as another user.
        if rustix::process::geteuid().is_root() {
            tracing::warn!(
                "write_leaves_no_temp_on_error: the read-only parent needs a uid other than 0; skipped"
            );
        } else {
            let ro = root.path().join("ro");
            fs::create_dir(&ro).unwrap();
            fs::set_permissions(&ro, fs::Permissions::from_mode(0o555)).unwrap();
            let r = write_regular(fd.as_fd(), Path::new("ro/f"), b"x", 0o644);
            fs::set_permissions(&ro, fs::Permissions::from_mode(0o755)).unwrap();
            assert!(matches!(r, Err(FsError::Io(_))), "{r:?}");
            assert!(fs::read_dir(&ro).unwrap().next().is_none());
        }
    }

    /// Pattern D. A link planted as the leaf is removed as a link (what it names is left); one planted as a middle
    /// component is refused, and nothing behind it is touched.
    #[test]
    fn remove_beneath_refuses_a_planted_link() {
        let (root, fd) = root();
        let outside = tempfile::tempdir().unwrap();
        let canary = outside.path().join("canary");
        fs::write(&canary, b"keep").unwrap();
        fs::write(outside.path().join("f"), b"keep too").unwrap();
        fs::create_dir(root.path().join("d")).unwrap();
        fs::write(root.path().join("d/plain"), b"x").unwrap();
        symlink(&canary, root.path().join("d/leaf")).unwrap();
        symlink(outside.path(), root.path().join("mid")).unwrap();

        remove_beneath(fd.as_fd(), Path::new("d/plain")).unwrap();
        assert!(fs::symlink_metadata(root.path().join("d/plain")).is_err());
        remove_beneath(fd.as_fd(), Path::new("d/leaf")).unwrap();
        assert!(fs::symlink_metadata(root.path().join("d/leaf")).is_err());
        assert_eq!(fs::read(&canary).unwrap(), b"keep");

        let r = remove_beneath(fd.as_fd(), Path::new("mid/f"));
        assert!(matches!(r, Err(FsError::Link { .. })), "{r:?}");
        assert_eq!(fs::read(outside.path().join("f")).unwrap(), b"keep too");
        // gone already: done
        remove_beneath(fd.as_fd(), Path::new("d/plain")).unwrap();
        let r = remove_beneath(fd.as_fd(), Path::new("../x"));
        assert!(matches!(r, Err(FsError::Escapes)), "{r:?}");
    }

    /// Pattern D. A link made over an old leaf that is itself a link replaces it: the old target is never written,
    /// and the new link holds the bytes given, unresolved.
    #[test]
    fn symlink_beneath_never_follows_the_old_leaf() {
        let (root, fd) = root();
        let outside = tempfile::tempdir().unwrap();
        let canary = outside.path().join("canary");
        fs::write(&canary, b"keep").unwrap();
        symlink(&canary, root.path().join("l")).unwrap();
        fs::write(root.path().join("r"), b"regular").unwrap();

        symlink_beneath(fd.as_fd(), Path::new("l"), b"../nowhere/\xffx").unwrap();
        assert_eq!(
            fs::read_link(root.path().join("l"))
                .unwrap()
                .as_os_str()
                .as_bytes(),
            b"../nowhere/\xffx"
        );
        assert_eq!(fs::read(&canary).unwrap(), b"keep");
        symlink_beneath(fd.as_fd(), Path::new("r"), b"l").unwrap();
        assert!(
            fs::symlink_metadata(root.path().join("r"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        symlink_beneath(fd.as_fd(), Path::new("new"), b"r").unwrap();
        assert_eq!(
            fs::read_link(root.path().join("new")).unwrap(),
            Path::new("r")
        );
        // a link in the parent is refused, and nothing is made behind it
        symlink(outside.path(), root.path().join("ldir")).unwrap();
        let r = symlink_beneath(fd.as_fd(), Path::new("ldir/x"), b"y");
        assert!(matches!(r, Err(FsError::Link { .. })), "{r:?}");
        assert!(fs::symlink_metadata(outside.path().join("x")).is_err());
        assert!(temps(root.path()).is_empty() && temps(outside.path()).is_empty());
    }

    #[test]
    fn a_mode_beyond_0o777_or_a_name_that_is_no_file_is_refused() {
        let (root, fd) = root();
        for mode in [0o4755, 0o2755, 0o1777] {
            let r = write_regular(fd.as_fd(), Path::new("f"), b"x", mode);
            assert!(matches!(r, Err(FsError::Io(_))), "{mode:o}: {r:?}");
        }
        for rel in ["", "."] {
            let r = write_regular(fd.as_fd(), Path::new(rel), b"x", 0o644);
            assert!(matches!(r, Err(FsError::Io(_))), "{rel:?}: {r:?}");
        }
        assert!(fs::read_dir(root.path()).unwrap().next().is_none());
    }
}
