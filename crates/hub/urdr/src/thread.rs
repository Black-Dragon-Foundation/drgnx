//! The store thread: it owns the connection and runs closures sent over a bounded channel (design 5.2).

use crate::{Connection, Error, Mode, Result, Stopper, StoreSpec, open_store};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use stund::Instant;
use tokio::sync::{mpsc, oneshot};

const QUEUE: usize = 256;

/// How many background requests wait for the thread at most, the one that runs not counted: a background caller that
/// finds the room taken waits for it (its own backpressure), an interactive caller never does.
const BACKGROUND: usize = 32;

/// The WAL size (bytes) from which the thread checkpoints it between two requests (about 1000 pages: SQLite's own
/// automatic threshold, which runs inside the commit that crosses it and so makes that commit, and every request behind it,
/// wait for the disk).
const WAL_SOFT: u64 = 4 << 20;

/// `journal_size_limit`: the WAL a checkpoint resets is cut back to this size.
const WAL_LIMIT: i64 = 64 << 20;

/// Whose request it is. The thread takes every waiting interactive request before a background one: a request of the
/// editor, a query or the control plane waits for the one request that runs, never for the work behind it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lane {
    /// What a user waits for (the default of every handle).
    Interactive,
    /// What tier 1, tier 2 and the sweeps write: it yields to the interactive lane ([`Handle::background`]).
    Background,
}

/// What a [`Handle::write_then`] runs after the transaction: the committed value, or none.
type Then<R> = Box<dyn FnOnce(Option<&R>) + Send>;

/// A request's closure: it runs on the store thread with the connection and the thread's beat (for a `COMMIT`).
type Run = Box<dyn FnOnce(&Connection, &saman::beat::Beat) + Send>;

enum Job {
    /// A request: where it was asked from (the `read` or `write` call's place), its lane, whether it writes, and what to
    /// run.
    Run(&'static std::panic::Location<'static>, Lane, bool, Run),
    Stop,
}

/// The requests the thread has taken from its channel and not run: one queue for each lane.
#[derive(Default)]
struct Waiting {
    interactive: std::collections::VecDeque<(&'static std::panic::Location<'static>, bool, Run)>,
    background: std::collections::VecDeque<(&'static std::panic::Location<'static>, bool, Run)>,
    /// The stop was taken: nothing more is read, what waits runs, then the thread ends.
    stopping: bool,
}

impl Waiting {
    fn take(&mut self, job: Job) {
        match job {
            Job::Run(at, Lane::Interactive, write, run) => {
                self.interactive.push_back((at, write, run));
            }
            Job::Run(at, Lane::Background, write, run) => {
                self.background.push_back((at, write, run));
            }
            Job::Stop => self.stopping = true,
        }
    }

    fn is_empty(&self) -> bool {
        self.interactive.is_empty() && self.background.is_empty()
    }
}

/// The WAL file of the store at PATH: its size in bytes (none: no WAL).
fn wal_bytes(path: &std::path::Path) -> u64 {
    let mut name = path.as_os_str().to_owned();
    name.push("-wal");
    std::fs::metadata(std::path::PathBuf::from(name)).map_or(0, |m| m.len())
}

/// The checkpoint of the WAL, between two requests of the thread (the beat says `maintain`): PASSIVE, so a reader that
/// holds the WAL never makes it wait; what it could not copy stays for the next one.
fn checkpoint(conn: &Connection, beat: &saman::beat::Beat) {
    beat.slow(MAINTAIN);
    if let Err(e) = conn.execute_batch("pragma wal_checkpoint(passive)") {
        tracing::debug!(error = %e, "urdr: a checkpoint did not run");
    }
    beat.busy(0);
}

/// What the store thread runs now: where its request came from and since when.
type Running = Arc<Mutex<Option<(&'static std::panic::Location<'static>, Instant)>>>;

