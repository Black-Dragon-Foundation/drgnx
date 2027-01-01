//! eitri: file access that never follows a link (design 6.2 rule 4; docs/develop/runtime.md, "eitri").
//!
//! Generic: no drgnx type and no drgnx path. Used by gleipnir and draugr, and later by the file service.
//!
//! Every call here blocks its thread, so each takes saman's `&Blocking` token first (docs/develop/standards/
//! concurrency.md, "The `&Blocking` token"), and each has an async form (`<name>_async`) that copies its arguments and
//! runs the call on saman's `FS` blocking class. The calls are defined in this file, beside their async forms; the
//! modules hold the work:
//! - `open`: `open_path` and `open_beneath`, which refuse a link in any component and return the fd they checked;
//!   `stat_beneath` and `stat_in`, the status of a file resolved the same way.
//! - `read`: bounded reads of regular files only (a FIFO is never read): `read_regular` beneath a directory fd,
//!   `read_file` and `read_string` at an absolute path.
//! - `write`: writes by a temporary file and a rename, never through a link (`write_regular` beneath a directory fd,
//!   `replace_file` at an absolute path: the files standard's way to replace a file, docs/develop/standards/files.md);
//!   a leaf removed or made a link at the parent's held fd.
//! - `claim`: a shared `flock` on a path that shows a live maker or reader, and the probe that tells a live holder from a
//!   dead one (`take`, `probe`; the runner disk owners design, rule R3). A claim holds the inode it locked: a path that
//!   was removed or replaced meanwhile is refused.
//! - `lock`: the open file of a lock (`open_lock`), whose drop unlocks it.
//! - `cow`: NOCOW (`chattr +C`) on btrfs, set on a file just made empty (`create_new_nocow`) and read back
//!   (`nocow_of`); no other file system has the flag, and nothing is set there.
//! - `tree`: the one walk that sizes a tree (`tree_blocks`, `st_blocks`, a stop for its time budget) and the one
//!   removal of a whole tree beneath a root (`remove_tree`): every cleanup uses these two (runner disk spec §12).
//! - `socket`: the plain socket calls, `listen_unix` and the connects (the sockets standard's one owner).
//! - `token`: `open_path`, `read_regular`, `remove_beneath` and `exchange`, with their async forms, and `rename_new`. The
//!   `fs` module's calls (the `io::Result` shape) take the token too.
//! - `trusted`: a program that only root can change, found by fixed candidates and never through `PATH`; and
//!   `root_only_file`, the same checks for a data file without the execute bit.

use std::fmt;
use std::fs::File;
use std::io;
use std::os::fd::{AsFd, BorrowedFd};
use std::path::{Path, PathBuf};

use saman::Blocking;

pub mod claim;
mod commit;
mod cow;
mod extents;
pub mod fs;
mod lock;
mod open;
mod platform;
mod read;
pub mod safe;
pub mod socket;
pub mod sync;
mod token;
mod tree;
mod trusted;
pub mod watch;
mod write;

pub use commit::{Commit, commit_way, fast_commit_of};
pub use extents::{Extents, tree_extents, tree_extents_once};
pub use tree::FilesSeen;

/// What names a text that was read: its length and the FNV-1a of its bytes. Two programs get the same mark of the same
/// text, so one can tell the other what it read, and the other can see a change since then.
pub fn text_mark(text: &str) -> String {
    let hash = text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("{}-{hash:016x}", text.len())
}

/// The most bytes of a file that a part-wise copy holds at once.
pub const PART: usize = 64 << 10;

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static PARTS_READ: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How many bytes [`in_parts`] has read on this thread (a test counts the difference over a step).
#[cfg(any(test, feature = "test-support"))]
pub fn parts_read() -> u64 {
    PARTS_READ.with(std::cell::Cell::get)
}

