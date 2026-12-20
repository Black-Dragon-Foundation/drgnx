//! A file's lease: the exclusive lock of `<file>.writer`, held by the store's thread from before the open of its write
//! connection until that connection is closed (the lock goes with the descriptor, or with the process). While it is held,
//! no other writer of the file opens, in this process or another: the lock is the open file's, not the process's. Every
//! writable store takes it ([`crate::Store`], [`crate::open_owned`]): one writer of a file is a fact of the file, not of
//! the code.

use crate::{Error, Result};
use std::path::{Path, PathBuf};

/// The held lease of one file.
pub(crate) struct Lease {
    /// Held, never read: the lock lives as long as this descriptor.
    _lock: std::fs::File,
}

/// The lock file of the file at PATH: `<absolute path>.writer`.
pub(crate) fn lock_path(path: &Path) -> Result<PathBuf> {
    let abs = std::path::absolute(path)?;
    let mut name = abs.into_os_string();
    name.push(".writer");
    Ok(PathBuf::from(name))
}

impl Lease {
    /// The lease of the file at PATH; [`Error::Leased`] while another writer holds it.
    pub(crate) fn take(b: &saman::Blocking, path: &Path) -> Result<Lease> {
        let lock = lock_path(path)?;
        let f = eitri::open_lock(b, &lock, 0o600)?;
        match f.try_lock() {
            Ok(()) => Ok(Lease { _lock: f }),
            Err(std::fs::TryLockError::WouldBlock) => {
                Err(Error::Leased(path.display().to_string()))
            }
            Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
        }
    }
}
