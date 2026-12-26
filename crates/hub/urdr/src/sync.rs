//! The store's sync thread, and the one place of `wal_checkpoint` (the scanner rule `no-checkpoint-outside-sync`).
//!
//! A store in WAL mode has its log copied back into the database file by a checkpoint, and that copy waits for the disk.
//! The thread here owns a connection of its own and runs it, so no request, read or commit of the store's owner thread
//! waits for the flush. It reports each checkpoint (the frames the log held, the frames it copied back) to the store's
//! thread, whose pressure measure is that report ([`crate::pressure::Event::Checkpointed`]).
//!
//! A `PASSIVE` checkpoint copies what there is, and SQLite begins the log again only when a write finds all of it copied
//! and no question on an older state. In a long run of writes that moment does not come, and the log grew without an end. So a
//! log at its limit is **cut**, and the store takes no background work until the cut has ended. When one is due, and when it
//! is tried again, is the state of [`crate::cuts`].
//!
//! The last step of a cut holds the store's writes, so it waits only a moment ([`CUT_HOLD`]). When a question holds the log
//! for longer, the cut is tried again as soon as the reads that ran have ended ([`crate::running`]). After the first tries it
//! holds no write while a question is on an older state ([`cut`]).

use crate::cuts::{After, Cuts, Tried};
use crate::{Connection, Error, Result};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

/// Where the sync thread is when it calls a test's hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum At {
    /// Before a checkpoint.
    Checkpoint,
    /// In a cut, before its last step, which holds the store's writes until [`At::Ran`].
    Holds,
    /// A checkpoint that can cut the log ran, and nothing of its result is noted.
    Ran,
    /// Its result is noted, and the store is not told.
    Noted,
}

/// What a test holds the sync thread with.
pub(crate) type Before = Arc<dyn Fn(At) + Send + Sync>;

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
    /// The log is at its limit: everything copied back, then the log cut to nothing. When that fails, [`Cuts`] says whether
    /// it is tried again at the end of the reads that run.
    Cut,
}

/// How many `PASSIVE` checkpoints a cut runs at most, until one leaves nothing to copy: each copies what was committed while
/// the one before ran.
const CUT_COPIES: usize = 3;

/// What the store is told of a checkpoint: the frames that the log held, and how many of them it copied back; none when it
/// did not run (its thread is told all the same: work can wait for its end).
pub(crate) type Ran = Option<(u64, u64)>;

/// How long the last step of a cut waits for the reads that hold the log, with the store's writes held: long enough for the
/// questions that overlap in usual work, and with the flush well under the 250 ms that a control call may take. SQLite
/// gives no event for the end of its locks; a read that runs longer is waited for by its own event ([`crate::running`]).
const CUT_HOLD: Duration = Duration::from_millis(50);

/// [`CUT_HOLD`] for a later try of the same cut. There can be one at the end of each question, so together they must leave
/// the time to the writes.
const CUT_GLANCE: Duration = Duration::from_millis(5);

/// How many bytes the copies may leave for the last step of a cut, which copies and flushes them with the writes held: some
/// milliseconds on a usual SSD.
const CUT_LEFT: i64 = 1 << 20;

/// The cuts of one log that failed since it was last cut, because the questions of this process left no gap: the hub's log
/// says how often that happens in real use, and how large the log became.
#[derive(Default)]
struct NoGap {
    failed: u32,
    largest: u64,
}

impl NoGap {
    /// A try on the file WAL of SIZE bytes ended with AFTER; CUT says that the log is cut.
    fn note(&mut self, wal: &std::path::Path, size: u64, after: After, cut: bool) {
        // given up, and still tried at the end of the reads: no reader outside and no error
        let failed_now = after.gave_up && after.again;
        self.failed = self.failed.saturating_add(failed_now.into());
        if self.failed == 0 {
            return;
        }
        self.largest = self.largest.max(size);
        // at 1, 2, 4, 8 … cuts, so that a long run says little
        if cut || (failed_now && self.failed.is_power_of_two()) {
            tracing::info!(
                file = %wal.display(),
                failed = self.failed,
                largest = self.largest,
                cut,
                "urdr: cuts of the log failed because questions left no gap"
            );
        }
        if cut {
            *self = NoGap::default();
        }
    }
}

