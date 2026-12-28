//! A file's one read lane for a process that does not write it (work.db is the writer's, read by the hub's front, tools
//! and backup): a read-only store, opened at the first ask, and opened again when another file stands at the path. One
//! owner of the open and of the re-open rule; every reader asks it for the current lane [`Handle`] for each read and
//! keeps none.

use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::disk::Disks;
use crate::{Error, Handle, Mode, Result, Store, StoreSpec};

/// What the lane holds: the file it was opened on and the store that serves it.
struct Open {
    /// `(dev, inode)` of the file when it was opened.
    id: (u64, u64),
    /// Owns the store's threads; `shutdown` ends them when another file takes the path.
    store: Store,
    handle: Handle,
}

/// The lane's one state: not open yet (or the file was missing), open on a file, or ended for good.
enum Phase {
    Idle,
    Open(Box<Open>),
    Closed,
}

/// The read lane of one file, over a path that may not hold a file yet.
pub struct Reopen {
    path: PathBuf,
    readers: usize,
    disks: Disks,
    state: Arc<Mutex<Phase>>,
}

impl Reopen {
    /// A lane over PATH with READERS reader threads, its store on DISKS. Nothing is opened until the first ask.
    pub fn new(path: impl Into<PathBuf>, readers: usize, disks: Disks) -> Reopen {
        Reopen {
            path: path.into(),
            readers,
            disks,
            state: Arc::new(Mutex::new(Phase::Idle)),
        }
    }

    /// The file the lane reads.
    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// The disks that the lane's store joins.
    pub(crate) fn disks(&self) -> &Disks {
        &self.disks
    }

    /// The reads in flight on the lane now (none while it is not open).
    pub fn in_use(&self) -> usize {
        match &*saman::lock(&self.state) {
            Phase::Open(open) => open
                .handle
                .held_readers_over(std::time::Duration::ZERO)
                .len(),
            Phase::Idle | Phase::Closed => 0,
        }
    }

    /// The lane ends: the reads asked so far run, its threads end, and every later ask is `Error::Closed` (the hub's stop).
    /// Blocking.
    pub fn close(&self) {
        let old = std::mem::replace(&mut *saman::lock(&self.state), Phase::Closed);
        if let Phase::Open(open) = old {
            open.store.shutdown();
        }
    }

    /// The lane's handle for the file that stands at the path now: opened when it was not, and opened again when it is
    /// another file than the one the lane holds (a restore while the hub runs, as the writer's own tick sees it: the
    /// reads must not go through the unlinked old file). `Error::Missing` when there is no file. There is no timer: the
    /// check runs on each ask.
    pub async fn handle(&self) -> Result<Handle> {
        let (path, readers, disks, state) = (
            self.path.clone(),
            self.readers,
            self.disks.clone(),
            Arc::clone(&self.state),
        );
        saman::spawn_blocking("urdr-reopen", move |b| {
            let now = eitri::fs::metadata(b, &path)
                .ok()
                .map(|m| (m.dev(), m.ino()));
            // the guard ends before any step that takes the token (a stop, an open)
            let old = {
                let mut held = saman::lock(&state);
                match &*held {
                    Phase::Closed => return Err(Error::Closed),
                    Phase::Open(open) if Some(open.id) == now => return Ok(open.handle.clone()),
                    Phase::Open(_) | Phase::Idle => {}
                }
                std::mem::replace(&mut *held, Phase::Idle)
            };
            // the old store ends here: the reads asked of it run first, then its threads end
            if let Phase::Open(old) = old {
                old.store.shutdown();
            }
            let id = now.ok_or(Error::Missing)?;
            let spec = StoreSpec {
                path,
                mode: Mode::ReadOnly { readers },
                must_exist: false,
                schema: None,
            };
            let (store, handle) = Store::spawn_on(b, spec, &disks, saman::beat::Health::Shown)?;
            let mut held = saman::lock(&state);
            match &*held {
                // the lane was closed, or another ask opened it meanwhile: the one already there stays
                Phase::Closed | Phase::Open(_) => {
                    let (answer, lost) = match &*held {
                        Phase::Open(open) => (Ok(open.handle.clone()), store),
                        Phase::Closed | Phase::Idle => (Err(Error::Closed), store),
                    };
                    drop(held);
                    lost.shutdown();
                    answer
                }
                Phase::Idle => {
                    *held = Phase::Open(Box::new(Open {
                        id,
                        store,
                        handle: handle.clone(),
                    }));
                    Ok(handle)
                }
            }
        })
        .await
        .map_err(|_| Error::Panicked)?
    }
}