/// Every byte of FROM to EACH, in pieces of [`PART`] at most; how many. The one copy of a file of any size: no caller
/// holds more of it than one piece.
pub fn in_parts<E: From<io::Error>>(
    from: &mut dyn io::Read,
    mut each: impl FnMut(&[u8]) -> Result<(), E>,
) -> Result<u64, E> {
    let mut part = vec![0; PART];
    let mut n = 0;
    loop {
        match from.read(&mut part) {
            Ok(0) => return Ok(n),
            Ok(got) => {
                each(&part[..got])?;
                n += got as u64;
                #[cfg(any(test, feature = "test-support"))]
                PARTS_READ.with(|c| c.set(c.get() + got as u64));
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
}
pub use lock::LockFile;
pub use open::{Kind, Meta, Pinned};
pub use token::{
    exchange, exchange_async, exchange_folders, open_path, open_path_async, read_regular,
    read_regular_async, remove_beneath, remove_beneath_async, rename_new,
};
pub use tree::{Slice, TreeSize};
pub use trusted::TrustedProgram;

use token::on_fs;

/// The most a read of a small file may hold (`/proc` and `/sys` figures, state records, scripts): 16 MiB.
pub const SMALL_FILE: u64 = 16 << 20;

// ---- reads (the module `read`)

/// The regular file at the absolute path ABS, at most CAP bytes: no link in any component is followed.
pub fn read_file(_b: &Blocking, abs: &Path, cap: u64) -> Result<Vec<u8>, FsError> {
    read::read_file(abs, cap)
}

/// [`read_file`] for an async caller.
pub async fn read_file_async(abs: &Path, cap: u64) -> Result<Vec<u8>, FsError> {
    let abs = abs.to_path_buf();
    on_fs("eitri-read-file", move |b| read_file(b, &abs, cap)).await
}

/// [`read_file`] as text: bytes that are not UTF-8 are an `Io` error of kind `InvalidData`.
pub fn read_string(_b: &Blocking, abs: &Path, cap: u64) -> Result<String, FsError> {
    read::read_string(abs, cap)
}

/// [`read_string`] for an async caller.
pub async fn read_string_async(abs: &Path, cap: u64) -> Result<String, FsError> {
    let abs = abs.to_path_buf();
    on_fs("eitri-read-string", move |b| read_string(b, &abs, cap)).await
}

/// [`read_regular`] with the file's status before the first byte and after the last, as the reading fd gave them.
pub fn read_regular_meta(
    _b: &Blocking,
    dir: BorrowedFd<'_>,
    rel: &Path,
    cap: u64,
) -> Result<(Vec<u8>, Meta, Meta), FsError> {
    read::read_regular_meta(dir, rel, cap)
}

/// [`read_regular_meta`] for an async caller: DIR is duplicated for the blocking thread.
pub async fn read_regular_meta_async(
    dir: BorrowedFd<'_>,
    rel: &Path,
    cap: u64,
) -> Result<(Vec<u8>, Meta, Meta), FsError> {
    let (dir, rel) = (dir.try_clone_to_owned()?, rel.to_path_buf());
    on_fs("eitri-read-regular-meta", move |b| {
        read_regular_meta(b, dir.as_fd(), &rel, cap)
    })
    .await
}

/// The file at PATH inside the kernel pseudo-filesystem ROOT (`/sys`, `/proc`): the kernel's links are resolved, and a
/// path that resolves outside ROOT is `Escapes`. Never for a hub file. It takes no token and has no async form: the
/// kernel answers a read of `/proc` or `/sys` from memory, and waits on no disk.
pub fn read_under(root: &Path, path: &Path, cap: u64) -> Result<Vec<u8>, FsError> {
    read::read_under(root, path, cap)
}

/// [`read_under`] as text: bytes that are not UTF-8 are an `Io` error of kind `InvalidData`.
pub fn read_under_string(root: &Path, path: &Path, cap: u64) -> Result<String, FsError> {
    read::read_under_string(root, path, cap)
}

// ---- opens (the modules `open` and `write`)

/// REL beneath DIR opened without following a link in any component and never outside DIR; KIND is checked on the fd.
pub fn open_beneath(
    _b: &Blocking,
    dir: BorrowedFd<'_>,
    rel: &Path,
    kind: Kind,
) -> Result<Pinned, FsError> {
    open::open_beneath(dir, rel, kind)
}

/// [`open_beneath`] for an async caller: DIR is duplicated for the blocking thread.
pub async fn open_beneath_async(
    dir: BorrowedFd<'_>,
    rel: &Path,
    kind: Kind,
) -> Result<Pinned, FsError> {
    let (dir, rel) = (dir.try_clone_to_owned()?, rel.to_path_buf());
    on_fs("eitri-open-beneath", move |b| {
        open_beneath(b, dir.as_fd(), &rel, kind)
    })
    .await
}

/// The regular file at the absolute path ABS opened for reading: a link at ABS is `Link`, anything else that is not a
/// regular file `NotRegular`.
pub fn open_read(_b: &Blocking, abs: &Path) -> Result<File, FsError> {
    write::open_read(abs)
}

/// [`open_read`] for an async caller.
pub async fn open_read_async(abs: &Path) -> Result<File, FsError> {
    let abs = abs.to_path_buf();
    on_fs("eitri-open-read", move |b| open_read(b, &abs)).await
}

/// The file at PATH opened for reading without waiting, following links: for a file the user links on purpose. The
/// caller checks what it opened.
pub fn open_following(_b: &Blocking, path: &Path) -> Result<File, FsError> {
    write::open_following(path)
}

/// [`open_following`] for an async caller.
pub async fn open_following_async(path: &Path) -> Result<File, FsError> {
    let path = path.to_path_buf();
    on_fs("eitri-open-following", move |b| open_following(b, &path)).await
}

/// The existing regular file at the absolute path ABS opened for writing in place (no link followed).
pub fn open_existing(_b: &Blocking, abs: &Path) -> Result<File, FsError> {
    write::open_existing(abs)
}

/// [`open_existing`] for an async caller.
pub async fn open_existing_async(abs: &Path) -> Result<File, FsError> {
    let abs = abs.to_path_buf();
    on_fs("eitri-open-existing", move |b| open_existing(b, &abs)).await
}

/// The regular file at the absolute path ABS opened for reading and writing, made with MODE when absent, never
/// truncated: the file a process holds a lock on, until the [`LockFile`] drops.
pub fn open_lock(_b: &Blocking, abs: &Path, mode: u32) -> Result<LockFile, FsError> {
    write::open_lock(abs, mode).map(LockFile::new)
}

/// [`open_lock`] for an async caller.
pub async fn open_lock_async(abs: &Path, mode: u32) -> Result<LockFile, FsError> {
    let abs = abs.to_path_buf();
    on_fs("eitri-open-lock", move |b| open_lock(b, &abs, mode)).await
}

/// The regular file at the absolute path ABS opened for appending, made with CREATE as its mode when absent and CREATE
/// is given; never truncated.
pub fn open_append(_b: &Blocking, abs: &Path, create: Option<u32>) -> Result<File, FsError> {
    write::open_append(abs, create)
}

/// [`open_append`] for an async caller.
pub async fn open_append_async(abs: &Path, create: Option<u32>) -> Result<File, FsError> {
    let abs = abs.to_path_buf();
    on_fs("eitri-open-append", move |b| open_append(b, &abs, create)).await
}

/// The regular file at the absolute path ABS made with MODE and opened for writing; a name that exists, a link
/// included, is `Io` of kind `AlreadyExists`.
pub fn create_exclusive(_b: &Blocking, abs: &Path, mode: u32) -> Result<File, FsError> {
    write::create_exclusive(abs, mode)
}

/// [`create_exclusive`] for an async caller.
pub async fn create_exclusive_async(abs: &Path, mode: u32) -> Result<File, FsError> {
    let abs = abs.to_path_buf();
    on_fs("eitri-create-exclusive", move |b| {
        create_exclusive(b, &abs, mode)
    })
    .await
}

/// The empty regular file at the absolute path ABS made with exactly MODE: `Ok(false)` when the name was taken.
pub fn create_new(_b: &Blocking, abs: &Path, mode: u32) -> Result<bool, FsError> {
    write::create_new(abs, mode)
}

/// [`create_new`] for an async caller.
pub async fn create_new_async(abs: &Path, mode: u32) -> Result<bool, FsError> {
    let abs = abs.to_path_buf();
    on_fs("eitri-create-new", move |b| create_new(b, &abs, mode)).await
}

/// [`create_new`] for a file that is rewritten in place all day and that another program can make again (a derived
/// store's database or its `-wal` and `-shm`): on btrfs the new, empty file gets NOCOW before anything is written to it
/// (`chattr +C`: no copy-on-write, so no extents scattered by in-place writes; no data checksums and no compression
/// for the file). On any other file system the file is made as `create_new` makes it. An error of the flag leaves the
/// file made (empty, copy-on-write): the caller tells it and goes on.
pub fn create_new_nocow(_b: &Blocking, abs: &Path, mode: u32) -> Result<bool, FsError> {
    write::create_new_nocow(abs, mode)
}

/// [`create_new_nocow`] for an async caller.
pub async fn create_new_nocow_async(abs: &Path, mode: u32) -> Result<bool, FsError> {
    let abs = abs.to_path_buf();
    on_fs("eitri-create-new-nocow", move |b| {
        create_new_nocow(b, &abs, mode)
    })
    .await
}

/// Whether the regular file at the absolute path ABS has NOCOW: `Ok(Some(flag))` on btrfs, `Ok(None)` on a file system
/// that has no such flag (or on macOS). A link in any component is refused; a name that is not there is an `Io` error
/// (`NotFound`).
pub fn nocow_of(_b: &Blocking, abs: &Path) -> Result<Option<bool>, FsError> {
    cow::nocow_of(abs)
}

/// [`nocow_of`] for an async caller.
pub async fn nocow_of_async(abs: &Path) -> Result<Option<bool>, FsError> {
    let abs = abs.to_path_buf();
    on_fs("eitri-nocow-of", move |b| nocow_of(b, &abs)).await
}

// ---- status (the modules `open` and `tree`)

/// The status of REL beneath DIR, resolved as [`open_beneath`] resolves it; the file is never opened.
pub fn stat_beneath(_b: &Blocking, dir: BorrowedFd<'_>, rel: &Path) -> Result<Meta, FsError> {
    open::stat_beneath(dir, rel)
}

/// [`stat_beneath`] for an async caller: DIR is duplicated for the blocking thread.
pub async fn stat_beneath_async(dir: BorrowedFd<'_>, rel: &Path) -> Result<Meta, FsError> {
    let (dir, rel) = (dir.try_clone_to_owned()?, rel.to_path_buf());
    on_fs("eitri-stat-beneath", move |b| {
        stat_beneath(b, dir.as_fd(), &rel)
    })
    .await
}

/// The status of NAME, one component, in DIR (the link itself never followed: a link is `Link`).
pub fn stat_in(_b: &Blocking, dir: BorrowedFd<'_>, name: &Path) -> Result<Meta, FsError> {
    open::stat_in(dir, name)
}

/// [`stat_in`] for an async caller: DIR is duplicated for the blocking thread.
pub async fn stat_in_async(dir: BorrowedFd<'_>, name: &Path) -> Result<Meta, FsError> {
    let (dir, name) = (dir.try_clone_to_owned()?, name.to_path_buf());
    on_fs("eitri-stat-in", move |b| stat_in(b, dir.as_fd(), &name)).await
}

/// The blocks the tree at ROOT holds, in bytes; no link followed. OUT_OF_TIME is asked between entries and ends the
/// walk early, incomplete.
pub fn tree_blocks(
    _b: &Blocking,
    root: &Path,
    out_of_time: &dyn Fn() -> bool,
) -> io::Result<TreeSize> {
    saman::plane::check("eitri::tree_blocks");
    tree::tree_blocks(root, out_of_time)
}

/// [`tree_blocks`] for an async caller: OUT_OF_TIME goes to the blocking thread.
pub async fn tree_blocks_async(
    root: &Path,
    out_of_time: impl Fn() -> bool + Send + 'static,
) -> io::Result<TreeSize> {
    let root = root.to_path_buf();
    on_fs("eitri-tree-blocks", move |b| {
        tree_blocks(b, &root, &out_of_time)
    })
    .await
}

/// Which regular files [`tree_blocks_links`] counts, by their link count (names). Folders and links always count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Links {
    /// The files with at most this many names.
    UpTo(u64),
    /// The files with any number of names but this one.
    Except(u64),
}

/// [`tree_blocks`] that counts a regular file only when its link count is in LINKS: the runner's content store sizes
/// each shared file at the one holder that its removal frees.
pub fn tree_blocks_links(
    _b: &Blocking,
    root: &Path,
    out_of_time: &dyn Fn() -> bool,
    links: Links,
) -> io::Result<TreeSize> {
    saman::plane::check("eitri::tree_blocks_links");
    tree::tree_blocks_links(root, out_of_time, links)
}

/// [`tree_blocks`] that counts each file once: one that SEEN has is left out, and SEEN has every file of the tree after it.
/// With one SEEN for many trees, a file that has a name in more than one of them counts in the first.
pub fn tree_blocks_once(
    _b: &Blocking,
    root: &Path,
    out_of_time: &dyn Fn() -> bool,
    seen: &mut FilesSeen,
) -> io::Result<TreeSize> {
    saman::plane::check("eitri::tree_blocks_once");
    tree::tree_blocks_once(root, out_of_time, seen)
}

// ---- writes (the modules `write` and `tree`)

/// BYTES to REL beneath DIR through a temporary file and a rename, with MODE: a link at REL is replaced, never followed.
pub fn write_regular(
    _b: &Blocking,
    dir: BorrowedFd<'_>,
    rel: &Path,
    bytes: &[u8],
    mode: u32,
) -> Result<(), FsError> {
    write::write_regular(dir, rel, bytes, mode)
}

/// [`write_regular`] of every byte of FROM, a part at a time ([`in_parts`]).
pub fn write_regular_from(
    _b: &Blocking,
    dir: BorrowedFd<'_>,
    rel: &Path,
    from: &mut dyn io::Read,
    mode: u32,
) -> Result<(), FsError> {
    write::write_regular_from(dir, rel, from, mode)
}

/// The temporary files of [`write_regular`] and its kin that a process left in the directory DIR when it was ended in a write
/// (`.eitri-<16 hex>`), removed: each whose lock no process holds. The writer of such a file holds its lock from its making
/// to its rename. Returns how many went.
pub fn sweep_temps(_b: &Blocking, dir: &Path) -> io::Result<usize> {
    write::sweep_temps(dir)
}

/// [`write_regular`] for an async caller: DIR is duplicated for the blocking thread.
pub async fn write_regular_async(
    dir: BorrowedFd<'_>,
    rel: &Path,
    bytes: &[u8],
    mode: u32,
) -> Result<(), FsError> {
    let (dir, rel, bytes) = (dir.try_clone_to_owned()?, rel.to_path_buf(), bytes.to_vec());
    on_fs("eitri-write-regular", move |b| {
        write_regular(b, dir.as_fd(), &rel, &bytes, mode)
    })
    .await
}

/// The file at the absolute path ABS replaced with BYTES (the files standard's way): a link at ABS is replaced, never
/// followed, and a reader sees the old bytes or the new ones. An existing file keeps its permission bits.
pub fn replace_file(_b: &Blocking, abs: &Path, bytes: &[u8]) -> Result<(), FsError> {
    // it syncs: a sync waits behind every other write of the disk
    saman::plane::check("eitri::replace_file");
    write::replace_file(abs, bytes)
}

/// [`replace_file`] for an async caller.
pub async fn replace_file_async(abs: &Path, bytes: &[u8]) -> Result<(), FsError> {
    let (abs, bytes) = (abs.to_path_buf(), bytes.to_vec());
    on_fs("eitri-replace-file", move |b| replace_file(b, &abs, &bytes)).await
}

/// [`replace_file`] for a file others must not read: the new file has exactly MODE (less the umask).
pub fn replace_file_mode(
    _b: &Blocking,
    abs: &Path,
    bytes: &[u8],
    mode: u32,
) -> Result<(), FsError> {
    saman::plane::check("eitri::replace_file_mode");
    write::replace_file_mode(abs, bytes, mode)
}

/// [`replace_file_mode`] for an async caller.
pub async fn replace_file_mode_async(abs: &Path, bytes: &[u8], mode: u32) -> Result<(), FsError> {
    let (abs, bytes) = (abs.to_path_buf(), bytes.to_vec());
    on_fs("eitri-replace-file-mode", move |b| {
        replace_file_mode(b, &abs, &bytes, mode)
    })
    .await
}

/// The file at DEST replaced with BYTES through the temporary file TMP the caller names (its name is a protocol).
pub fn replace_via(_b: &Blocking, tmp: &Path, dest: &Path, bytes: &[u8]) -> Result<(), FsError> {
    saman::plane::check("eitri::replace_via");
    write::replace_via(tmp, dest, bytes)
}

/// [`replace_via`] for an async caller.
pub async fn replace_via_async(tmp: &Path, dest: &Path, bytes: &[u8]) -> Result<(), FsError> {
    let (tmp, dest, bytes) = (tmp.to_path_buf(), dest.to_path_buf(), bytes.to_vec());
    on_fs("eitri-replace-via", move |b| {
        replace_via(b, &tmp, &dest, &bytes)
    })
    .await
}

/// BYTES written into the existing regular file at the absolute path ABS where it stands (its inode and its locks
/// stay): for a control file such as a cgroup's.
pub fn write_in_place(_b: &Blocking, abs: &Path, bytes: &[u8]) -> Result<(), FsError> {
    write::write_in_place(abs, bytes)
}

/// [`write_in_place`] for an async caller.
pub async fn write_in_place_async(abs: &Path, bytes: &[u8]) -> Result<(), FsError> {
    let (abs, bytes) = (abs.to_path_buf(), bytes.to_vec());
    on_fs("eitri-write-in-place", move |b| {
        write_in_place(b, &abs, &bytes)
    })
    .await
}

/// REL beneath DIR made a link holding the bytes TARGET, never resolved; an old link or regular file there is replaced.
pub fn symlink_beneath(
    _b: &Blocking,
    dir: BorrowedFd<'_>,
    rel: &Path,
    target: &[u8],
) -> Result<(), FsError> {
    write::symlink_beneath(dir, rel, target)
}

/// [`symlink_beneath`] for an async caller: DIR is duplicated for the blocking thread.
pub async fn symlink_beneath_async(
    dir: BorrowedFd<'_>,
    rel: &Path,
    target: &[u8],
) -> Result<(), FsError> {
    let (dir, rel, target) = (
        dir.try_clone_to_owned()?,
        rel.to_path_buf(),
        target.to_vec(),
    );
    on_fs("eitri-symlink-beneath", move |b| {
        symlink_beneath(b, dir.as_fd(), &rel, &target)
    })
    .await
}

/// The directory FROM renamed to TO (absolute paths, no link in either parent; FROM itself a directory).
pub fn rename_dir(_b: &Blocking, from: &Path, to: &Path) -> Result<(), FsError> {
    write::rename_dir(from, to)
}

/// [`rename_dir`] for an async caller.
pub async fn rename_dir_async(from: &Path, to: &Path) -> Result<(), FsError> {
    let (from, to) = (from.to_path_buf(), to.to_path_buf());
    on_fs("eitri-rename-dir", move |b| rename_dir(b, &from, &to)).await
}

/// The regular file FROM renamed to TO (absolute paths, no link in either parent; FROM itself a regular file).
pub fn rename_file(_b: &Blocking, from: &Path, to: &Path) -> Result<(), FsError> {
    write::rename_file(from, to)
}

/// [`rename_file`] for an async caller.
pub async fn rename_file_async(from: &Path, to: &Path) -> Result<(), FsError> {
    let (from, to) = (from.to_path_buf(), to.to_path_buf());
    on_fs("eitri-rename-file", move |b| rename_file(b, &from, &to)).await
}

/// [`rename_file`] with no directory sync: for a caller that makes a whole tree durable with one [`sync_fs`] after its
/// many renames (a rename that is synced costs two `fsync`s a file).
pub fn rename_file_unsynced(_b: &Blocking, from: &Path, to: &Path) -> Result<(), FsError> {
    write::rename_file_unsynced(from, to)
}

/// [`rename_dir`] with no directory sync, for the same callers as [`rename_file_unsynced`].
pub fn rename_dir_unsynced(_b: &Blocking, from: &Path, to: &Path) -> Result<(), FsError> {
    write::rename_dir_unsynced(from, to)
}

/// Everything written so far on the file system that holds the directory DIR is on disk when this returns: one `syncfs`
/// (an `fsync` of DIR where the system has none). Its time follows what every other writer left dirty, so one function
/// only may call it (the standards table's `[[one_caller]]` row, rule `one-caller`); a caller that needs its own writes
/// durable flushes them ([`sync::data`]) and commits its renames ([`commit_metadata`]).
pub fn sync_fs(_b: &Blocking, dir: &Path) -> Result<(), FsError> {
    write::sync_fs(dir)
}

/// The metadata changes (renames) in DIRS, the directories a caller changed with the last changed last, durable before
/// this returns, without the data other writers left ([`commit`]: the btrfs transaction commit, one journal force on
/// ext4 and xfs, an `fsync` of each directory elsewhere). The way it took is returned.
pub fn commit_metadata(_b: &Blocking, dirs: &[PathBuf]) -> Result<Commit, FsError> {
    commit::commit_metadata(dirs)
}

/// How many directory syncs this thread has made, for a test that counts them over a step.
#[cfg(any(test, feature = "test-support"))]
pub use write::{count_data_syncs, data_syncs, dir_syncs, fs_syncs, metadata_commits};

/// The unix socket FROM renamed to TO (absolute paths, no link in either parent; FROM itself a socket).
pub fn rename_socket(_b: &Blocking, from: &Path, to: &Path) -> Result<(), FsError> {
    write::rename_socket(from, to)
}

/// [`rename_socket`] for an async caller.
pub async fn rename_socket_async(from: &Path, to: &Path) -> Result<(), FsError> {
    let (from, to) = (from.to_path_buf(), to.to_path_buf());
    on_fs("eitri-rename-socket", move |b| rename_socket(b, &from, &to)).await
}

/// `ROOT/REL` removed whole: each folder on the way opened without following a link, and below it a link removed as a
/// link.
pub fn remove_tree(_b: &Blocking, root: &Path, rel: &Path) -> io::Result<()> {
    tree::remove_tree(root, rel)
}

/// [`remove_tree`] in a slice of at most MAX_BYTES (and one entry): call it again until `done` ([`Slice`]).
pub fn remove_tree_slice(
    _b: &Blocking,
    root: &Path,
    rel: &Path,
    max_bytes: u64,
) -> io::Result<Slice> {
    tree::remove_tree_slice(root, rel, max_bytes)
}

/// [`remove_tree`] for an async caller.
pub async fn remove_tree_async(root: &Path, rel: &Path) -> io::Result<()> {
    let (root, rel) = (root.to_path_buf(), rel.to_path_buf());
    on_fs("eitri-remove-tree", move |b| remove_tree(b, &root, &rel)).await
}

// ---- checks (the module `trusted`)

/// The first of CANDIDATES that only root can change, and the identity it was checked under; never found through
/// `PATH`.
pub fn trusted_program(_b: &Blocking, candidates: &[&Path]) -> Result<TrustedProgram, FsError> {
    trusted::trusted_program(candidates)
}

/// [`trusted_program`] for an async caller.
pub async fn trusted_program_async(candidates: &[&Path]) -> Result<TrustedProgram, FsError> {
    let owned: Vec<PathBuf> = candidates.iter().map(|p| p.to_path_buf()).collect();
    on_fs("eitri-trusted-program", move |b| {
        let refs: Vec<&Path> = owned.iter().map(PathBuf::as_path).collect();
        trusted_program(b, &refs)
    })
    .await
}

/// A file only root can change, with no execute bit asked (the checks of [`trusted_program`]).
pub fn root_only_file(_b: &Blocking, path: &Path) -> Result<(), FsError> {
    trusted::root_only_file(path)
}

/// [`root_only_file`] for an async caller.
pub async fn root_only_file_async(path: &Path) -> Result<(), FsError> {
    let path = path.to_path_buf();
    on_fs("eitri-root-only-file", move |b| root_only_file(b, &path)).await
}

/// [`root_only_file`] with the owners widened to root or a system account (a uid of at most MAX_UID).
pub fn system_owned_file(_b: &Blocking, path: &Path, max_uid: u32) -> Result<(), FsError> {
    trusted::system_owned_file(path, max_uid)
}

/// [`system_owned_file`] for an async caller.
pub async fn system_owned_file_async(path: &Path, max_uid: u32) -> Result<(), FsError> {
    let path = path.to_path_buf();
    on_fs("eitri-system-owned-file", move |b| {
        system_owned_file(b, &path, max_uid)
    })
    .await
}

/// [`system_owned_file`], and the fd it checked: the caller uses that fd, never the path again.
pub fn pin_system_owned_file(_b: &Blocking, path: &Path, max_uid: u32) -> Result<Pinned, FsError> {
    trusted::pin_system_owned_file(path, max_uid)
}

/// [`pin_system_owned_file`] for an async caller.
pub async fn pin_system_owned_file_async(path: &Path, max_uid: u32) -> Result<Pinned, FsError> {
    let path = path.to_path_buf();
    on_fs("eitri-pin-system-owned-file", move |b| {
        pin_system_owned_file(b, &path, max_uid)
    })
    .await
}

/// Why an eitri call refused or failed. Nothing here is ever retried by resolving the path another way.
#[derive(Debug)]
pub enum FsError {
    /// A link in some component of `path` (or a magic link); it was not followed.
    Link {
        path: PathBuf,
    },
    /// The file is not a regular file (a FIFO, a socket, a device, a directory …), or a write target is
    /// neither absent, a link nor a regular file.
    NotRegular,
    /// A directory was wanted, or a component before the last is not a directory.
    NotDir,
    /// The file holds more than `cap` bytes.
    TooLarge {
        cap: u64,
    },
    /// A relative path that is absolute or has a `..` component (refused before any syscall), or a resolution
    /// that left the directory it started from.
    Escapes,
    /// No candidate is a program only root can change; `path` and `why` are the last candidate's.
    Untrusted {
        path: PathBuf,
        why: &'static str,
    },
    /// The platform cannot open without following links (Linux before 5.6, an OS with no such open).
    Unsupported(&'static str),
    Io(io::Error),
}

impl fmt::Display for FsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FsError::Link { path } => write!(
                f,
                "{}: a link in the path (links are never followed)",
                path.display()
            ),
            FsError::NotRegular => f.write_str("not a regular file"),
            FsError::NotDir => f.write_str("not a directory"),
            FsError::TooLarge { cap } => write!(f, "larger than {cap} bytes"),
            FsError::Escapes => {
                f.write_str("the path leaves its directory (absolute, or a `..` component)")
            }
            FsError::Untrusted { path, why } => {
                write!(f, "{}: not a trusted program: {why}", path.display())
            }
            FsError::Unsupported(why) => write!(f, "unsupported: {why}"),
            FsError::Io(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for FsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            FsError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for FsError {
    fn from(e: io::Error) -> Self {
        FsError::Io(e)
    }
}

impl From<rustix::io::Errno> for FsError {
    fn from(e: rustix::io::Errno) -> Self {
        FsError::Io(e.into())
    }
}

impl From<FsError> for villa::Error {
    /// A link, an escape and an untrusted program are `refused`; a file that is not the kind wanted or is too large
    /// is `invalid`; no way to open without links is `unavailable`; an io error is villa's own conversion of it.
    /// The user's sentence names the file's trouble, the error underneath is the source.
    fn from(e: FsError) -> villa::Error {
        match e {
            FsError::Io(e) => villa::Error::from(e),
            FsError::Link { .. } | FsError::Escapes | FsError::Untrusted { .. } => {
                villa::Error::refused(e.to_string()).with_source(e)
            }
            FsError::NotRegular | FsError::NotDir | FsError::TooLarge { .. } => {
                villa::Error::invalid(e.to_string()).with_source(e)
            }
            FsError::Unsupported(_) => villa::Error::unavailable(e.to_string()).with_source(e),
        }
    }
}

impl From<FsError> for io::Error {
    /// An `Io` error as it was; any other refusal as an `other` error carrying it.
    fn from(e: FsError) -> io::Error {
        match e {
            FsError::Io(e) => e,
            other => io::Error::other(other),
        }
    }
}