/// The database file of CONN on the disk, with the store's writes going on. A `PASSIVE` checkpoint flushes it only when no
/// commit came during its copy; without this, a store with steady writes leaves the whole flush (300 ms for 64 MiB on a
/// usual SSD) to the last step of a cut, which holds the writes.
///
/// It uses SQLite's own handle of the file. A second open of the file is no way: its close drops the locks that this
/// process holds on it.
pub(crate) fn flush(conn: &Connection) -> rusqlite::Result<()> {
    use rusqlite::ffi;
    let mut file: *mut ffi::sqlite3_file = std::ptr::null_mut();
    // SAFETY: `conn` is open for the whole call, and only this thread uses it (a `Connection` is not `Sync`), so no other
    // statement runs on it. SQLite writes the handle of the main database's file into `file`; the handle belongs to the
    // connection and lives as long as it. A null handle, or one without methods (a file that is not open), is an error and
    // is not called. `xSync` gets its own handle and a flag of its documented set.
    let rc = unsafe {
        let asked = ffi::sqlite3_file_control(
            conn.handle(),
            c"main".as_ptr(),
            ffi::SQLITE_FCNTL_FILE_POINTER,
            std::ptr::from_mut(&mut file).cast(),
        );
        let sync = file
            .as_ref()
            .and_then(|f| f.pMethods.as_ref())
            .and_then(|m| m.xSync);
        match sync {
            _ if asked != ffi::SQLITE_OK => asked,
            Some(sync) => sync(file, ffi::SQLITE_SYNC_NORMAL),
            None => ffi::SQLITE_MISUSE,
        }
    };
    if rc == ffi::SQLITE_OK {
        Ok(())
    } else {
        Err(rusqlite::Error::SqliteFailure(ffi::Error::new(rc), None))
    }
}

/// The log cut to nothing on CONN, if no read holds it for long (the report says whether it is). `PASSIVE` checkpoints do the
/// long part first, and the database file is flushed, with the store's writes going on. Then `TRUNCATE` holds the writes, so
/// no commit comes: it copies and flushes the small rest, and waits at most [`CUT_HOLD`] for the reads that began before all
/// was copied. A read that begins after that uses the database file alone and holds nothing, so questions shorter than that
/// wait do not stop a cut.
///
/// When the copies leave more than [`CUT_LEFT`], a read is on an older state, and the try ends there. That read could end
/// while the last step waits for it, and the step would then copy and flush all that is left with the writes held.
///
/// A LATER try, one for which no background work waits, comes at the end of each question that held the log. So it must cost
/// the writes almost nothing: it ends when its copies leave anything, and its last step waits only [`CUT_GLANCE`]. READS
/// says whether work of this process ran in that step.
fn cut(
    conn: &Connection,
    later: bool,
    reads: &crate::running::Reads,
    hold: &dyn Fn(At),
) -> rusqlite::Result<Tried> {
    let page: i64 = conn.query_row("pragma page_size", [], |r| r.get(0))?;
    let most = if later { 0 } else { CUT_LEFT };
    let mut copied = checkpoint(conn, Kind::Passive)?;
    for _ in 1..CUT_COPIES {
        if copied.done == copied.log {
            break;
        }
        copied = checkpoint(conn, Kind::Passive)?;
    }
    if (copied.log - copied.done) * page > most {
        return Ok(Tried {
            report: copied,
            ours: true,
        });
    }
    // last, so that what the copies wrote is on the disk before the writes are held; an error ends the cut
    flush(conn)?;
    conn.busy_timeout(if later { CUT_GLANCE } else { CUT_HOLD })?;
    let quiet = reads.none_since();
    hold(At::Holds);
    let ran = checkpoint(conn, Kind::Truncate);
    conn.busy_timeout(crate::open::BUSY)?;
    Ok(Tried {
        report: ran?,
        ours: quiet.is_none() || reads.none_since() != quiet,
    })
}

/// A checkpoint asked of the sync thread on TX, unless one is asked and not run yet (PENDING): never waited for.
fn ask(pending: &AtomicBool, tx: &std::sync::mpsc::Sender<Msg>) {
    if !pending.swap(true, Ordering::AcqRel) {
        saman::delivered(tx.send(Msg::Passive), "urdr sync ask");
    }
}

/// A cut asked of the sync thread on TX when one BEGINS, by the answer of [`Cuts`]. Never waited for.
fn ask_cut(begins: bool, tx: &std::sync::mpsc::Sender<Msg>) {
    if begins {
        saman::delivered(tx.send(Msg::Cut), "urdr cut ask");
    }
}

/// The store's sync thread: it owns a connection of its own and runs the WAL's checkpoint, the one flush of a store in
/// WAL mode with `synchronous=NORMAL`.
pub(crate) struct Syncer {
    tx: Arc<std::sync::mpsc::Sender<Msg>>,
    /// A checkpoint is asked and not run yet: a second ask changes nothing.
    pending: Arc<AtomicBool>,
    /// Whether the log is to be cut, and how far its cut is.
    cuts: Arc<Cuts>,
    thread: std::thread::JoinHandle<()>,
    /// The fault drill's way to ask this thread for a checkpoint now (test-hooks; the drill's hold keeps it weakly, and
    /// [`Syncer::end`] drops it before the join, so it never keeps the thread's channel open).
    #[cfg(feature = "test-hooks")]
    asker: crate::disk::hold::Asker,
}

