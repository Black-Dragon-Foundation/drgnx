//! The flush of a file or a folder to the disk: the one place of it outside `eitri`'s own writes (the scanner rule
//! `no-fsync-outside-owner`; a store's WAL is flushed by `urdr`'s sync thread, never here).
//!
//! A flush waits for the disk, so every call takes the blocking token: it belongs on a thread that may wait, never on a
//! request or control path. The async forms run on `saman`'s `FS` class.

use std::fs::File;
use std::io;
use std::path::Path;

use saman::Blocking;

use crate::token::on_fs;

/// The data and the metadata of F are on the disk when this returns (`fsync`).
pub fn file(_b: &Blocking, f: &File) -> io::Result<()> {
    f.sync_all()
}

/// The data of F is on the disk when this returns (`fdatasync`): its size and times may not be. For a file that only
/// grows by appends.
pub fn data(_b: &Blocking, f: &File) -> io::Result<()> {
    #[cfg(any(test, feature = "test-support"))]
    crate::write::DATA_SYNCS.with(|c| c.set(c.get() + 1));
    f.sync_data()
}

/// The data and the metadata of the file that FD holds are on the disk when this returns (`fsync`): for a caller that
/// holds an fd (an `OpenOptions`-free write beneath a root), not a [`File`].
pub fn fd(_b: &Blocking, fd: impl std::os::fd::AsFd) -> io::Result<()> {
    rustix::fs::fsync(fd).map_err(io::Error::from)
}

/// [`file`] for an async caller: F goes to the `FS` class's thread and comes back flushed.
pub async fn file_async(f: File) -> io::Result<File> {
    on_fs("eitri-sync-file", move |b| file(b, &f).map(|()| f)).await
}

/// [`data`] for an async caller: F goes to the `FS` class's thread and comes back flushed.
pub async fn data_async(f: File) -> io::Result<File> {
    on_fs("eitri-sync-data", move |b| data(b, &f).map(|()| f)).await
}

/// The folder at DIR is on the disk, so a rename or a new name in it survives a crash. A file system with no folder sync
/// (`EINVAL`) has nothing to wait for.
pub fn dir(b: &Blocking, dir: impl AsRef<Path>) -> io::Result<()> {
    let d = crate::fs::open(b, dir.as_ref())?;
    match d.sync_all() {
        Err(e) if e.raw_os_error() == Some(rustix::io::Errno::INVAL.raw_os_error()) => Ok(()),
        done => done,
    }
}
