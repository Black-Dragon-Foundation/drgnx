//! A file's lease: the exclusive lock of `<file>.writer`, held by the store's thread from before the open of its write
//! connection until that connection is closed (its end unlocks the file; a process that dies lets it go too). It is the one
//! lock of a file's writer: every writable store takes it ([`crate::Store`], [`crate::open_owned`], Hrafn's vector
//! caches through them), and no other code locks `<file>.writer`.
//!
//! The lock file holds the holder's PID: the holder writes it right after it takes the lock and empties the file before
//! it lets the lock go, so the file is the one record of who holds the lease, with one writer (the holder).
//!
//! A second writer is refused in every process, this one included ([`Error::Leased`], with the PID from the lock file;
//! an empty one while a new holder has not written it yet). A store in this process that is to open again (a hub
//! restart in one process) is ended first: its end is joined and lets the lease go, so the next open finds it free.
//! Code that must wait for a holder of another process waits with [`wait_free`] (the kernel's lock is the event).

use crate::{Error, Result};
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};

/// The lease of the file at PATH, held until it is dropped: the update's, on each store from before it copies it until
/// the new program is about to start. A holder in any process, this one included, is [`Error::Leased`].
pub fn take(b: &saman::Blocking, path: &Path) -> Result<Lease> {
    Lease::take(b, path)
}

/// The held lease of one file.
pub struct Lease {
    /// The lock file; the lease's end unlocks it (none once dropped).
    lock: Option<eitri::LockFile>,
}

/// The lock file of the file at PATH: `<absolute path>.writer`.
pub(crate) fn lock_path(path: &Path) -> Result<PathBuf> {
    let abs = std::path::absolute(path)?;
    let mut name = abs.into_os_string();
    name.push(".writer");
    Ok(PathBuf::from(name))
}

/// The PID that the lock file F names (empty: nobody, or a holder that has not written it yet).
fn holder_of(f: &mut std::fs::File) -> String {
    let mut holder = String::new();
    // the holder's PID only names who it is; an unreadable lock file names nobody
    if f.rewind().is_err() || f.read_to_string(&mut holder).is_err() {
        holder.clear();
    }
    holder.trim().to_string()
}

impl Lease {
    /// The lease of the file at PATH; a holder in any process, this one included, is [`Error::Leased`]. Blocking: on a
    /// blocking thread only.
    pub(crate) fn take(b: &saman::Blocking, path: &Path) -> Result<Lease> {
        let mut f = eitri::open_lock(b, &lock_path(path)?, 0o600)?;
        match f.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(Error::Leased {
                    file: path.display().to_string(),
                    holder: holder_of(&mut f),
                });
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
        }
        let lease = Lease { lock: Some(f) };
        lease.write_holder(Some(std::process::id()))?;
        Ok(lease)
    }

    /// The lock file holds PID (none: empty), who a refused writer names.
    fn write_holder(&self, pid: Option<u32>) -> Result<()> {
        let Some(mut f) = self.lock.as_deref() else {
            return Ok(());
        };
        f.set_len(0)?;
        f.rewind()?;
        if let Some(pid) = pid {
            write!(f, "{pid}")?;
        }
        Ok(())
    }
}

/// Who holds the lease of the file at PATH now: the PID that its lock file names (empty: it names none), or none when no
/// process holds it. A lock file that a dead holder left is not held: the kernel's lock says it, not the text. The question
/// takes the lock for a moment when it is free, so ask only where no store can open meanwhile (an update holds the gate).
pub fn holder(b: &saman::Blocking, path: &Path) -> Result<Option<String>> {
    let lock = lock_path(path)?;
    if !eitri::fs::present(b, &lock) {
        return Ok(None);
    }
    let mut f = eitri::open_lock(b, &lock, 0o600)?;
    match f.try_lock() {
        Ok(()) => {
            f.unlock()?;
            Ok(None)
        }
        Err(std::fs::TryLockError::WouldBlock) => Ok(Some(holder_of(&mut f))),
        Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
    }
}

/// Ends when no writer holds the lease of the file at PATH: the holder's end (its store's, or its process's) is the event,
/// the kernel's lock wakes this wait; no clock. The lease is not kept: the caller opens its store itself. Blocking: on a
/// thread of its own, never on a runtime's.
pub fn wait_free(b: &saman::Blocking, path: &Path) -> Result<()> {
    let f = eitri::open_lock(b, &lock_path(path)?, 0o600)?;
    f.lock()?;
    // let go by the unlock, as at a lease's end
    f.unlock()?;
    Ok(())
}