impl Syncer {
    /// The thread on PATH; COUNTED is how many checkpoints it has run; BEFORE runs ahead of each one. REPORT is told, after
    /// each checkpoint and before it is counted, how many frames the log held and how many the checkpoint copied back. A log
    /// that is at LIMIT bytes already (a program before this one left it) is cut at once. READS records the reads that can
    /// hold the log.
    pub(crate) fn start(
        path: &std::path::Path,
        limit: u64,
        reads: crate::running::Reads,
        counted: Arc<AtomicU64>,
        before: Option<Before>,
        report: Box<dyn Fn(Ran) + Send>,
    ) -> Result<Syncer> {
        let conn = crate::open::open_maintenance(path)?;
        let (tx, rx) = std::sync::mpsc::channel::<Msg>();
        let tx = Arc::new(tx);
        let pending = Arc::new(AtomicBool::new(false));
        let asked = pending.clone();
        let cuts = Arc::new(Cuts::new(limit));
        let state = cuts.clone();
        // weak: the thread ends when its owner drops the sender, also while a cut waits
        let again = Arc::downgrade(&tx);
        let mut wal = path.as_os_str().to_owned();
        wal.push("-wal");
        let thread = saman::spawn_thread("urdr-sync", move |b| {
            crate::thread::mark_own_thread();
            let size = || eitri::fs::metadata(b, &wal).map_or(0, |m| m.len());
            // the log as it is now asks for a cut, as a commit does
            let look = || {
                if let Some(tx) = again.upgrade() {
                    ask_cut(state.ask(size()), &tx);
                }
            };
            look();
            // the asked cuts, one after the other, that did not cut the log
            let mut failed = 0_u32;
            let mut no_gap = NoGap::default();
            let hold = |at: At| {
                if let Some(before) = &before {
                    before(at);
                }
            };
            while let Ok(msg) = saman::recv(b, &rx) {
                hold(At::Checkpoint);
                // PASSIVE: a reader that holds the WAL never makes it wait; what it could not copy stays for the next one.
                // TRUNCATE (asked): everything back, the log cut to nothing. The log's frames are -1 outside WAL mode.
                let passive = matches!(msg, Msg::Passive);
                let (ran, reply) = match msg {
                    Msg::Passive => (checkpoint(&conn, Kind::Passive), None),
                    Msg::Truncate(reply) => {
                        let ran = checkpoint(&conn, Kind::Truncate);
                        hold(At::Ran);
                        if ran.as_ref().is_ok_and(|r| r.log == 0) {
                            state.emptied();
                            look();
                        }
                        (ran, Some(reply))
                    }
                    Msg::Cut => {
                        let before = size();
                        let later = !state.holds();
                        let tried = cut(&conn, later, &reads, &hold);
                        hold(At::Ran);
                        // before the report: the store that it wakes finds the cut ended
                        let after = state.after(before, tried.as_ref().ok());
                        let ran = tried.map(|t| t.report);
                        let is_cut = ran.as_ref().is_ok_and(|r| r.log == 0);
                        no_gap.note(wal.as_ref(), before, after, is_cut);
                        if after.gave_up {
                            failed = failed.saturating_add(1);
                            if failed == 2 {
                                tracing::warn!(
                                    file = %wal.display(),
                                    bytes = size(),
                                    error = ran.as_ref().err().map(tracing::field::display),
                                    "urdr: the log was not cut two times: another program reads the store, a question \
                                     runs for long, or the disk gave an error; the log grows until that ends"
                                );
                            }
                        } else if is_cut {
                            failed = 0;
                        }
                        if after.again {
                            let again = again.clone();
                            reads.after_these(Box::new(move || {
                                if let Some(tx) = again.upgrade() {
                                    saman::delivered(tx.send(Msg::Cut), "urdr cut again");
                                }
                            }));
                        } else {
                            // a commit that came during the cut was refused, and it can be the last one
                            look();
                        }
                        (ran, None)
                    }
                };
                hold(At::Noted);
                report(match &ran {
                    Ok(Report { log, done, .. }) => {
                        u64::try_from(*log).ok().zip(u64::try_from(*done).ok())
                    }
                    Err(e) => {
                        tracing::debug!(error = %e, "urdr: a checkpoint did not run");
                        None
                    }
                });
                // counted before the answer: an asker that has its answer sees its checkpoint in the count
                counted.fetch_add(1, Ordering::Relaxed);
                if let Some(reply) = reply {
                    let answer = ran.map(|r| !r.busy).map_err(Error::from);
                    saman::delivered(reply.send(answer), "urdr truncate reply");
                }
                if passive {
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
            cuts,
            thread,
            #[cfg(feature = "test-hooks")]
            asker,
        })
    }

    /// A commit left a log of SIZE bytes, whose limit is LIMIT: a cut is asked when it is due. Never waited for here.
    pub(crate) fn committed(&self, size: u64, limit: u64) {
        ask_cut(self.cuts.committed(size, limit), &self.tx);
    }

    /// Whether the background work waits for a cut.
    pub(crate) fn is_cutting(&self) -> bool {
        self.cuts.holds()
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

#[cfg(test)]
mod tests {
    use super::{Kind, checkpoint, cut, flush};
    use crate::Connection;
    use crate::running::Reads;

    /// The flush on SQLite's own handle, with commits going on at another connection: it answers, the other
    /// connection goes on, and the file opens again whole, with all rows.
    #[test]
    fn the_file_is_flushed_while_another_connection_writes() {
        const ROWS: i64 = 300;
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("flush.db");
            eitri::create_new(b, &path, 0o600).unwrap();
            let writer = crate::open::open_maintenance(&path).unwrap();
            writer
                .execute_batch("pragma journal_mode=wal; create table t(x blob)")
                .unwrap();
            let conn = crate::open::open_maintenance(&path).unwrap();
            let (began, begun) = std::sync::mpsc::channel::<()>();
            let work = saman::spawn_thread("urdr-test-writes", move |_b| {
                for i in 0..ROWS {
                    writer
                        .execute("insert into t values (randomblob(9000))", [])
                        .unwrap();
                    if i == 0 {
                        saman::delivered(began.send(()), "the first row");
                    }
                }
            })
            .unwrap();
            saman::recv(b, &begun).unwrap();
            let mut flushes = 0;
            while flushes < 3 || !work.is_finished() {
                checkpoint(&conn, Kind::Passive).unwrap();
                flush(&conn).unwrap();
                flushes += 1;
            }
            saman::join(b, work).unwrap();
            assert_eq!(checkpoint(&conn, Kind::Truncate).unwrap().log, 0);
            drop(conn);
            let again = crate::open::open_maintenance(&path).unwrap();
            let whole: String = again
                .query_row("pragma quick_check", [], |r| r.get(0))
                .unwrap();
            assert_eq!(whole, "ok");
            let rows: i64 = again
                .query_row("select count(*) from t", [], |r| r.get(0))
                .unwrap();
            assert_eq!(rows, ROWS);
        })
        .unwrap();
    }

    /// A database with no file has no handle to flush: an error, never a call through a null pointer and never a success.
    #[test]
    fn a_database_without_a_file_is_an_error() {
        let conn = Connection::open_in_memory().unwrap();
        assert!(flush(&conn).is_err());
        assert!(
            cut(&conn, false, &Reads::default(), &|_| {}).is_err(),
            "a cut flushes, and its error ends it"
        );
    }

    /// Catches: a cut whose copies had left something held the writes only when nothing was left. With commits that follow
    /// each other that moment does not come. Here an old read keeps the copies from their end, and the cut must have waited
    /// for it: only the last step answers "busy".
    #[test]
    fn a_cut_takes_the_last_step_also_when_the_copies_left_something() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("cut.db");
            eitri::create_new(b, &path, 0o600).unwrap();
            let writer = crate::open::open_maintenance(&path).unwrap();
            writer
                .execute_batch("pragma journal_mode=wal; create table t(x blob)")
                .unwrap();
            let reader = crate::open_readonly(&path).unwrap();
            let old = reader.unchecked_transaction().unwrap();
            old.query_row("select count(*) from t", [], |r| r.get::<_, i64>(0))
                .unwrap();
            writer
                .execute("insert into t values (randomblob(9000))", [])
                .unwrap();
            let conn = crate::open::open_maintenance(&path).unwrap();
            let left = checkpoint(&conn, Kind::Passive).unwrap();
            assert!(left.done < left.log && !left.busy, "{left:?}");
            let reads = Reads::default();
            assert!(cut(&conn, false, &reads, &|_| {}).unwrap().report.busy);
            // a later try does not take it: its report is the copy's
            assert!(!cut(&conn, true, &reads, &|_| {}).unwrap().report.busy);
            drop(old);
            assert_eq!(cut(&conn, true, &reads, &|_| {}).unwrap().report.log, 0);
        })
        .unwrap();
    }
}