/// Owns the store thread. `shutdown` (or drop) stops it; pending requests fail with `Error::Closed`.
pub struct Store {
    tx: mpsc::Sender<Job>,
    thread: Option<std::thread::JoinHandle<()>>,
    /// Set by the thread as it ends (what [`Stopper::ended`] reads).
    ended: Arc<AtomicBool>,
    /// The thread's heartbeat (see [`Store::beat`]).
    beat: Arc<saman::beat::Beat>,
}

/// A thread's beat named NAME: not critical (the thread does not know its place in the hub). The owner that opened the
/// store and knows its stall stops the hub's work says so: `store.beat().set_critical(true)`.
pub(crate) fn beat_of(name: &'static str) -> Arc<saman::beat::Beat> {
    saman::beat::Beat::new(name, &["request", "commit", "maintain"], BUDGET, false)
}

/// The label of a `COMMIT` in the beat (see [`beat_of`]).
pub(crate) const COMMIT: usize = 1;

/// The label of the writer's maintenance (`VACUUM`, the checkpoint) in the beat (see [`beat_of`]).
pub(crate) const MAINTAIN: usize = 2;

/// `COMMIT` on CONN, the beat saying so: a commit takes as long as the disk takes (the fsync), so it is no stall
/// (`State::Slow`: the control plane reports its age). The request goes on as `Busy` after it.
pub(crate) fn commit(
    conn: &Connection,
    beat: &saman::beat::Beat,
) -> std::result::Result<(), crate::SqliteError> {
    beat.slow(COMMIT);
    let ended = conn.execute_batch("COMMIT");
    beat.busy(0);
    ended
}

/// How long a store's request may run before the watchdog counts the thread as stalled.
const BUDGET: Duration = Duration::from_secs(5);

/// A cheap, cloneable way to send closures to the store thread.
#[derive(Clone)]
pub struct Handle {
    tx: mpsc::Sender<Job>,
    writable: bool,
    running: Running,
    /// The lane of this handle's requests.
    lane: Lane,
    /// The room of the background lane: a background request holds one permit until it has run.
    room: Arc<tokio::sync::Semaphore>,
    /// How many checkpoints the thread has run (a fact for `doctor`).
    checkpoints: Arc<std::sync::atomic::AtomicU64>,
}

impl Store {
    /// Open the file (migrating a read-write one) on the caller, then move the connection to its own thread.
    pub fn spawn(b: &saman::Blocking, spec: StoreSpec) -> Result<(Store, Handle)> {
        let writable = !matches!(spec.mode, Mode::ReadOnly);
        let conn = open_store(b, &spec)?;
        if writable {
            // the WAL is checkpointed by this thread between two requests, never inside a commit (`WAL_SOFT`)
            conn.pragma_update(None, "wal_autocheckpoint", 0)?;
            conn.pragma_update(None, "journal_size_limit", WAL_LIMIT)?;
        }
        let (tx, mut rx) = mpsc::channel::<Job>(QUEUE);
        let running: Running = Arc::default();
        let seen = running.clone();
        let ended = Arc::new(AtomicBool::new(false));
        let done = ended.clone();
        let beat = beat_of(spec.schema.map_or("urdr-store", |s| s.file));
        let mine = beat.clone();
        let checkpoints = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let counted = checkpoints.clone();
        let path = spec.path.clone();
        let thread = saman::spawn_thread("urdr", move |_b| {
            // a panic of a request reads as `Dead`, a quiet end as `Idle`
            let _alive = mine.guard();
            let mut waiting = Waiting::default();
            // a write left the WAL past `WAL_SOFT`: a checkpoint is due (an event of a request, never a timer)
            let mut due = false;
            loop {
                // what has come is taken in, so that the next request is chosen by lane
                while !waiting.stopping {
                    match rx.try_recv() {
                        Ok(job) => waiting.take(job),
                        Err(mpsc::error::TryRecvError::Empty) => break,
                        Err(mpsc::error::TryRecvError::Disconnected) => {
                            waiting.stopping = true;
                        }
                    }
                }
                let next = waiting.interactive.pop_front();
                let next = match next {
                    Some(job) => Some(job),
                    None if due => {
                        due = false;
                        counted.fetch_add(1, Ordering::Relaxed);
                        checkpoint(&conn, &mine);
                        continue;
                    }
                    None => waiting.background.pop_front(),
                };
                let Some((at, write, job)) = next else {
                    if waiting.stopping {
                        break;
                    }
                    match rx.blocking_recv() {
                        Some(job) => waiting.take(job),
                        None => waiting.stopping = true,
                    }
                    continue;
                };
                *saman::lock(&seen) = Some((at, Instant::now()));
                mine.busy(0);
                job(&conn, &mine);
                mine.idle();
                *saman::lock(&seen) = None;
                if write && wal_bytes(&path) > u64::MAX {
                    due = true;
                }
            }
            debug_assert!(waiting.is_empty());
            // the connection closes with this thread; the stop is seen only after that
            drop(conn);
            done.store(true, Ordering::Release);
        })
        .map_err(|e| Error::Io(std::io::Error::other(e.to_string())))?;
        let handle = Handle {
            tx: tx.clone(),
            writable,
            running,
            lane: Lane::Interactive,
            room: Arc::new(tokio::sync::Semaphore::new(BACKGROUND)),
            checkpoints,
        };
        Ok((
            Store {
                tx,
                thread: Some(thread),
                ended,
                beat,
            },
            handle,
        ))
    }

