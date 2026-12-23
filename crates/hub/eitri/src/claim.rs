//! The claim: a shared `flock` on a path that shows a live maker or reader of what that path names (runner disk owners
//! design, rule R3). Each live maker or reader of an item holds a shared lock on the item's claim path; a probe (a
//! non-blocking exclusive lock, let go at once) tells a live holder from a dead one, because the kernel drops a lock when
//! its process ends. Nothing here reads "this process started" as "the holder is dead".
//!
//! A claim path is a file (made with mode `0600` when it is missing) or a directory (a directory takes a `flock` as a
//! file does, and needs only read access). A claim path never moves while someone may take it, except with the folder
//! that holds it.
//!
//! [`hold`] is the waiting, exclusive form: the one writer of what the path names (a runner's mirror), which a second
//! writer waits for.

use std::fmt;
use std::fs::{File, TryLockError};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use saman::Blocking;

use crate::FsError;

/// A shared lock on a claim path; it goes when the claim drops or the process ends.
#[derive(Debug)]
pub struct Claim {
    _file: File,
}

/// Why a claim was not taken.
#[derive(Debug)]
pub enum ClaimError {
    /// A probe or a removal holds the path exclusively now.
    Busy,
    /// The path was removed or replaced while the lock was taken: a holder never holds a lock on an unlinked inode.
    Replaced,
    Fs(FsError),
}

impl fmt::Display for ClaimError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ClaimError::Busy => write!(f, "the claim is held exclusively now"),
            ClaimError::Replaced => write!(f, "the claim path was replaced while it was taken"),
            ClaimError::Fs(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for ClaimError {}

/// What a probe of a claim path found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Probe {
    /// Some process holds a claim on the path now.
    Live,
    /// The path is there and no process holds a claim on it.
    Dead,
    /// There is no such path.
    Gone,
}

fn io_err(e: io::Error) -> ClaimError {
    ClaimError::Fs(FsError::Io(e))
}

/// The end of a claim unlocks the file before it closes it: a child that another thread starts has a copy of the
/// descriptor until its `exec`, and the lock would stay with that copy. An unlock takes it from every copy. A claim kept
/// through an `exec` of this process ([`Claim::keep_on_exec`]) is not ended here: an `exec` runs no drop.
impl Drop for Claim {
    fn drop(&mut self) {
        if let Err(e) = self._file.unlock() {
            tracing::warn!("a claim's lock goes only with its last descriptor: {e}");
        }
    }
}

impl Claim {
    /// The lock stays held through an `exec` of this process: the program it becomes holds it to its end (a runner's
    /// `git-receive` that execs `git receive-pack` as the mirror's one writer).
    pub fn keep_on_exec(&self) -> io::Result<()> {
        rustix::io::fcntl_setfd(&self._file, rustix::io::FdFlags::empty()).map_err(io::Error::from)
    }

    /// Whether the lock goes at an `exec` of this process (true until [`Claim::keep_on_exec`]).
    pub fn closes_on_exec(&self) -> io::Result<bool> {
        rustix::io::fcntl_getfd(&self._file)
            .map(|f| f.contains(rustix::io::FdFlags::CLOEXEC))
            .map_err(io::Error::from)
    }

