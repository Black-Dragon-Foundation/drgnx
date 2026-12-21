//! The store's sync thread, and the one place of `wal_checkpoint` (the scanner rule `no-checkpoint-outside-sync`).
//!
//! A store in WAL mode has its log copied back into the database file by a checkpoint, and that copy waits for the disk.
//! The thread here owns a connection of its own and runs it, so no request, read or commit of the store's owner thread
//! waits for the flush. It reports each checkpoint (the frames the log held, the frames it copied back) to the store's
//! thread, whose pressure measure is that report ([`crate::pressure::Event::Checkpointed`]).

use crate::{Connection, Error, Result};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// What a test holds the sync thread with: it runs before each checkpoint.
pub(crate) type Before = Arc<dyn Fn() + Send + Sync>;

/// Which checkpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// What a reader holds is not waited for: whatever it could not copy stays for the next one.
    Passive,
    /// Copies everything back, waits for readers and writers, and cuts the log to nothing: for the scrub that makes an
    /// excised cell leave the log file.
    Truncate,
}

/// What a checkpoint did: the row `wal_checkpoint` answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Report {
    /// A reader or a writer kept it from finishing.
    pub busy: bool,
    /// The frames in the log (`-1` outside WAL mode).
    pub log: i64,
    /// The frames copied back to the database file (`-1` outside WAL mode).
    pub done: i64,
}

/// The checkpoint of KIND on CONN. The one place that names it: every other file asks the store's sync thread.
pub(crate) fn checkpoint(conn: &Connection, kind: Kind) -> rusqlite::Result<Report> {
    let sql = match kind {
        Kind::Passive => "pragma wal_checkpoint(passive)",
        Kind::Truncate => "pragma wal_checkpoint(truncate)",
    };
    conn.query_row(sql, [], |r| {
        Ok(Report {
            busy: r.get::<_, i64>(0)? != 0,
            log: r.get(1)?,
            done: r.get(2)?,
        })
    })
}

/// What the sync thread is asked.
enum Msg {
    /// A `PASSIVE` checkpoint (the trigger of the pending frames).
    Passive,
    /// A `TRUNCATE` checkpoint, whose answer (whether the log was cut to nothing) goes to the sender.
    Truncate(tokio::sync::oneshot::Sender<Result<bool>>),
}

/// A checkpoint asked of the sync thread on TX, unless one is asked and not run yet (PENDING): never waited for.
fn ask(pending: &AtomicBool, tx: &std::sync::mpsc::Sender<Msg>) {
    if !pending.swap(true, Ordering::AcqRel) {
        saman::delivered(tx.send(Msg::Passive), "urdr sync ask");
    }
}

/// The store's sync thread: it owns a connection of its own and runs the WAL's checkpoint, the one flush of a store in
/// WAL mode with `synchronous=NORMAL`.
pub(crate) struct Syncer {
    tx: std::sync::mpsc::Sender<Msg>,
    /// A checkpoint is asked and not run yet: a second ask changes nothing.
    pending: Arc<AtomicBool>,
    thread: std::thread::JoinHandle<()>,
    /// The fault drill's way to ask this thread for a checkpoint now (test-hooks; the drill's hold keeps it weakly, and
    /// [`Syncer::end`] drops it before the join, so it never keeps the thread's channel open).
    #[cfg(feature = "test-hooks")]
    asker: crate::disk::hold::Asker,
}

impl Syncer {
    /// The thread on PATH; COUNTED is how many checkpoints it has run; BEFORE runs ahead of each one. REPORT is told, after
    /// each checkpoint and before it is counted, how many frames the log held and how many the checkpoint copied back.
    pub(crate) fn start(
        path: &std::path::Path,
        counted: Arc<AtomicU64>,
        before: Option<Before>,
        report: Box<dyn Fn(u64, u64) + Send>,
    ) -> Result<Syncer> {
        let conn = crate::open::open_maintenance(path)?;
        let (tx, rx) = std::sync::mpsc::channel::<Msg>();
        let pending = Arc::new(AtomicBool::new(false));
        let asked = pending.clone();
        let thread = saman::spawn_thread("urdr-sync", move |b| {
            crate::thread::mark_own_thread();
            while let Ok(msg) = saman::recv(b, &rx) {
                if let Some(before) = &before {
                    before();
                }
                // PASSIVE: a reader that holds the WAL never makes it wait; what it could not copy stays for the next one.
                // TRUNCATE (asked): everything back, the log cut to nothing. The log's frames are -1 outside WAL mode.
                let (kind, reply) = match msg {
                    Msg::Passive => (Kind::Passive, None),
                    Msg::Truncate(reply) => (Kind::Truncate, Some(reply)),
                };
                let ran = checkpoint(&conn, kind);
                match &ran {
                    Ok(Report { log, done, .. }) => {
                        if let (Ok(log), Ok(done)) = (u64::try_from(*log), u64::try_from(*done)) {
                            report(log, done);
                        }
                    }
                    Err(e) => tracing::debug!(error = %e, "urdr: a checkpoint did not run"),
                }
                // counted before the answer: an asker that has its answer sees its checkpoint in the count
                counted.fetch_add(1, Ordering::Relaxed);
                if let Some(reply) = reply {
                    let answer = ran.map(|r| !r.busy).map_err(Error::from);
                    saman::delivered(reply.send(answer), "urdr truncate reply");
                }
                if kind == Kind::Passive {
                    asked.store(false, Ordering::Release);
                }
            }
            drop(conn);
        })
        .map_err(|e| Error::Io(std::io::Error::other(e.to_string())))?;
        #[cfg(feature = "test-hooks")]
        let asker: crate::disk::hold::Asker = {
            let (tx, pending) = (tx.clone(), Arc::clone(&pending));
            Arc::new(move || ask(&pending, &tx))
        };
        Ok(Syncer {
            tx,
            pending,
            thread,
            #[cfg(feature = "test-hooks")]
            asker,
        })
    }

    /// A checkpoint is due: asked of the sync thread, never waited for.
    pub(crate) fn ask(&self) {
        ask(&self.pending, &self.tx);
    }

    /// A `TRUNCATE` checkpoint: the thread answers REPLY when it has run (a gone thread drops it: the asker hears
    /// that the store closed).
    pub(crate) fn truncate(&self, reply: tokio::sync::oneshot::Sender<Result<bool>>) {
        saman::delivered(self.tx.send(Msg::Truncate(reply)), "urdr truncate ask");
    }

    /// The fault drill's way to ask this thread for a checkpoint (test-hooks).
    #[cfg(feature = "test-hooks")]
    pub(crate) fn asker(&self) -> &crate::disk::hold::Asker {
        &self.asker
    }

    /// The thread ends after the checkpoint it runs, and its connection closes.
    pub(crate) fn end(self, b: &saman::Blocking) {
        let Syncer {
            tx,
            thread,
            #[cfg(feature = "test-hooks")]
            asker,
            ..
        } = self;
        #[cfg(feature = "test-hooks")]
        drop(asker);
        drop(tx);
        if saman::join(b, thread).is_err() {
            tracing::warn!("a urdr sync thread panicked");
        }
    }
}