    /// The thread's heartbeat: `Busy` with label `request` while a request runs, `Idle` between them, `Dead` when the
    /// thread panics. The hub's control thread reads it (`saman::beat`).
    pub fn beat(&self) -> Arc<saman::beat::Beat> {
        self.beat.clone()
    }

    /// A handle that asks the thread to stop, and says when it has, with no runtime ([`Stopper`]): the hub's forced end.
    pub fn stopper(&self) -> Stopper {
        let tx = self.tx.clone();
        Stopper::new(
            move || {
                // a full queue refuses: the caller asks again once the thread has taken some
                if tx.try_send(Job::Stop).is_err() {
                    tracing::debug!("the urdr store's queue is full: the stop is asked again");
                }
            },
            self.ended.clone(),
        )
    }

    /// Stop the thread and wait for it, which closes the connection. Blocking: not for an async worker.
    pub fn shutdown(mut self) {
        saman::delivered(self.tx.blocking_send(Job::Stop), "urdr store stop");
        if let Some(t) = self.thread.take()
            && t.join().is_err()
        {
            tracing::warn!("the urdr store thread panicked outside a request");
        }
    }
}

impl Drop for Store {
    /// Asks the thread to stop. Off a runtime thread it also waits for the thread, so a store opened on the same file
    /// after the drop never meets the old thread's last request and its close; on a runtime thread it cannot wait (it
    /// would hold a worker), so such a caller uses [`Store::shutdown`] on a blocking class when it opens the file again.
    /// It waits only when the stop was queued: a full queue refuses it, and the thread then ends with its last handle.
    fn drop(&mut self) {
        let Some(thread) = self.thread.take() else {
            return;
        };
        let queued = self.tx.try_send(Job::Stop).is_ok();
        if queued && tokio::runtime::Handle::try_current().is_err() {
            if thread.join().is_err() {
                tracing::warn!("the urdr store thread panicked outside a request");
            }
        } else if !queued {
            tracing::debug!("the urdr store's queue is full: its thread ends with its last handle");
        }
    }
}

impl Handle {
    /// This handle's requests on the background lane: the thread runs every waiting interactive request first, and at most
    /// `BACKGROUND` background requests wait; a caller that finds the room taken waits for it. For the producers of the
    /// store (tier 1, tier 2, the sweeps): never for a request someone waits on.
    pub fn background(&self) -> Handle {
        Handle {
            lane: Lane::Interactive,
            ..self.clone()
        }
    }

    /// How many checkpoints the thread has run between two requests.
    pub fn checkpoints(&self) -> u64 {
        self.checkpoints.load(Ordering::Relaxed)
    }

    /// How many requests wait on the channel now (the one running is not counted).
    pub fn queued(&self) -> usize {
        self.tx.max_capacity() - self.tx.capacity()
    }

