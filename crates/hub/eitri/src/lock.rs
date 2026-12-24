//! The open file of a lock ([`crate::open_lock`]), whose end is the lock's end.

use std::fs::File;
use std::ops::{Deref, DerefMut};
use std::os::fd::{AsFd, BorrowedFd};

/// An open file that a lock (`flock`) is taken on. Its drop unlocks the file before it closes it: a child that another
/// thread starts has a copy of the descriptor until its `exec`, and a close alone would leave the lock with that copy. An
/// unlock takes it from every copy, so no copy of the descriptor keeps the lock after this one; a process that must hold it
/// longer opens the file itself. An `exec` of this process runs no drop, and a process that dies lets the lock go.
#[derive(Debug)]
pub struct LockFile(File);

impl LockFile {
    pub(crate) fn new(file: File) -> LockFile {
        LockFile(file)
    }
}

impl Drop for LockFile {
    fn drop(&mut self) {
        if let Err(e) = self.0.unlock() {
            tracing::warn!("a lock goes only with its last descriptor: {e}");
        }
    }
}

impl std::borrow::Borrow<File> for LockFile {
    fn borrow(&self) -> &File {
        &self.0
    }
}

impl Deref for LockFile {
    type Target = File;

    fn deref(&self) -> &File {
        &self.0
    }
}

impl DerefMut for LockFile {
    fn deref_mut(&mut self) -> &mut File {
        &mut self.0
    }
}

impl AsFd for LockFile {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}
