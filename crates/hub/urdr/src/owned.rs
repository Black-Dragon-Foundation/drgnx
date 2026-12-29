//! A file whose writer runs on its caller's thread (spor's `streams.db`: the mailbox thread writes it, in an order
//! that the segment files and the SQL share). [`open_owned`] is the one way such a caller gets the writing connection,
//! which [`Owned`] keeps and lends, and what a [`crate::Store`] has besides the writer thread: the sync thread (it only checkpoints, on a connection of its own, so `wal_autocheckpoint`
//! is 0 and no commit waits for the disk's flush), the read lane (it only reads) and the pressure that the disk
//! knows. The caller stays the file's only writer.
//!
//! **The hook.** A store thread learns two things as events: a write committed, and a checkpoint ran. A caller that
//! owns its connection tells urdr the first with [`Owned::committed`] after each commit; the second reaches it as a
//! report of the sync thread, which [`Owned::committed`] takes in. The pressure that follows is read with
//! [`Owned::reading`], and it goes to the disk's one state ([`crate::disk`]) as a store's does. Nothing polls: the
//! reports wait in a channel until the owner's next commit.

use crate::disk::Disks;
use crate::keeper::Keeper;
use crate::pressure::{Gauge, Limits, Reading};
use crate::sync::Syncer;
use crate::thread::{Out, READERS, ReadMsg, Readers, WAL_LIMIT, lane_read, name_of};
use crate::{Connection, Error, Mode, Result, StoreSpec, open_store};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use tokio::sync::watch;

/// The answer of [`Owned::cut_log`].
pub type Cut = tokio::sync::oneshot::Receiver<Result<bool>>;

/// What [`open_owned`] keeps for the caller that owns the file: the writer's connection, which it lends
/// ([`Owned::conn`], [`Owned::conn_mut`]), its upkeep and its read lane. The connection lives and ends here, so no
/// caller holds one (store standard, `no-raw-connection`).
pub struct Owned {
    /// The file's one writing connection: dropped first at [`Owned::end`], before the lease.
    conn: Connection,
    keeper: Keeper,
    /// The sync thread's reports of the checkpoints it ran (the frames in the log, the frames copied back).
    reports: std::sync::mpsc::Receiver<(u64, u64)>,
    readers: Readers,
    lane: ReadLane,
    own: watch::Receiver<Reading>,
    checkpoints: Arc<AtomicU64>,
    /// SQLite's WAL hook ran since the last [`Owned::committed`]: a commit left frames.
    dirty: Arc<AtomicBool>,
    /// The file's lease (`<file>.writer`): the caller is its one writer, in this process and in any other.
    lease: crate::lease::Lease,
}

/// The read lane of an owned file: reader threads on read-only connections; cheap to clone.
#[derive(Clone)]
pub struct ReadLane {
    reads: std::sync::mpsc::Sender<ReadMsg>,
    held: Arc<crate::readers::Log>,
}

impl ReadLane {
    /// Run `f` with a read-only connection of the file on a reader thread: a read never waits for the owner's writes or
    /// for a checkpoint, and sees every commit that ended before it was asked.
    #[track_caller]
    pub fn read<R: Send + 'static>(
        &self,
        f: impl FnOnce(&Connection) -> Result<R> + Send + 'static,
    ) -> impl std::future::Future<Output = Result<R>> + Send {
        let at = std::panic::Location::caller();
        async move { lane_read(&self.reads, &self.held, None, at, move |_b, c| f(c)).await }
    }
}