    /// What the store thread runs now: the place its request was asked from (`file:line`) and for how long; none when it
    /// is idle.  For a hub that says what holds its store.
    pub fn running(&self) -> Option<(String, Duration)> {
        let r = saman::lock(&self.running);
        r.map(|(at, since)| (format!("{}:{}", at.file(), at.line()), since.elapsed()))
    }

    /// Run `f` on the store thread with the connection.
    #[track_caller]
    pub fn read<R: Send + 'static>(
        &self,
        f: impl FnOnce(&Connection) -> Result<R> + Send + 'static,
    ) -> impl std::future::Future<Output = Result<R>> + Send {
        let at = std::panic::Location::caller();
        self.submit(at, f, false, None)
    }

    /// Run `f` on the store thread inside `BEGIN IMMEDIATE`; committed on `Ok`, rolled back on `Err` or panic.
    #[track_caller]
    pub fn write<R: Send + 'static>(
        &self,
        f: impl FnOnce(&Connection) -> Result<R> + Send + 'static,
    ) -> impl std::future::Future<Output = Result<R>> + Send {
        let at = std::panic::Location::caller();
        let writable = self.writable;
        async move {
            if !writable {
                return Err(Error::ReadOnly);
            }
            self.submit(at, f, true, None).await
        }
    }

    /// [`write`](Self::write), then `then` on the store thread, in the same request, once the transaction has ended: with
    /// the value after a commit, with none after a rollback or a panic. The caller's reply follows `then`, so what `then`
    /// publishes is there before the writer's `await` returns, even when that future was dropped.
    #[track_caller]
    pub fn write_then<R: Send + 'static>(
        &self,
        f: impl FnOnce(&Connection) -> Result<R> + Send + 'static,
        then: impl FnOnce(Option<&R>) + Send + 'static,
    ) -> impl std::future::Future<Output = Result<R>> + Send {
        let at = std::panic::Location::caller();
        let writable = self.writable;
        async move {
            if !writable {
                then(None);
                return Err(Error::ReadOnly);
            }
            self.submit(at, f, true, Some(Box::new(then))).await
        }
    }

    async fn submit<R: Send + 'static>(
        &self,
        at: &'static std::panic::Location<'static>,
        f: impl FnOnce(&Connection) -> Result<R> + Send + 'static,
        in_txn: bool,
        then: Option<Then<R>>,
    ) -> Result<R> {
        #[cfg(feature = "test-hooks")]
        let _waiting = crate::wait::begin();
        // a background request holds its room until it has run (or was dropped unrun)
        let room = match self.lane {
            Lane::Interactive => None,
            Lane::Background => Some(
                Arc::clone(&self.room)
                    .acquire_owned()
                    .await
                    .map_err(|_| Error::Closed)?,
            ),
        };
        let (reply, answer) = oneshot::channel();
        let job = Job::Run(
            at,
            self.lane,
            in_txn,
            Box::new(move |conn: &Connection, beat: &saman::beat::Beat| {
                let _room = room;
                let out = catch_unwind(AssertUnwindSafe(|| {
                    if !in_txn {
                        return f(conn);
                    }
                    conn.execute_batch("BEGIN IMMEDIATE")?;
                    match f(conn) {
                        // A failed COMMIT (BUSY, FULL, IOERR, a deferred constraint) may leave the transaction open:
                        // roll it back, or every later BEGIN IMMEDIATE fails and the write lock stays held.
                        Ok(v) => commit(conn, beat).map(|()| v).map_err(|e| {
                            if !conn.is_autocommit() {
                                rollback(conn);
                            }
                            Error::from(e)
                        }),
                        Err(e) => {
                            rollback(conn);
                            Err(e)
                        }
                    }
                }));
                if out.is_err() && in_txn {
                    rollback(conn);
                }
                if let Some(then) = then {
                    let value = match &out {
                        Ok(Ok(v)) => Some(v),
                        _ => None,
                    };
                    if catch_unwind(AssertUnwindSafe(|| then(value))).is_err() {
                        tracing::warn!("a store closure's follow-up panicked");
                    }
                }
                saman::delivered(
                    reply.send(out.unwrap_or(Err(Error::Panicked))),
                    "urdr store reply",
                );
            }),
        );
        self.tx.send(job).await.map_err(|_| Error::Closed)?;
        answer.await.map_err(|_| Error::Closed)?
    }
}

