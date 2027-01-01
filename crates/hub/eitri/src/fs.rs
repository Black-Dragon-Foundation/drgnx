//! The `io::Result` form of eitri's calls: `std::fs`-shaped functions (a path of any kind, an `io::Error`) over the ones
//! in this crate, so a caller that speaks `io::Result` never follows a link in a path and never sees a write half done
//! (docs/develop/standards/files.md). The one place this shape is written; the hub's crates call it as `eitri::io::…`.
//!
//! A path may be relative: it is made absolute against the working directory first. A read is capped at [`MAX_TEXT`].
//!
//! Each call blocks its thread, so it takes saman's [`Blocking`] token (docs/develop/standards/concurrency.md, "The
//! `&Blocking` token"). An async caller awaits the call's async form (`<name>_async`), which copies the arguments and
//! runs the call on saman's `FS` blocking class.

use std::io;
use std::path::{Path, PathBuf};

use saman::Blocking;

use crate::token::on_fs;

/// The most a text file read here may hold: a hub file this large is a mistake, never a document.
pub const MAX_TEXT: u64 = 256 << 20;

/// P made absolute, with `/proc/self` and `/proc/net` as the process's own pid names them: eitri follows no link, and
/// both are links.
fn absolute(p: &Path) -> io::Result<PathBuf> {
    let abs = std::path::absolute(p)?;
    if let Ok(rest) = abs.strip_prefix(crate::platform::PROC) {
        let mut parts = rest.components();
        if let Some(first) = parts.next()
            && (first.as_os_str() == "self" || first.as_os_str() == "net")
        {
            let pid = std::process::id().to_string();
            let mut out = PathBuf::from(crate::platform::PROC).join(&pid);
            if first.as_os_str() == "net" {
                out.push("net");
            }
            out.extend(parts);
            return Ok(out);
        }
    }
    Ok(abs)
}

fn io_of(e: crate::FsError) -> io::Error {
    match e {
        crate::FsError::Io(e) => e,
        other => io::Error::other(other),
    }
}

/// BYTES as the whole content of the file at PATH (a link there is replaced, never followed; a reader sees the old bytes
/// or the new ones).
pub fn write(_b: &Blocking, path: impl AsRef<Path>, bytes: impl AsRef<[u8]>) -> io::Result<()> {
    #[cfg(any(test, feature = "test-support"))]
    disk::gate(path.as_ref());
    crate::write::replace_file(&absolute(path.as_ref())?, bytes.as_ref()).map_err(io_of)
}

/// [`write`] for an async caller.
pub async fn write_async(path: impl AsRef<Path>, bytes: impl AsRef<[u8]>) -> io::Result<()> {
    let (path, bytes) = (path.as_ref().to_path_buf(), bytes.as_ref().to_vec());
    on_fs("eitri-write", move |b| write(b, path, bytes)).await
}

/// A folder made whole beside its place: its files are written with no sync, one sync of the file system puts all of
/// them on disk, and the folder takes its place in one rename. So a folder that a crash cut short is never at its place.
/// It writes into its own new folder only, never over a file of a project.
pub struct Staged {
    tmp: std::path::PathBuf,
    dir: std::path::PathBuf,
    /// What `publish` moved aside from `dir`.
    old: Option<std::path::PathBuf>,
}