/// Open the file of SPEC (a read-write mode) for a caller that writes it on its own thread: the [`Owned`] file, which
/// lends its connection. The file joins DISKS. The caller is the only writer.
pub fn open_owned(b: &saman::Blocking, spec: StoreSpec, disks: &Disks) -> Result<Owned> {
    if matches!(spec.mode, Mode::ReadOnly { .. }) {
        return Err(Error::ReadOnly);
    }
    // one writer of the file: one in another process refuses this (`Error::Leased`), one of this process is waited for
    let lease = crate::lease::Lease::take(b, &spec.path)?;
    let mut conn = open_store(b, &spec)?;
    // the WAL is checkpointed by the sync thread, never inside a commit and never by the owner (`WAL_SOFT`)
    conn.pragma_update(None, "wal_autocheckpoint", 0)?;
    conn.pragma_update(None, "journal_size_limit", WAL_LIMIT)?;
    // a cell that is overwritten or deleted has zeros in the file, as in the graph's store
    conn.pragma_update(None, "secure_delete", "ON")?;
    // the hook comes after the pragma: `wal_autocheckpoint` registers a hook of its own and this one replaces it
    let log = Arc::new(AtomicU64::new(0));
    let held_log = Arc::clone(&log);
    // a commit since the owner last said so: the hook is the event, so a call of the owner after a job that wrote nothing
    // costs nothing
    let dirty = Arc::new(AtomicBool::new(false));
    let wrote = Arc::clone(&dirty);
    conn.wal_hook(Some(move |_wal: &mut rusqlite::hooks::Wal, frames| {
        held_log.store(u64::try_from(frames).unwrap_or(0), Ordering::Relaxed);
        wrote.store(true, Ordering::Release);
        Ok(())
    }))?;
    let size: i64 = conn.query_row("pragma page_size", [], |r| r.get(0))?;
    let page = u64::try_from(size).unwrap_or(4096);
    let readers = Readers::start(&spec.path, READERS, disks.reads().clone())?;
    let (report_tx, reports) = std::sync::mpsc::channel::<(u64, u64)>();
    let checkpoints = Arc::new(AtomicU64::new(0));
    // the fault drill's hold of these disks' sync threads (test-hooks)
    #[cfg(feature = "test-hooks")]
    let before = disks.held_before(None);
    #[cfg(not(feature = "test-hooks"))]
    let before = None;
    let syncer = Syncer::start(
        &spec.path,
        Limits::standard().wal_hard,
        disks.reads().clone(),
        Arc::clone(&checkpoints),
        before,
        Box::new(move |ran| {
            // the owner's next commit takes the report in; a gone owner needs none
            if let Some(frames) = ran
                && report_tx.send(frames).is_err()
            {
                tracing::debug!("urdr: a checkpoint's report found its owner gone");
            }
        }),
    )?;
    #[cfg(feature = "test-hooks")]
    disks.hold_asks(syncer.asker());
    let name = name_of(&spec.path);
    let folder = spec
        .path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    let member = disks.join(b, folder, &name)?;
    let held = crate::readers::Log::new(name.as_str().into());
    let (watch, own) = watch::channel(Reading::UNSEEN);
    let out = Out {
        member,
        watch,
        name,
        bus: Arc::default(),
        held: Arc::clone(&held),
    };
    let lane = ReadLane {
        reads: readers.tx.clone(),
        held,
    };
    let keeper = Keeper::new(Gauge::new(Limits::standard()), out, page, log, Some(syncer));
    Ok(Owned {
        conn,
        keeper,
        reports,
        readers,
        lane,
        own,
        checkpoints,
        dirty,
        lease,
    })
}

impl Owned {
    /// The file's writing connection, lent for one use.
    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    /// The file's writing connection, lent for one use that needs it mutably (a transaction).
    pub fn conn_mut(&mut self) -> &mut Connection {
        &mut self.conn
    }

    /// The owner calls it after each job it ran (a call after a job that committed nothing finds nothing to do): the
    /// checkpoints that ran since are taken in, the frames the commits left go to the pressure, and a log past the soft
    /// limit asks the sync thread for a checkpoint.
    pub fn committed(&mut self) {
        while let Ok((log, done)) = self.reports.try_recv() {
            self.keeper.checkpointed(log, done);
        }
        if !self.dirty.swap(false, Ordering::AcqRel) {
            return;
        }
        self.keeper.committed(None);
        // asked of the sync thread, which flushes on a connection of its own: nothing here waits
        self.keeper.ask_if_due();
    }

    /// A cut of the log is asked of the sync thread: every page goes back to the file and the log is empty, so a cell that
    /// was overwritten or deleted is in neither. The answer is false when a reader still needs the log. Never waited for
    /// here.
    pub fn cut_log(&mut self) -> Cut {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.keeper.truncate(tx);
        rx
    }

    /// The pressure of the file as the owner's commits and the checkpoints have moved it.
    pub fn reading(&self) -> Reading {
        *self.own.borrow()
    }

    /// How many checkpoints the sync thread has run.
    pub fn checkpoints(&self) -> u64 {
        self.checkpoints.load(Ordering::Relaxed)
    }

    /// The read lane of the file.
    pub fn lane(&self) -> ReadLane {
        self.lane.clone()
    }

    /// The file ends: the writing connection closes first, then the reader threads and the sync thread end with their
    /// connections. Blocking. The file's lease is free once this returns.
    pub fn end(self, b: &saman::Blocking) {
        drop(self.conn);
        drop(self.lane);
        self.readers.end(b);
        self.keeper.end(b);
        drop(self.lease);
    }
}