/// ROLLBACK after a failed request; a rollback that itself fails leaves SQLite's own state (no open transaction).
pub(crate) fn rollback(conn: &Connection) {
    if let Err(e) = conn.execute_batch("ROLLBACK") {
        tracing::debug!(error = %e, "urdr: ROLLBACK found nothing to roll back");
    }
}

#[cfg(test)]
mod tests {
    /// The store thread says what it runs now: the place its request was asked from and how long it has run; idle
    /// when nothing runs.
    #[test]
    fn the_thread_says_what_it_runs_and_since_when() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let spec = StoreSpec {
                path: dir.path().join("t.db"),
                mode: Mode::ReadWrite {
                    file_mode: 0o600,
                    synchronous_full: false,
                },
                schema: Some(&TABLE_T),
            };
            let (store, h) = Store::spawn(b, spec).unwrap();
            saman::block_on_current(async {
                assert!(h.running().is_none(), "idle at first");
                let (held, holding) = std::sync::mpsc::channel::<()>();
                let (release, released) = std::sync::mpsc::channel::<()>();
                let h2 = h.clone();
                let job = saman::spawn("urdr-test", async move {
                    h2.read(move |_| {
                        saman::delivered(held.send(()), "test: the job started");
                        released.recv().expect("the test releases the job");
                        Ok(())
                    })
                    .await
                });
                saman::spawn_blocking("urdr-test", move |_b| holding.recv().unwrap())
                    .await
                    .unwrap();
                let (at, age) = h.running().expect("the job runs");
                // the request came from this file (`file!()` is the path `Location` reports, wherever the crate sits)
                assert!(at.starts_with(concat!(file!(), ":")), "{at}");
                assert!(age < std::time::Duration::from_secs(60));
                release.send(()).unwrap();
                job.await.unwrap().unwrap();
                // idle again once it ended (the thread notes it just after the reply)
                let h = saman::spawn_blocking("urdr-test", move |_b| {
                    skuld::wait_until("the thread is idle again", 30, || {
                        h.running().is_none().then_some(())
                    });
                    h
                })
                .await
                .unwrap();
                drop(h);
                saman::spawn_blocking("urdr-test", move |_b| store.shutdown())
                    .await
                    .unwrap();
            })
        })
        .unwrap();
    }

    /// A store dropped off a runtime thread waits for its thread (a request that runs, then the close), so a store
    /// opened on the file after the drop never meets the old thread. The wait for "not yet" is a short real bound.
    #[test]
    fn a_store_dropped_off_a_runtime_waits_for_its_thread() {
        saman::entry(|b| {
            use std::time::Duration;
            let dir = tempfile::tempdir().unwrap();
            let (store, h) = Store::spawn(
                b,
                StoreSpec {
                    path: dir.path().join("t.db"),
                    mode: Mode::ReadWrite {
                        file_mode: 0o600,
                        synchronous_full: false,
                    },
                    schema: Some(&TABLE_T),
                },
            )
            .unwrap();
            let (held, holding) = std::sync::mpsc::channel::<()>();
            let (release, released) = std::sync::mpsc::channel::<()>();
            let request = saman::spawn_thread("urdr-test-request", move |_b| {
                saman::block_on_current(async move {
                    h.read(move |_| {
                        saman::delivered(held.send(()), "test: the job started");
                        released.recv().expect("the test releases the job");
                        Ok(())
                    })
                    .await
                })
            })
            .unwrap();
            holding.recv_timeout(Duration::from_secs(30)).unwrap();
            let (dropped_tx, dropped) = std::sync::mpsc::channel::<()>();
            let dropper = saman::spawn_thread("urdr-test-drop", move |_b| {
                drop(store);
                saman::delivered(dropped_tx.send(()), "test: dropped");
            })
            .unwrap();
            let early = dropped.recv_timeout(Duration::from_millis(300));
            release.send(()).unwrap();
            let late = dropped.recv_timeout(Duration::from_secs(30));
            request.join().unwrap().unwrap();
            dropper.join().unwrap();
            assert!(
                early.is_err(),
                "the drop returned while the thread ran its request"
            );
            assert!(late.is_ok(), "the drop ends once the thread has");
        })
        .unwrap();
    }

    use crate::{Mode, Schema, Store, StoreSpec};

    static TABLE_T: Schema = Schema::once("t.db", || "create table t(x);".into());
    static DEFERRED: Schema = Schema::once("a.db", || {
        "create table p(id integer primary key);
         create table c(p integer references p(id) deferrable initially deferred);"
            .into()
    });

    #[test]
    fn reads_never_run_on_the_caller_thread() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let spec = StoreSpec {
                path: dir.path().join("a.db"),
                mode: Mode::ReadWrite {
                    file_mode: 0o600,
                    synchronous_full: false,
                },
                schema: Some(&TABLE_T),
            };
            let (store, handle) = Store::spawn(b, spec).unwrap();
            saman::block_on_current(async {
                let me = std::thread::current().id();
                let r = handle
                    .read(|_| Ok(std::thread::current().id()))
                    .await
                    .unwrap();
                let w = handle
                    .write(|c| {
                        c.execute("insert into t values (1)", [])?;
                        Ok(std::thread::current().id())
                    })
                    .await
                    .unwrap();
                assert_ne!(r, me);
                assert_eq!(r, w, "one store thread owns the connection");
                let n: i64 = handle
                    .read(|c| Ok(c.query_row("select count(*) from t", [], |r| r.get(0))?))
                    .await
                    .unwrap();
                assert_eq!(n, 1);
                // A failing write rolls back.
                let e = handle
                    .write(|c| {
                        c.execute("insert into t values (2)", [])?;
                        Err::<(), _>(crate::Error::Closed)
                    })
                    .await;
                assert!(e.is_err());
                let n: i64 = handle
                    .read(|c| Ok(c.query_row("select count(*) from t", [], |r| r.get(0))?))
                    .await
                    .unwrap();
                assert_eq!(n, 1);
                saman::spawn_blocking("urdr-test", move |_b| store.shutdown())
                    .await
                    .unwrap();
                assert!(handle.read(|_| Ok(())).await.is_err());
            })
        })
        .unwrap();
    }

    /// Review m3: a COMMIT that fails with the transaction still open (SQLite keeps it open on a deferred
    /// foreign-key violation, as on BUSY) is rolled back, so the next write starts and commits.
    #[test]
    fn a_failed_commit_leaves_no_open_transaction() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let spec = StoreSpec {
                path: dir.path().join("a.db"),
                mode: Mode::ReadWrite {
                    file_mode: 0o600,
                    synchronous_full: false,
                },
                schema: Some(&DEFERRED),
            };
            let (store, handle) = Store::spawn(b, spec).unwrap();
            saman::block_on_current(async {
                handle
                    .read(|c| Ok(c.execute_batch("pragma foreign_keys = on")?))
                    .await
                    .unwrap();
                let e = handle
                    .write(|c| Ok(c.execute("insert into c values (9)", [])?))
                    .await;
                assert!(e.is_err(), "the COMMIT must fail: {e:?}");
                assert!(handle.read(|c| Ok(c.is_autocommit())).await.unwrap());
                handle
                    .write(|c| Ok(c.execute("insert into p values (1)", [])?))
                    .await
                    .unwrap();
                let n: i64 = handle
                    .read(|c| Ok(c.query_row("select count(*) from p", [], |r| r.get(0))?))
                    .await
                    .unwrap();
                assert_eq!(n, 1);
                let n: i64 = handle
                    .read(|c| Ok(c.query_row("select count(*) from c", [], |r| r.get(0))?))
                    .await
                    .unwrap();
                assert_eq!(n, 0, "the refused write is gone");
                saman::spawn_blocking("urdr-test", move |_b| store.shutdown())
                    .await
                    .unwrap();
            })
        })
        .unwrap();
    }

    // a COMMIT the disk holds is `Slow` with the label `commit` (no stall, whatever its age), and the request is `Busy`
    // again after it
    #[test]
    fn a_commit_that_waits_reads_slow_and_is_busy_after() {
        use crate::Connection;
        use crate::thread::{beat_of, commit};
        let mut conn = Connection::open_in_memory().unwrap();
        let (held, holding) = std::sync::mpsc::channel::<()>();
        let (release, released) = std::sync::mpsc::channel::<()>();
        // the table is made first: DDL in autocommit commits at once, and the hook would hold this thread
        conn.execute_batch("create table t(x); begin immediate; insert into t values (1);")
            .unwrap();
        conn.commit_hook(Some(move || {
            saman::delivered(held.send(()), "test: the commit started");
            // a bound on a failure only: the test releases the hook as soon as it has looked
            saman::delivered(
                released.recv_timeout(std::time::Duration::from_secs(30)),
                "test: the release",
            );
            false
        }))
        .unwrap();
        let beat = beat_of("urdr-test-commit");
        beat.busy(0);
        let mine = beat.clone();
        let committing =
            saman::spawn_thread("urdr-test-commit", move |_b| commit(&conn, &mine)).unwrap();
        holding.recv().unwrap();
        let now = beat.now();
        assert_eq!((now.state, now.label), (saman::beat::State::Slow, "commit"));
        release.send(()).unwrap();
        committing.join().unwrap().unwrap();
        assert_eq!(beat.now().state, saman::beat::State::Busy);
    }
}