    /// Whether PATH still names the inode this claim locks (false: the path was removed or replaced, and the claim
    /// shows nothing of what the path names now).
    pub fn names(&self, path: &Path) -> io::Result<bool> {
        let held = self._file.metadata()?;
        match std::fs::symlink_metadata(path) {
            Ok(now) => Ok(now.dev() == held.dev() && now.ino() == held.ino()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }
}

/// A shared, non-blocking lock on PATH. A directory is opened as it is; a file is made with mode `0600` when it is
/// missing. A path that a probe or a removal holds exclusively is [`ClaimError::Busy`].
pub fn take(b: &Blocking, path: &Path) -> Result<Claim, ClaimError> {
    lock(b, path, false)
}

/// [`take`], but alone: an exclusive, non-blocking lock. A second taker of any kind (shared or alone) is
/// [`ClaimError::Busy`] while it lasts, so it is the one decision of "who makes this" between processes; a probe sees it
/// as [`Probe::Live`].
pub fn take_alone(b: &Blocking, path: &Path) -> Result<Claim, ClaimError> {
    lock(b, path, true)
}

/// An exclusive lock on PATH that waits until every other holder (shared or alone) lets go: the one writer of what
/// PATH names. A file is made with mode `0600` when it is missing.
/// The thread that calls it waits: the kernel gives the lock when the holder ends or dies (no timer, no probe loop).
pub fn hold(b: &Blocking, path: &Path) -> Result<Claim, ClaimError> {
    let file = if path.is_dir() {
        File::open(path).map_err(io_err)?
    } else {
        crate::open_lock(b, path, 0o600).map_err(ClaimError::Fs)?
    };
    file.lock().map_err(io_err)?;
    let claim = Claim { _file: file };
    if !claim.names(path).map_err(io_err)? {
        return Err(ClaimError::Replaced);
    }
    Ok(claim)
}

/// Blocks until no process holds PATH (an exclusive lock, which the kernel gives when every holder, shared or alone, has
/// ended or died), then lets it go at once. The thread that calls it is the waiter: the kernel is the event source.
pub fn wait_free(b: &Blocking, path: &Path) -> Result<(), ClaimError> {
    let file = if path.is_dir() {
        File::open(path).map_err(io_err)?
    } else {
        crate::open_lock(b, path, 0o600).map_err(ClaimError::Fs)?
    };
    file.lock().map_err(io_err)?;
    drop(Claim { _file: file });
    Ok(())
}

fn lock(b: &Blocking, path: &Path, alone: bool) -> Result<Claim, ClaimError> {
    let file = if path.is_dir() {
        File::open(path).map_err(io_err)?
    } else {
        crate::open_lock(b, path, 0o600).map_err(ClaimError::Fs)?
    };
    let got = if alone {
        file.try_lock()
    } else {
        file.try_lock_shared()
    };
    match got {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Err(ClaimError::Busy),
        Err(TryLockError::Error(e)) => return Err(io_err(e)),
    }
    let claim = Claim { _file: file };
    if !claim.names(path).map_err(io_err)? {
        return Err(ClaimError::Replaced);
    }
    Ok(claim)
}

/// Whether a process holds a claim on PATH: a non-blocking exclusive lock, let go at once. Nothing is made.
pub fn probe(_b: &Blocking, path: &Path) -> Result<Probe, ClaimError> {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Probe::Gone),
        Err(e) => return Err(io_err(e)),
    };
    match file.try_lock() {
        Ok(()) => {
            drop(Claim { _file: file });
            Ok(Probe::Dead)
        }
        Err(TryLockError::WouldBlock) => Ok(Probe::Live),
        Err(TryLockError::Error(e)) => Err(io_err(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // [D] (a store's restart that was refused, 2026-12-23): a child that another thread starts has a copy of the lock's
    // descriptor until its `exec`; a claim of any kind that ends in that time is free all the same. The copy here is that
    // child's, held for as long as the test needs
    #[test]
    fn a_dropped_claim_is_free_while_a_child_still_has_its_descriptor() {
        type Take = fn(&Blocking, &Path) -> Result<Claim, ClaimError>;
        saman::entry(|b| {
            for (kind, taken) in [
                ("shared", take as Take),
                ("alone", take_alone as Take),
                ("held", hold as Take),
            ] {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("claim");
                let claim = taken(b, &path).unwrap();
                let childs = claim._file.try_clone().unwrap();
                drop(claim);
                assert_eq!(probe(b, &path).unwrap(), Probe::Dead, "{kind}");
                assert!(take_alone(b, &path).is_ok(), "{kind}: the next taker");
                drop(childs);
            }
        })
        .unwrap();
    }
}
