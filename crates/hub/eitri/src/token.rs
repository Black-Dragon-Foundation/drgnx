//! The calls of the crate root that block and take saman's [`Blocking`] token (docs/develop/standards/concurrency.md,
//! "The `&Blocking` token"), and their async forms, which run the call on saman's `FS` blocking class.

use std::os::fd::BorrowedFd;
use std::path::Path;

use saman::Blocking;

use crate::{FsError, Kind, Pinned};

/// F on saman's `FS` class as the task TASK: a class that refuses (its queue is full) or a lost thread is an `Io` error.
pub(crate) async fn on_fs<T, E>(
    task: &'static str,
    f: impl FnOnce(&Blocking) -> Result<T, E> + Send + 'static,
) -> Result<T, E>
where
    T: Send + 'static,
    E: From<std::io::Error> + Send + 'static,
{
    match saman::blocking::FS.run(task, f).await {
        Ok(done) => done,
        Err(e) => Err(E::from(std::io::Error::other(e))),
    }
}

/// Opens the absolute path ABS without following a link in any component, then checks KIND on the fd (see the
/// module `open`).
pub fn open_path(_b: &Blocking, abs: &Path, kind: Kind) -> Result<Pinned, FsError> {
    crate::open::open_path(abs, kind)
}

/// [`open_path`] for an async caller.
pub async fn open_path_async(abs: &Path, kind: Kind) -> Result<Pinned, FsError> {
    let abs = abs.to_path_buf();
    on_fs("eitri-open-path", move |b| open_path(b, &abs, kind)).await
}

/// Reads the regular file REL beneath DIR: no link followed, never outside DIR, at most CAP bytes (see the module
/// `read`).
pub fn read_regular(
    _b: &Blocking,
    dir: BorrowedFd<'_>,
    rel: &Path,
    cap: u64,
) -> Result<Vec<u8>, FsError> {
    crate::read::read_regular(dir, rel, cap)
}

/// [`read_regular`] for an async caller: DIR is duplicated for the blocking thread.
pub async fn read_regular_async(
    dir: BorrowedFd<'_>,
    rel: &Path,
    cap: u64,
) -> Result<Vec<u8>, FsError> {
    let (dir, rel) = (dir.try_clone_to_owned()?, rel.to_path_buf());
    on_fs("eitri-read-regular", move |b| {
        use std::os::fd::AsFd;
        read_regular(b, dir.as_fd(), &rel, cap)
    })
    .await
}

/// Removes the leaf REL beneath DIR, never through a link (see the module `write`).
pub fn remove_beneath(_b: &Blocking, dir: BorrowedFd<'_>, rel: &Path) -> Result<(), FsError> {
    crate::write::remove_beneath(dir, rel)
}

/// [`remove_beneath`] for an async caller: DIR is duplicated for the blocking thread.
pub async fn remove_beneath_async(dir: BorrowedFd<'_>, rel: &Path) -> Result<(), FsError> {
    let (dir, rel) = (dir.try_clone_to_owned()?, rel.to_path_buf());
    on_fs("eitri-remove-beneath", move |b| {
        use std::os::fd::AsFd;
        remove_beneath(b, dir.as_fd(), &rel)
    })
    .await
}

/// Swaps the regular files A and B in one step (see the module `write`).
pub fn exchange(_b: &Blocking, a: &Path, b: &Path) -> Result<(), FsError> {
    crate::write::exchange(a, b)
}

/// Swaps the folders A and B in one step (see the module `write`).
pub fn exchange_folders(_b: &Blocking, a: &Path, b: &Path) -> Result<(), FsError> {
    crate::write::exchange_folders(a, b)
}

/// Renames the regular file FROM to TO only when nothing has that name (see the module `write`): whether it did.
pub fn rename_new(_b: &Blocking, from: &Path, to: &Path) -> Result<bool, FsError> {
    crate::write::rename_new(from, to)
}

/// [`exchange`] for an async caller.
pub async fn exchange_async(a: &Path, b: &Path) -> Result<(), FsError> {
    let (a, b) = (a.to_path_buf(), b.to_path_buf());
    on_fs("eitri-exchange", move |t| exchange(t, &a, &b)).await
}