impl Drop for Lease {
    fn drop(&mut self) {
        // the file names nobody before the lock goes (a later holder in another process is never taken for this one);
        // a failed write only leaves this PID, which a holder of another process overwrites when it takes the lock
        if let Err(e) = self.write_holder(None) {
            tracing::warn!("urdr: the lock file keeps a released holder's PID: {e}");
        }
        // unlocked before the close: a child that another thread starts has a copy of the descriptor until its `exec`, and
        // the lock would stay with that copy; the unlock takes it from every copy
        if let Some(f) = self.lock.take()
            && let Err(e) = f.unlock()
        {
            tracing::warn!("urdr: the lease's lock goes only with its last descriptor: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // [D] (a restart that was refused, 2026-12-23): a child that another thread starts has a copy of the lock's descriptor
    // until its `exec`; a lease that ends in that time is free all the same. The copy here is that child's, held for as
    // long as the test needs
    #[test]
    fn a_released_lease_is_free_while_a_child_still_has_its_descriptor() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("x.db");
            let first = Lease::take(b, &file).unwrap();
            let childs = first.lock.as_ref().unwrap().try_clone().unwrap();
            drop(first);
            let again = Lease::take(b, &file).map(drop);
            assert!(again.is_ok(), "the next open is refused: {again:?}");
            drop(childs);
        })
        .unwrap();
    }

    // [D] the same for an open that does not come to its end after it took the lease: one that returns early, and one
    // that panics
    #[test]
    fn an_open_that_fails_or_panics_frees_the_lease_for_a_childs_copy_too() {
        saman::entry(|b| {
            for panics in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let file = dir.path().join("x.db");
                let (tx, rx) = std::sync::mpsc::channel();
                let open = {
                    let file = file.clone();
                    saman::spawn_thread("urdr-test-open", move |b| -> Result<()> {
                        let lease = Lease::take(b, &file)?;
                        let childs = lease.lock.as_ref().unwrap().try_clone()?;
                        saman::delivered(tx.send(childs), "test: the child's copy");
                        assert!(!panics, "the open panics");
                        Err(Error::Missing)
                    })
                    .unwrap()
                };
                let ended = saman::join(b, open);
                assert_eq!(ended.is_err(), panics, "{ended:?}");
                let childs = saman::recv(b, &rx).unwrap();
                let again = Lease::take(b, &file).map(drop);
                assert!(again.is_ok(), "panics: {panics}: refused: {again:?}");
                drop(childs);
            }
        })
        .unwrap();
    }

    #[test]
    fn a_second_holder_is_refused_in_this_process_and_in_any_other() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("x.db");
            let lock = lock_path(&file).unwrap();
            let first = Lease::take(b, &file).unwrap();
            assert_eq!(
                eitri::read_string(b, &lock, 64).unwrap(),
                std::process::id().to_string(),
                "the holder's PID"
            );
            // a second open of this process is refused at once, named by this process's PID (on a thread of its own:
            // an open that waited instead would hold the test, and the bound below fails it)
            let (tx, rx) = std::sync::mpsc::channel();
            let second = {
                let file = file.clone();
                saman::spawn_thread("urdr-test-lease", move |b| {
                    let got = Lease::take(b, &file).map(drop);
                    saman::delivered(tx.send(got), "test: the second lease");
                })
                .unwrap()
            };
            let got = skuld::wait_until("the second open answers", 10, || rx.try_recv().ok());
            match got {
                Err(Error::Leased { holder, .. }) => {
                    assert_eq!(holder, std::process::id().to_string(), "the holder's PID");
                }
                other => panic!("a second holder of this process is refused: {other:?}"),
            }
            saman::join(b, second).unwrap();
            drop(first);
            // the released lease is free for the next open
            drop(Lease::take(b, &file).unwrap());
            assert_eq!(
                eitri::read_string(b, &lock, 64).unwrap(),
                "",
                "a released lease names nobody"
            );
            // a holder that is no lease of this process (another process's lock, its PID in the file) is refused,
            // and named; one that has not written its PID yet is refused too
            let mut other = eitri::open_lock(b, &lock, 0o600).unwrap();
            other.try_lock().unwrap();
            for (pid, named) in [("", ""), ("4194305", "4194305")] {
                other.set_len(0).unwrap();
                other.rewind().unwrap();
                write!(other, "{pid}").unwrap();
                match Lease::take(b, &file) {
                    Err(Error::Leased { file: f, holder }) => {
                        assert_eq!(f, file.display().to_string());
                        assert_eq!(holder, named, "the holder's PID");
                    }
                    Err(e) => panic!("{e}"),
                    Ok(_) => panic!("a holder in another process is refused"),
                }
            }
        })
        .unwrap();
    }
}