impl Staged {
    /// A new, empty folder that is to become DIR; what an earlier process left of one for DIR goes.
    pub fn start(b: &Blocking, dir: &Path) -> io::Result<Staged> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = absolute(dir)?;
        let (Some(parent), Some(name)) = (dir.parent(), dir.file_name().and_then(|n| n.to_str()))
        else {
            return Err(io::Error::other("the folder has no name"));
        };
        std::fs::create_dir_all(parent)?;
        let prefix = format!("{name}.drgnx-new-");
        let ours = format!("{prefix}{}-", std::process::id());
        for entry in std::fs::read_dir(parent)? {
            let left = entry?.file_name();
            let Some(left) = left.to_str() else { continue };
            if left.starts_with(&prefix) && !left.starts_with(&ours) {
                crate::remove_tree(b, parent, Path::new(left))?;
            }
        }
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = parent.join(format!("{ours}{n}"));
        std::fs::create_dir(&tmp)?;
        Ok(Staged {
            tmp,
            dir,
            old: None,
        })
    }

    /// The file at REL holds BYTES; none: there is no file at REL.
    pub fn put(&self, _b: &Blocking, rel: &Path, bytes: Option<&[u8]>) -> io::Result<()> {
        use std::path::Component;
        if !rel.components().all(|c| matches!(c, Component::Normal(_))) {
            return Err(io::Error::other("a path that leaves the folder"));
        }
        let at = self.tmp.join(rel);
        let Some(bytes) = bytes else {
            return match std::fs::remove_file(&at) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            };
        };
        if let Some(parent) = at.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&at, bytes)
    }

    /// Every file that was put is on disk.
    pub fn sync(&self, _b: &Blocking) -> io::Result<()> {
        #[cfg(any(test, feature = "test-support"))]
        disk::gate(&self.dir);
        crate::write::sync_fs(&self.tmp).map_err(io_of)
    }

    /// The folder at its place. What was there is moved aside, and goes when this value is dropped, so that the call is
    /// two renames; drop it where a thread may wait for the disk. It syncs nothing: after a crash the folder is whole or
    /// not there.
    pub fn publish(&mut self, _b: &Blocking) -> io::Result<()> {
        let mut aside = self.tmp.clone().into_os_string();
        aside.push(".old");
        match std::fs::rename(&self.dir, &aside) {
            Ok(()) => self.old = Some(aside.into()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        std::fs::rename(&self.tmp, &self.dir)
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        // after `publish` nothing is at `tmp`
        for gone in [Some(&self.tmp), self.old.as_ref()].into_iter().flatten() {
            if let (Some(parent), Some(name)) = (gone.parent(), gone.file_name())
                && let Err(e) = crate::tree::remove_tree(parent, Path::new(name))
                && e.kind() != io::ErrorKind::NotFound
            {
                tracing::warn!("a folder that is not used stays: {e}");
            }
        }
    }
}

/// [`write`] for a file others must not read: the new file has exactly MODE (less the umask).
pub fn write_mode(
    _b: &Blocking,
    path: impl AsRef<Path>,
    bytes: impl AsRef<[u8]>,
    mode: u32,
) -> io::Result<()> {
    #[cfg(any(test, feature = "test-support"))]
    disk::gate(path.as_ref());
    crate::write::replace_file_mode(&absolute(path.as_ref())?, bytes.as_ref(), mode).map_err(io_of)
}

/// [`write_mode`] for an async caller.
pub async fn write_mode_async(
    path: impl AsRef<Path>,
    bytes: impl AsRef<[u8]>,
    mode: u32,
) -> io::Result<()> {
    let (path, bytes) = (path.as_ref().to_path_buf(), bytes.as_ref().to_vec());
    on_fs("eitri-write-mode", move |b| {
        write_mode(b, path, bytes, mode)
    })
    .await
}

/// The file at PATH as text (at most [`MAX_TEXT`]; not UTF-8 is `InvalidData`).
pub fn read_to_string(_b: &Blocking, path: impl AsRef<Path>) -> io::Result<String> {
    #[cfg(any(test, feature = "test-support"))]
    disk::gate(path.as_ref());
    crate::read::read_string(&absolute(path.as_ref())?, MAX_TEXT).map_err(io_of)
}

/// [`read_to_string`] for an async caller.
pub async fn read_to_string_async(path: impl AsRef<Path>) -> io::Result<String> {
    let path = path.as_ref().to_path_buf();
    on_fs("eitri-read-to-string", move |b| read_to_string(b, path)).await
}

/// The file at PATH inside the kernel pseudo-filesystem ROOT (`/sys`, `/proc`, or a test's stand-in tree) as text: the
/// kernel's own links are followed (`/sys/class/drm/card0` is a link), and a path that resolves outside ROOT is refused.
/// Never for a hub file ([`read_to_string`] follows no link).
pub fn read_sys_to_string(
    _b: &Blocking,
    root: impl AsRef<Path>,
    path: impl AsRef<Path>,
) -> io::Result<String> {
    #[cfg(any(test, feature = "test-support"))]
    disk::gate(path.as_ref());
    crate::read::read_under_string(root.as_ref(), path.as_ref(), MAX_TEXT).map_err(io_of)
}

/// [`read_sys_to_string`] for an async caller.
pub async fn read_sys_to_string_async(
    root: impl AsRef<Path>,
    path: impl AsRef<Path>,
) -> io::Result<String> {
    let (root, path) = (root.as_ref().to_path_buf(), path.as_ref().to_path_buf());
    on_fs("eitri-read-sys", move |b| read_sys_to_string(b, root, path)).await
}

/// The file at PATH as bytes (at most [`MAX_TEXT`]).
pub fn read(_b: &Blocking, path: impl AsRef<Path>) -> io::Result<Vec<u8>> {
    #[cfg(any(test, feature = "test-support"))]
    disk::gate(path.as_ref());
    crate::read::read_file(&absolute(path.as_ref())?, MAX_TEXT).map_err(io_of)
}

/// The file at PATH as bytes, at most CAP (more is an error).
pub fn read_capped(_b: &Blocking, path: impl AsRef<Path>, cap: u64) -> io::Result<Vec<u8>> {
    #[cfg(any(test, feature = "test-support"))]
    disk::gate(path.as_ref());
    crate::read::read_file(&absolute(path.as_ref())?, cap).map_err(io_of)
}

/// [`read`] for an async caller.
pub async fn read_async(path: impl AsRef<Path>) -> io::Result<Vec<u8>> {
    let path = path.as_ref().to_path_buf();
    on_fs("eitri-read", move |b| read(b, path)).await
}

/// [`rename`] for an async caller.
pub async fn rename_async(from: impl AsRef<Path>, to: impl AsRef<Path>) -> io::Result<()> {
    let (from, to) = (from.as_ref().to_path_buf(), to.as_ref().to_path_buf());
    on_fs("eitri-rename", move |b| rename(b, from, to)).await
}

/// FROM renamed to TO: a folder, a socket or a regular file; a link is refused (eitri follows none).
pub fn rename(_b: &Blocking, from: impl AsRef<Path>, to: impl AsRef<Path>) -> io::Result<()> {
    #[cfg(any(test, feature = "test-support"))]
    disk::gate(to.as_ref());
    use std::os::unix::fs::FileTypeExt;
    let (from, to) = (absolute(from.as_ref())?, absolute(to.as_ref())?);
    let kind = std::fs::symlink_metadata(&from)?.file_type();
    let done = if kind.is_dir() {
        crate::write::rename_dir(&from, &to)
    } else if kind.is_socket() {
        crate::write::rename_socket(&from, &to)
    } else {
        crate::write::rename_file(&from, &to)
    };
    done.map_err(io_of)
}

/// [`rename`] with no directory sync (a socket is synced still): for a caller that makes its many renames durable with
/// one [`crate::sync_fs`] after them.
pub fn rename_unsynced(
    _b: &Blocking,
    from: impl AsRef<Path>,
    to: impl AsRef<Path>,
) -> io::Result<()> {
    #[cfg(any(test, feature = "test-support"))]
    disk::gate(to.as_ref());
    use std::os::unix::fs::FileTypeExt;
    let (from, to) = (absolute(from.as_ref())?, absolute(to.as_ref())?);
    let kind = std::fs::symlink_metadata(&from)?.file_type();
    let done = if kind.is_dir() {
        crate::write::rename_dir_unsynced(&from, &to)
    } else if kind.is_socket() {
        crate::write::rename_socket(&from, &to)
    } else {
        crate::write::rename_file_unsynced(&from, &to)
    };
    done.map_err(io_of)
}

/// BYTES as the whole content of the existing file at PATH, written where it stands (its inode, and a lock held on it,
/// stay).
pub fn write_in_place(
    _b: &Blocking,
    path: impl AsRef<Path>,
    bytes: impl AsRef<[u8]>,
) -> io::Result<()> {
    #[cfg(any(test, feature = "test-support"))]
    disk::gate(path.as_ref());
    crate::write::write_in_place(&absolute(path.as_ref())?, bytes.as_ref()).map_err(io_of)
}

/// [`write_in_place`] for an async caller.
pub async fn write_in_place_async(
    path: impl AsRef<Path>,
    bytes: impl AsRef<[u8]>,
) -> io::Result<()> {
    let (path, bytes) = (path.as_ref().to_path_buf(), bytes.as_ref().to_vec());
    on_fs("eitri-write-in-place", move |b| {
        write_in_place(b, path, bytes)
    })
    .await
}

/// [`write_pipe`] for an async caller: a thread of the `FS` class waits for the reader.
pub async fn write_pipe_async(path: impl AsRef<Path>, bytes: impl AsRef<[u8]>) -> io::Result<()> {
    let (path, bytes) = (path.as_ref().to_path_buf(), bytes.as_ref().to_vec());
    on_fs("eitri-write-pipe", move |b| write_pipe(b, path, bytes)).await
}

/// BYTES into the named pipe (FIFO) at PATH: the open waits for a reader. eitri writes regular files only, and a pipe
/// is the one thing a test of a job that waits for a line needs to write to.
pub fn write_pipe(
    _b: &Blocking,
    path: impl AsRef<Path>,
    bytes: impl AsRef<[u8]>,
) -> io::Result<()> {
    let fd = rustix::fs::open(
        absolute(path.as_ref())?.as_path(),
        rustix::fs::OFlags::WRONLY | rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )?;
    let mut rest = bytes.as_ref();
    while !rest.is_empty() {
        match rustix::io::write(&fd, rest) {
            Ok(n) => rest = &rest[n..],
            Err(rustix::io::Errno::INTR) => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

/// BYTES to DEST through the temporary TMP the caller names (see [`crate::replace_via`]).
pub fn write_via(
    _b: &Blocking,
    tmp: impl AsRef<Path>,
    dest: impl AsRef<Path>,
    bytes: impl AsRef<[u8]>,
) -> io::Result<()> {
    #[cfg(any(test, feature = "test-support"))]
    disk::gate(dest.as_ref());
    crate::write::replace_via(
        &std::path::absolute(tmp.as_ref())?,
        &std::path::absolute(dest.as_ref())?,
        bytes.as_ref(),
    )
    .map_err(io_of)
}

/// [`write_via`] for an async caller.
pub async fn write_via_async(
    tmp: impl AsRef<Path>,
    dest: impl AsRef<Path>,
    bytes: impl AsRef<[u8]>,
) -> io::Result<()> {
    let (tmp, dest) = (tmp.as_ref().to_path_buf(), dest.as_ref().to_path_buf());
    let bytes = bytes.as_ref().to_vec();
    on_fs("eitri-write-via", move |b| write_via(b, tmp, dest, bytes)).await
}

/// TEXT to PATH: a temporary file beside it, synced, then a rename (the old file is never truncated, so an editor's
/// own atomic save cannot interleave with half of ours).
pub fn write_atomic(b: &Blocking, path: &Path, text: &str) -> io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".drgnx-tmp");
    write_via(b, PathBuf::from(tmp), path, text)
}

/// [`write_atomic`] for an async caller.
pub async fn write_atomic_async(path: &Path, text: &str) -> io::Result<()> {
    let (path, text) = (path.to_path_buf(), text.to_string());
    on_fs("eitri-write-atomic", move |b| write_atomic(b, &path, &text)).await
}

/// [`append`] for an async caller, with its writes: BYTES appended to the log at PATH (made first when CREATE and
/// absent; a link is refused), then synced. The open, the writes and the sync all run on the `FS` class, so no worker
/// waits on the disk; a caller that writes often keeps its lines and appends them in one call.
pub async fn append_async(
    path: impl AsRef<Path>,
    create: bool,
    bytes: impl AsRef<[u8]>,
) -> io::Result<()> {
    use std::io::Write;
    let (path, bytes) = (path.as_ref().to_path_buf(), bytes.as_ref().to_vec());
    on_fs("eitri-append", move |_b| {
        let abs = std::path::absolute(&path)?;
        let mut file =
            crate::write::open_append(&abs, create.then_some(0o644)).map_err(io::Error::from)?;
        // a test's slow disk holds the writes here: they wait on this class's thread, never on the caller's
        #[cfg(any(test, feature = "test-support"))]
        disk::gate(&path);
        file.write_all(&bytes)?;
        file.sync_data()
    })
    .await
}

/// The log at PATH opened for appending, made first (mode 0o644, less the umask) when CREATE and absent; a link at
/// PATH is refused.
pub fn append(_b: &Blocking, path: impl AsRef<Path>, create: bool) -> io::Result<std::fs::File> {
    #[cfg(any(test, feature = "test-support"))]
    disk::gate(path.as_ref());
    let abs = std::path::absolute(path.as_ref())?;
    crate::write::open_append(&abs, create.then_some(0o644)).map_err(io::Error::from)
}

/// A folder's entries, read whole under the token: going through them costs no further disk step. An entry that could
/// not be read is an `Err` item, as with `std::fs::read_dir`.
pub type Entries = std::vec::IntoIter<io::Result<std::fs::DirEntry>>;

// The calls below are `std::fs`'s own, one for one, each with the token: the standard bans the `std::fs` function (a
// clippy `disallowed-methods` path in every crate but this one), so a call that waits on the disk names the thread that
// may wait. They keep `std`'s meaning (a stat and a canonicalize follow a link, a remove never does); the calls above
// are the ones that follow no link.

/// A folder made at PATH (its parent must exist).
pub fn create_dir(_b: &Blocking, path: impl AsRef<Path>) -> io::Result<()> {
    #[cfg(any(test, feature = "test-support"))]
    disk::gate(path.as_ref());
    std::fs::create_dir(path)
}

/// [`create_dir`] for an async caller.
pub async fn create_dir_async(path: impl AsRef<Path>) -> io::Result<()> {
    let path = path.as_ref().to_path_buf();
    on_fs("eitri-create-dir", move |b| create_dir(b, path)).await
}

/// A folder made at PATH, and its missing parents; one that exists is no error.
pub fn create_dir_all(_b: &Blocking, path: impl AsRef<Path>) -> io::Result<()> {
    #[cfg(any(test, feature = "test-support"))]
    disk::gate(path.as_ref());
    std::fs::create_dir_all(path)
}

/// [`create_dir_all`] for an async caller.
pub async fn create_dir_all_async(path: impl AsRef<Path>) -> io::Result<()> {
    let path = path.as_ref().to_path_buf();
    on_fs("eitri-create-dir-all", move |b| create_dir_all(b, path)).await
}

/// The file or link at PATH removed (a link itself, never what it names).
pub fn remove_file(_b: &Blocking, path: impl AsRef<Path>) -> io::Result<()> {
    #[cfg(any(test, feature = "test-support"))]
    disk::gate(path.as_ref());
    std::fs::remove_file(path)
}

/// [`remove_file`] for an async caller.
pub async fn remove_file_async(path: impl AsRef<Path>) -> io::Result<()> {
    let path = path.as_ref().to_path_buf();
    on_fs("eitri-remove-file", move |b| remove_file(b, path)).await
}

/// The empty folder at PATH removed.
pub fn remove_dir(_b: &Blocking, path: impl AsRef<Path>) -> io::Result<()> {
    #[cfg(any(test, feature = "test-support"))]
    disk::gate(path.as_ref());
    std::fs::remove_dir(path)
}

/// [`remove_dir`] for an async caller.
pub async fn remove_dir_async(path: impl AsRef<Path>) -> io::Result<()> {
    let path = path.as_ref().to_path_buf();
    on_fs("eitri-remove-dir", move |b| remove_dir(b, path)).await
}

/// The folder at PATH and all it holds removed (`std`'s own walk; [`crate::remove_tree`] is the one that follows no link
/// on the way down).
pub fn remove_dir_all(_b: &Blocking, path: impl AsRef<Path>) -> io::Result<()> {
    saman::plane::check("eitri::fs::remove_dir_all");
    #[cfg(any(test, feature = "test-support"))]
    disk::gate(path.as_ref());
    std::fs::remove_dir_all(path)
}

/// [`remove_dir_all`] for an async caller.
pub async fn remove_dir_all_async(path: impl AsRef<Path>) -> io::Result<()> {
    let path = path.as_ref().to_path_buf();
    on_fs("eitri-remove-dir-all", move |b| remove_dir_all(b, path)).await
}

/// The status of PATH, a link followed.
pub fn metadata(_b: &Blocking, path: impl AsRef<Path>) -> io::Result<std::fs::Metadata> {
    #[cfg(any(test, feature = "test-support"))]
    disk::gate(path.as_ref());
    std::fs::metadata(path)
}

/// [`metadata`] for an async caller.
pub async fn metadata_async(path: impl AsRef<Path>) -> io::Result<std::fs::Metadata> {
    let path = path.as_ref().to_path_buf();
    on_fs("eitri-metadata", move |b| metadata(b, path)).await
}

/// The status of PATH itself: a link is not followed.
pub fn symlink_metadata(_b: &Blocking, path: impl AsRef<Path>) -> io::Result<std::fs::Metadata> {
    #[cfg(any(test, feature = "test-support"))]
    disk::gate(path.as_ref());
    std::fs::symlink_metadata(path)
}

/// [`symlink_metadata`] for an async caller.
pub async fn symlink_metadata_async(path: impl AsRef<Path>) -> io::Result<std::fs::Metadata> {
    let path = path.as_ref().to_path_buf();
    on_fs("eitri-symlink-metadata", move |b| symlink_metadata(b, path)).await
}

/// Whether PATH exists, a link followed (`Err` when that cannot be told, as with a folder that may not be searched).
pub fn exists(_b: &Blocking, path: impl AsRef<Path>) -> io::Result<bool> {
    #[cfg(any(test, feature = "test-support"))]
    disk::gate(path.as_ref());
    std::fs::exists(path)
}

/// [`exists`] for an async caller.
pub async fn exists_async(path: impl AsRef<Path>) -> io::Result<bool> {
    let path = path.as_ref().to_path_buf();
    on_fs("eitri-exists", move |b| exists(b, path)).await
}

/// Whether PATH exists, a link followed; a path that cannot be told is no (`Path::exists`'s answer; [`exists`] tells why).
pub fn present(b: &Blocking, path: impl AsRef<Path>) -> bool {
    exists(b, path).unwrap_or(false)
}

/// [`present`] for an async caller.
pub async fn present_async(path: impl AsRef<Path>) -> bool {
    exists_async(path).await.unwrap_or(false)
}

/// Whether this process may write the file at PATH, a link followed: the system's word, which knows the owner, the groups
/// and a disk that is mounted read only.
pub fn may_write(_b: &Blocking, path: impl AsRef<Path>) -> bool {
    #[cfg(any(test, feature = "test-support"))]
    disk::gate(path.as_ref());
    rustix::fs::access(path.as_ref(), rustix::fs::Access::WRITE_OK).is_ok()
}

/// Whether PATH is a folder, a link followed (`Path::is_dir`'s answer).
pub fn is_dir(b: &Blocking, path: impl AsRef<Path>) -> bool {
    metadata(b, path).is_ok_and(|m| m.is_dir())
}

/// [`is_dir`] for an async caller.
pub async fn is_dir_async(path: impl AsRef<Path>) -> bool {
    metadata_async(path).await.is_ok_and(|m| m.is_dir())
}

/// Whether PATH is a regular file, a link followed (`Path::is_file`'s answer).
pub fn is_file(b: &Blocking, path: impl AsRef<Path>) -> bool {
    metadata(b, path).is_ok_and(|m| m.is_file())
}

/// [`is_file`] for an async caller.
pub async fn is_file_async(path: impl AsRef<Path>) -> bool {
    metadata_async(path).await.is_ok_and(|m| m.is_file())
}

/// Whether PATH is itself a link (`Path::is_symlink`'s answer).
pub fn is_symlink(b: &Blocking, path: impl AsRef<Path>) -> bool {
    symlink_metadata(b, path).is_ok_and(|m| m.is_symlink())
}

/// [`is_symlink`] for an async caller.
pub async fn is_symlink_async(path: impl AsRef<Path>) -> bool {
    symlink_metadata_async(path)
        .await
        .is_ok_and(|m| m.is_symlink())
}

/// The entries of the folder at PATH, all read now ([`Entries`]).
pub fn read_dir(_b: &Blocking, path: impl AsRef<Path>) -> io::Result<Entries> {
    #[cfg(any(test, feature = "test-support"))]
    disk::gate(path.as_ref());
    let all = std::fs::read_dir(path)?.collect::<Vec<_>>();
    // one unit of the control plane's work meter per entry (prevention D, the scale check)
    saman::plane::spend(all.len() as u64);
    Ok(all.into_iter())
}

/// [`read_dir`] for an async caller.
pub async fn read_dir_async(path: impl AsRef<Path>) -> io::Result<Entries> {
    let path = path.as_ref().to_path_buf();
    on_fs("eitri-read-dir", move |b| read_dir(b, path)).await
}

/// The link FROM moved to TO as a link, with no directory sync (the caller commits both parents): its text must still
/// be TARGET (else `Escapes`), and TO must be free (never replaced). The one rename of a link; every other rename refuses
/// one ([`crate::write::place_link_unsynced`]).
pub fn place_link_unsynced(
    _b: &Blocking,
    from: impl AsRef<Path>,
    to: impl AsRef<Path>,
    target: impl AsRef<Path>,
) -> io::Result<()> {
    #[cfg(any(test, feature = "test-support"))]
    disk::gate(to.as_ref());
    use std::os::unix::ffi::OsStrExt;
    let (from, to) = (absolute(from.as_ref())?, absolute(to.as_ref())?);
    crate::write::place_link_unsynced(&from, &to, target.as_ref().as_os_str().as_bytes())
        .map_err(io_of)
}

/// Where the link at PATH points.
pub fn read_link(_b: &Blocking, path: impl AsRef<Path>) -> io::Result<PathBuf> {
    #[cfg(any(test, feature = "test-support"))]
    disk::gate(path.as_ref());
    std::fs::read_link(path)
}

/// [`read_link`] for an async caller.
pub async fn read_link_async(path: impl AsRef<Path>) -> io::Result<PathBuf> {
    let path = path.as_ref().to_path_buf();
    on_fs("eitri-read-link", move |b| read_link(b, path)).await
}

/// PATH made absolute with every link in it resolved.
pub fn canonicalize(_b: &Blocking, path: impl AsRef<Path>) -> io::Result<PathBuf> {
    #[cfg(any(test, feature = "test-support"))]
    disk::gate(path.as_ref());
    std::fs::canonicalize(path)
}

/// [`canonicalize`] for an async caller.
pub async fn canonicalize_async(path: impl AsRef<Path>) -> io::Result<PathBuf> {
    let path = path.as_ref().to_path_buf();
    on_fs("eitri-canonicalize", move |b| canonicalize(b, path)).await
}

/// The mode and owner bits of PATH set to PERMISSIONS, a link followed.
pub fn set_permissions(
    _b: &Blocking,
    path: impl AsRef<Path>,
    permissions: std::fs::Permissions,
) -> io::Result<()> {
    #[cfg(any(test, feature = "test-support"))]
    disk::gate(path.as_ref());
    std::fs::set_permissions(path, permissions)
}

/// [`set_permissions`] for an async caller.
pub async fn set_permissions_async(
    path: impl AsRef<Path>,
    permissions: std::fs::Permissions,
) -> io::Result<()> {
    let path = path.as_ref().to_path_buf();
    on_fs("eitri-set-permissions", move |b| {
        set_permissions(b, path, permissions)
    })
    .await
}

/// The bytes of FROM copied over TO (made when absent), with the mode; how many bytes. Not atomic: a reader of TO may see
/// half. For a file a reader must never see half, [`write`] it.
pub fn copy(_b: &Blocking, from: impl AsRef<Path>, to: impl AsRef<Path>) -> io::Result<u64> {
    #[cfg(any(test, feature = "test-support"))]
    disk::gate(to.as_ref());
    std::fs::copy(from, to)
}

/// [`copy`] for an async caller.
pub async fn copy_async(from: impl AsRef<Path>, to: impl AsRef<Path>) -> io::Result<u64> {
    let (from, to) = (from.as_ref().to_path_buf(), to.as_ref().to_path_buf());
    on_fs("eitri-copy", move |b| copy(b, from, to)).await
}

/// LINK made a second name of the file ORIGINAL.
pub fn hard_link(
    _b: &Blocking,
    original: impl AsRef<Path>,
    link: impl AsRef<Path>,
) -> io::Result<()> {
    #[cfg(any(test, feature = "test-support"))]
    disk::gate(link.as_ref());
    std::fs::hard_link(original, link)
}

/// [`hard_link`] for an async caller.
pub async fn hard_link_async(original: impl AsRef<Path>, link: impl AsRef<Path>) -> io::Result<()> {
    let (original, link) = (original.as_ref().to_path_buf(), link.as_ref().to_path_buf());
    on_fs("eitri-hard-link", move |b| hard_link(b, original, link)).await
}

/// LINK made a symbolic link that holds the bytes ORIGINAL (never resolved).
pub fn symlink(
    _b: &Blocking,
    original: impl AsRef<Path>,
    link: impl AsRef<Path>,
) -> io::Result<()> {
    #[cfg(any(test, feature = "test-support"))]
    disk::gate(link.as_ref());
    std::os::unix::fs::symlink(original, link)
}

/// [`symlink`] for an async caller.
pub async fn symlink_async(original: impl AsRef<Path>, link: impl AsRef<Path>) -> io::Result<()> {
    let (original, link) = (original.as_ref().to_path_buf(), link.as_ref().to_path_buf());
    on_fs("eitri-symlink", move |b| symlink(b, original, link)).await
}

/// The file at PATH opened for reading, a link followed. Its reads are the caller's: a long read goes on a thread that
/// may wait.
pub fn open(_b: &Blocking, path: impl AsRef<Path>) -> io::Result<std::fs::File> {
    #[cfg(any(test, feature = "test-support"))]
    disk::gate(path.as_ref());
    std::fs::File::open(path)
}

/// [`open`] for an async caller.
pub async fn open_async(path: impl AsRef<Path>) -> io::Result<std::fs::File> {
    let path = path.as_ref().to_path_buf();
    on_fs("eitri-open", move |b| open(b, path)).await
}

/// A slow disk for a test: while a [`disk::slow`] gate holds a path, every call of this module on it waits, so a test can
/// prove that nothing the hub needs runs on the thread that waits (no FIFO standing in for the disk: the files stay plain).
#[cfg(any(test, feature = "test-support"))]
///
/// One path is held at a time per process (the hub's tests run one test per process); the gate is three atomics, so it
/// keeps no lock or cell of its own.
pub mod disk {
    use std::hash::{Hash, Hasher};
    use std::path::Path;
    use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};

    /// The held path's hash (never 0), or 0 when none is held.
    static HELD: AtomicU64 = AtomicU64::new(0);
    /// How many more calls on the held path go on before one is held ([`slow_after`]).
    static PASS: AtomicU32 = AtomicU32::new(0);
    /// 0: held, nobody waiting; 1: a call is waiting; 2: released.
    static STATE: AtomicU8 = AtomicU8::new(0);
    /// The hash of the thread that waits on the held path (0: none yet).
    static WAITER: AtomicU64 = AtomicU64::new(0);

    fn key(path: &Path) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        path.hash(&mut h);
        h.finish() | 1
    }

    fn thread_key(id: std::thread::ThreadId) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        id.hash(&mut h);
        h.finish() | 1
    }

    /// A held path: [`Slow::reached`] waits until a call is waiting on it, [`Slow::release`] lets every call go on.
    pub struct Slow(());

    /// Hold PATH: calls on it wait until [`Slow::release`].
    pub fn slow(path: &Path) -> Slow {
        slow_after(path, 0)
    }

    /// Hold PATH from its call number CALLS + 1 on: the first CALLS calls on it go on (a test holds the `remove_file`
    /// that comes after a `metadata`).
    pub fn slow_after(path: &Path, calls: u32) -> Slow {
        STATE.store(0, Ordering::SeqCst);
        WAITER.store(0, Ordering::SeqCst);
        PASS.store(calls, Ordering::SeqCst);
        HELD.store(key(path), Ordering::SeqCst);
        Slow(())
    }

    pub(crate) fn gate(path: &Path) {
        let held = HELD.load(Ordering::SeqCst);
        if held != 0
            && held == key(path)
            && PASS
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                .is_err()
        {
            WAITER.store(thread_key(std::thread::current().id()), Ordering::SeqCst);
            STATE.fetch_max(1, Ordering::SeqCst);
            while STATE.load(Ordering::SeqCst) != 2 {
                std::thread::yield_now();
            }
        }
    }

    impl Slow {
        /// Wait (this thread blocks) until a call is waiting on the path.
        pub fn reached(&self) {
            while STATE.load(Ordering::SeqCst) == 0 {
                std::thread::yield_now();
            }
        }

        /// Whether the call that waits on the path waits on THREAD (call it after [`Slow::reached`]).
        pub fn waits_on(&self, thread: std::thread::ThreadId) -> bool {
            WAITER.load(Ordering::SeqCst) == thread_key(thread)
        }

        /// Let every call waiting on the path, and any later one, go on.
        pub fn release(&self) {
            STATE.store(2, Ordering::SeqCst);
        }
    }

    impl Drop for Slow {
        fn drop(&mut self) {
            self.release();
            HELD.store(0, Ordering::SeqCst);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_write_is_read_back_and_replaces_what_was_there() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("a");
            write(b, &file, "one").unwrap();
            write(b, &file, b"two".as_slice()).unwrap();
            assert_eq!(read_to_string(b, &file).unwrap(), "two");
            assert_eq!(read(b, &file).unwrap(), b"two");
        })
        .unwrap();
    }

    /// The answers of `Path::exists`, `is_dir`, `is_file` and `is_symlink`, with a link followed or not as they do.
    #[test]
    fn the_path_questions_answer_as_the_path_methods_do() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let (file, link, gone) = (
                dir.path().join("f"),
                dir.path().join("l"),
                dir.path().join("none"),
            );
            write(b, &file, "x").unwrap();
            symlink(b, &file, &link).unwrap();
            assert!(present(b, &file) && present(b, &link) && !present(b, &gone));
            assert!(is_dir(b, dir.path()) && !is_dir(b, &file));
            assert!(is_file(b, &file) && is_file(b, &link) && !is_file(b, dir.path()));
            assert!(is_symlink(b, &link) && !is_symlink(b, &file) && !is_symlink(b, &gone));
        })
        .unwrap();
    }

    #[test]
    fn a_write_replaces_a_link_and_never_follows_it() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let (target, link) = (dir.path().join("target"), dir.path().join("link"));
            write(b, &target, "kept").unwrap();
            std::os::unix::fs::symlink(&target, &link).unwrap();
            write(b, &link, "through the link").unwrap();
            assert_eq!(read_to_string(b, &target).unwrap(), "kept");
            assert_eq!(read_to_string(b, &link).unwrap(), "through the link");
        })
        .unwrap();
    }

    #[test]
    fn a_missing_file_is_not_found_and_a_rename_moves_a_file() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let e = read_to_string(b, dir.path().join("none")).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::NotFound);
            let (from, to) = (dir.path().join("a"), dir.path().join("b"));
            write(b, &from, "x").unwrap();
            rename(b, &from, &to).unwrap();
            assert_eq!(read_to_string(b, &to).unwrap(), "x");
            assert!(read_to_string(b, &from).is_err());
        })
        .unwrap();
    }

    /// Under a slow disk that the test holds, the writes of an async append wait on the `FS` class's thread, never on
    /// the thread that runs the caller's runtime.
    #[test]
    fn the_async_append_leaves_the_caller_free_while_it_writes() {
        saman::entry(|b2| {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("log");
            let slow = disk::slow(&file);
            let caller = std::thread::current().id();
            let watcher = saman::spawn_thread("eitri-append-watch", move |_| {
                slow.reached();
                let on_caller = slow.waits_on(caller);
                slow.release();
                on_caller
            })
            .unwrap();
            let exec = saman::Executor::new(1).unwrap();
            exec.block_on(append_async(&file, true, b"line\n".as_slice()))
                .unwrap();
            assert!(
                !saman::join(b2, watcher).unwrap(),
                "the writes waited on the caller's thread"
            );
            let text = saman::entry(|b| read_to_string(b, &file)).unwrap().unwrap();
            assert_eq!(text, "line\n");
        })
        .unwrap();
    }
}