#[cfg(test)]
mod lane_tests {
    //! The two lanes of a store thread and its checkpoints between requests.
    //!
    //! test-pattern: handshake (C): a request holds the thread until the test lets it go; each wait is on a count the
    //! thread or the handle states (`queued`, the room), never on a sleep.

    use super::*;
    use crate::Schema;

    static LANES: Schema = Schema::once("l.db", || "create table t(x blob);".into());

    fn open(b: &saman::Blocking) -> (tempfile::TempDir, Store, Handle) {
        let dir = tempfile::tempdir().unwrap();
        let spec = StoreSpec {
            path: dir.path().join("l.db"),
            mode: Mode::ReadWrite {
                file_mode: 0o600,
                synchronous_full: false,
            },
            schema: Some(&LANES),
        };
        let (store, h) = Store::spawn(b, spec).unwrap();
        (dir, store, h)
    }

    /// A request of H that holds the thread until the sender is used.
    async fn hold(h: &Handle) -> (std::sync::mpsc::Sender<()>, saman::Task<crate::Result<()>>) {
        let (held, holding) = std::sync::mpsc::channel::<()>();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let h2 = h.clone();
        let job = saman::spawn("urdr-test", async move {
            h2.read(move |_| {
                saman::delivered(held.send(()), "test: the job started");
                released.recv().expect("the test releases the job");
                Ok(())
            })
            .await
        });
        saman::spawn_blocking("urdr-test", move |_b| holding.recv().unwrap())
            .await
            .unwrap();
        (release, job)
    }

