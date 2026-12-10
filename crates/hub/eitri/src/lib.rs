//! eitri: file access that never follows a link (design 6.2 rule 4; docs/develop/runtime.md, "eitri").
//!
//! Generic: no drgnx type and no drgnx path. Used by gleipnir and draugr, and later by the file service.
//!
//! - `open`: `open_path` and `open_beneath`, which refuse a link in any component and return the fd they checked;
//!   `stat_beneath` and `stat_in`, the status of a file resolved the same way.
//! - `read`: bounded reads of regular files only (a FIFO is never read): `read_regular` beneath a directory fd,
//!   `read_file` and `read_string` at an absolute path.
//! - `write`: writes by a temporary file and a rename, never through a link (`write_regular` beneath a directory fd,
//!   `replace_file` at an absolute path: the files standard's way to replace a file, docs/develop/standards/files.md);
//!   a leaf removed or made a link at the parent's held fd.
//! - `tree`: the one walk that sizes a tree (`tree_blocks`, `st_blocks`, a stop for its time budget) and the one
//!   removal of a whole tree beneath a root (`remove_tree`): every cleanup uses these two (runner disk spec §12).
//! - `token`: `open_path`, `read_regular`, `remove_beneath` and `exchange` as callers outside see them: each takes
//!   saman's `&Blocking` token, and each has an async form (`<name>_async`) that runs it on saman's `FS` class. The
//!   `fs` module's calls do the same.
//! - `trusted`: a program that only root can change, found by fixed candidates and never through `PATH`; and
//!   `root_only_file`, the same checks for a data file without the execute bit.

use std::fmt;
use std::io;
use std::path::PathBuf;

pub mod fs;
mod open;
mod read;
mod token;
mod tree;
mod trusted;
mod write;

pub use open::{Kind, Meta, Pinned, open_beneath, stat_beneath, stat_in};
pub use read::{read_file, read_regular_meta, read_string, read_under, read_under_string};
pub use token::{
    exchange, exchange_async, open_path, open_path_async, read_regular, read_regular_async,
    remove_beneath, remove_beneath_async,
};
pub use tree::{TreeSize, remove_tree, tree_blocks};
pub use trusted::{
    TrustedProgram, pin_system_owned_file, root_only_file, system_owned_file, trusted_program,
};
pub use write::{
    create_exclusive, create_new, open_append, open_existing, open_following, open_lock, open_read,
    rename_dir, rename_file, rename_socket, replace_file, replace_file_mode, replace_via,
    symlink_beneath, write_in_place, write_regular,
};

/// The most a read of a small file may hold (`/proc` and `/sys` figures, state records, scripts): 16 MiB.
pub const SMALL_FILE: u64 = 16 << 20;

use std::fs::File;
use std::os::fd::BorrowedFd;
use std::path::Path;

fn not_built<T>() -> Result<T, FsError> {
    Err(FsError::Unsupported("not built yet"))
}

pub async fn read_file_async(abs: &Path, cap: u64) -> Result<Vec<u8>, FsError> {
    not_built()
}

pub async fn read_string_async(abs: &Path, cap: u64) -> Result<String, FsError> {
    not_built()
}

pub async fn read_regular_meta_async(
    dir: BorrowedFd<'_>,
    rel: &Path,
    cap: u64,
) -> Result<(Vec<u8>, Meta, Meta), FsError> {
    not_built()
}

pub async fn read_under_async(root: &Path, path: &Path, cap: u64) -> Result<Vec<u8>, FsError> {
    not_built()
}

pub async fn read_under_string_async(
    root: &Path,
    path: &Path,
    cap: u64,
) -> Result<String, FsError> {
    not_built()
}

pub async fn open_beneath_async(
    dir: BorrowedFd<'_>,
    rel: &Path,
    kind: Kind,
) -> Result<Pinned, FsError> {
    not_built()
}

pub async fn open_read_async(abs: &Path) -> Result<File, FsError> {
    not_built()
}

pub async fn open_following_async(path: &Path) -> Result<File, FsError> {
    not_built()
}

pub async fn open_existing_async(abs: &Path) -> Result<File, FsError> {
    not_built()
}

pub async fn open_lock_async(abs: &Path, mode: u32) -> Result<File, FsError> {
    not_built()
}

pub async fn open_append_async(abs: &Path, create: Option<u32>) -> Result<File, FsError> {
    not_built()
}

pub async fn create_exclusive_async(abs: &Path, mode: u32) -> Result<File, FsError> {
    not_built()
}

pub async fn create_new_async(abs: &Path, mode: u32) -> Result<bool, FsError> {
    not_built()
}

pub async fn stat_beneath_async(dir: BorrowedFd<'_>, rel: &Path) -> Result<Meta, FsError> {
    not_built()
}

pub async fn stat_in_async(dir: BorrowedFd<'_>, name: &Path) -> Result<Meta, FsError> {
    not_built()
}

pub async fn tree_blocks_async(
    root: &Path,
    out_of_time: impl Fn() -> bool + Send + 'static,
) -> io::Result<TreeSize> {
    Err(io::Error::other("not built yet"))
}

pub async fn write_regular_async(
    dir: BorrowedFd<'_>,
    rel: &Path,
    bytes: &[u8],
    mode: u32,
) -> Result<(), FsError> {
    not_built()
}

pub async fn replace_file_async(abs: &Path, bytes: &[u8]) -> Result<(), FsError> {
    not_built()
}

pub async fn replace_file_mode_async(abs: &Path, bytes: &[u8], mode: u32) -> Result<(), FsError> {
    not_built()
}

pub async fn replace_via_async(tmp: &Path, dest: &Path, bytes: &[u8]) -> Result<(), FsError> {
    not_built()
}

pub async fn write_in_place_async(abs: &Path, bytes: &[u8]) -> Result<(), FsError> {
    not_built()
}

pub async fn symlink_beneath_async(
    dir: BorrowedFd<'_>,
    rel: &Path,
    target: &[u8],
) -> Result<(), FsError> {
    not_built()
}

pub async fn rename_dir_async(from: &Path, to: &Path) -> Result<(), FsError> {
    not_built()
}

pub async fn rename_file_async(from: &Path, to: &Path) -> Result<(), FsError> {
    not_built()
}

pub async fn rename_socket_async(from: &Path, to: &Path) -> Result<(), FsError> {
    not_built()
}

pub async fn remove_tree_async(root: &Path, rel: &Path) -> io::Result<()> {
    Err(io::Error::other("not built yet"))
}

pub async fn trusted_program_async(candidates: &[&Path]) -> Result<TrustedProgram, FsError> {
    not_built()
}

pub async fn system_owned_file_async(path: &Path, max_uid: u32) -> Result<(), FsError> {
    not_built()
}

pub async fn pin_system_owned_file_async(path: &Path, max_uid: u32) -> Result<Pinned, FsError> {
    not_built()
}

pub async fn root_only_file_async(path: &Path) -> Result<(), FsError> {
    not_built()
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