    /// Until N requests wait on the channel.
    async fn queued(h: &Handle, n: usize) {
        let h = h.clone();
        saman::spawn_blocking("urdr-test", move |_b| {
            skuld::wait_until("the requests are queued", 30, || {
                (h.queued() == n).then_some(())
            });
        })
        .await
        .unwrap();
    }

    /// A request of H that notes NAME in ORDER when it runs.
    fn noting(
        h: &Handle,
        order: &Arc<Mutex<Vec<&'static str>>>,
        name: &'static str,
    ) -> saman::Task<crate::Result<()>> {
        let (h, order) = (h.clone(), order.clone());
        saman::spawn("urdr-test", async move {
            h.read(move |_| {
                saman::lock(&order).push(name);
                Ok(())
            })
            .await
        })
    }

    /// While a request runs, the thread takes every interactive request that waits before a background one that came
    /// earlier, and keeps the order inside each lane.
    #[test]
    fn interactive_requests_run_before_the_background_ones_that_wait() {
        saman::entry(|b| {
            let (_dir, store, h) = open(b);
            saman::block_on_current(async {
                let order = Arc::new(Mutex::new(Vec::new()));
                let bg = h.background();
                let (release, first) = hold(&bg).await;
                let tasks = [
                    noting(&bg, &order, "b1"),
                    noting(&h, &order, "i1"),
                    noting(&bg, &order, "b2"),
                    noting(&h, &order, "i2"),
                ];
                // each request is on the channel before the next is made: the order of arrival is the test's
                for n in 1..=4 {
                    queued(&h, n).await;
                    if n < 4 {
                        // the next task was spawned already; it queues as the runtime runs it
                    }
                }
                release.send(()).unwrap();
                first.await.unwrap().unwrap();
                for t in tasks {
                    t.await.unwrap().unwrap();
                }
                assert_eq!(*saman::lock(&order), ["i1", "i2", "b1", "b2"]);
                saman::spawn_blocking("urdr-test", move |_b| store.shutdown())
                    .await
                    .unwrap();
            })
        })
        .unwrap();
    }

    /// A background caller waits for its room (at most `BACKGROUND` requests wait, the one that runs not counted); an
    /// interactive caller never does.
    #[test]
    fn the_background_room_is_bounded_and_the_interactive_lane_has_none() {
        saman::entry(|b| {
            let (_dir, store, h) = open(b);
            saman::block_on_current(async {
                let bg = h.background();
                let (release, first) = hold(&bg).await;
                let order = Arc::new(Mutex::new(Vec::new()));
                // the held request has one place of the room: BACKGROUND - 1 more fill it, one more waits for a place
                let mut tasks = Vec::new();
                for _ in 0..BACKGROUND {
                    tasks.push(noting(&bg, &order, "b"));
                }
                queued(&h, BACKGROUND - 1).await;
                assert_eq!(bg.room.available_permits(), 0, "the room is taken");
                let urgent = noting(&h, &order, "i");
                queued(&h, BACKGROUND).await;
                assert_eq!(
                    h.queued(),
                    BACKGROUND,
                    "the interactive request was accepted and the waiting background one was not"
                );
                release.send(()).unwrap();
                first.await.unwrap().unwrap();
                urgent.await.unwrap().unwrap();
                for t in tasks {
                    t.await.unwrap().unwrap();
                }
                assert_eq!(saman::lock(&order).first().copied(), Some("i"));
                assert_eq!(saman::lock(&order).len(), BACKGROUND + 1);
                saman::spawn_blocking("urdr-test", move |_b| store.shutdown())
                    .await
                    .unwrap();
            })
        })
        .unwrap();
    }

    /// The WAL is checkpointed by the thread between two requests when a write left it past `WAL_SOFT`, never by SQLite
    /// inside a commit (`wal_autocheckpoint` is 0): the thread counts the checkpoints it ran.
    #[test]
    fn the_thread_checkpoints_a_large_wal_between_requests_not_in_a_commit() {
        saman::entry(|b| {
            let (_dir, store, h) = open(b);
            saman::block_on_current(async {
                let auto: i64 = h
                    .read(|c| Ok(c.query_row("pragma wal_autocheckpoint", [], |r| r.get(0))?))
                    .await
                    .unwrap();
                assert_eq!(auto, 0, "SQLite's own checkpoint is off");
                assert_eq!(h.checkpoints(), 0);
                for _ in 0..6 {
                    h.write(|c| {
                        c.execute("insert into t values (zeroblob(1048576))", [])?;
                        Ok(())
                    })
                    .await
                    .unwrap();
                }
                // the checkpoint runs after the write that crossed the size, before the next request is taken
                h.read(|_| Ok(())).await.unwrap();
                assert!(h.checkpoints() >= 1, "no checkpoint ran");
                saman::spawn_blocking("urdr-test", move |_b| store.shutdown())
                    .await
                    .unwrap();
            })
        })
        .unwrap();
    }
}
