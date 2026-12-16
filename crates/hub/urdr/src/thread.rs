//! The store thread: it owns the connection and runs closures sent over a bounded channel (design 5.2).

use crate::pressure::{Event, Gauge, Limits, Reading};
use crate::sync::{Before, Syncer};
use crate::wal::Frames;
use crate::{Connection, Error, Mode, Result, Stopper, StoreSpec, open_store};
use saman::owner::ThreadEnd;
use saman::tree::End;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use stund::Instant;
use tokio::sync::{mpsc, oneshot, watch};

const QUEUE: usize = 256;

/// How many background requests wait for the thread at most, the one that runs not counted: a background caller that
/// finds the room taken waits for it (its own backpressure), an interactive caller never does.
pub(crate) const BACKGROUND: usize = 32;

/// The bytes of frames that wait for a checkpoint (the WAL's frames that none has copied back, times the page size) from
/// which the thread checkpoints between two requests (about 1000 pages: SQLite's own automatic threshold, which runs
/// inside the commit that crosses it and so makes that commit, and every request behind it, wait for the disk). The
/// file's size is no measure: a checkpoint leaves it as large as it was.
const WAL_SOFT: u64 = 4 << 20;

/// `journal_size_limit`: the WAL a restart of the log cuts back to this size. It only bounds the file on the disk; the
/// pressure and the checkpoint trigger read the pending frames ([`Frames`]), so a file that stays at this size with
/// nothing pending is calm.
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

/// A request's closure: it runs on the store thread with the connection and the thread's beat (for a `COMMIT`). It
/// answers the measurement of its own work, when it made one (a commit's time): the thread feeds it to its pressure gauge,
/// the one writer of that state.
type Run = Box<dyn FnOnce(&Connection, &saman::beat::Beat) -> Option<Event> + Send>;

/// A request on the thread's channel or in its queues.
struct Req {
    /// Where it was asked from (the `read` or `write` call's place).
    at: &'static std::panic::Location<'static>,
    /// Whether it writes.
    write: bool,
    run: Run,
    /// When the handle sent it: the time since is the age of a background request, the pressure's evidence.
    queued: stund::Pace,
}

enum Job {
    /// A request, for a lane.
    Run(Lane, Req),
    /// A checkpoint ran: the frames in the log, and the frames it copied back (the sync thread's report).
    Checkpointed(u64, u64),
    /// The hold of the state has ended (the handle's one deadline): a fall that waited is applied.
    Settle,
    Stop,
}

/// The requests the thread has taken from its channel and not run: one queue for each lane.
#[derive(Default)]
struct Waiting {
    interactive: std::collections::VecDeque<Req>,
    background: std::collections::VecDeque<Req>,
    /// The stop was taken: nothing more is read, what waits runs, then the thread ends.
    stopping: bool,
    /// The newest report of a checkpoint, until the thread has counted it.
    checkpointed: Option<(u64, u64)>,
    /// The hold's end was taken, until the thread has told its gauge.
    settle: bool,
}

impl Waiting {
    fn take(&mut self, job: Job) {
        match job {
            Job::Checkpointed(log, done) => self.checkpointed = Some((log, done)),
            Job::Settle => self.settle = true,
            Job::Run(Lane::Interactive, req) => self.interactive.push_back(req),
            Job::Run(Lane::Background, req) => self.background.push_back(req),
            Job::Stop => self.stopping = true,
        }
    }

    fn is_empty(&self) -> bool {
        self.interactive.is_empty() && self.background.is_empty()
    }
}

/// Clears the armed flag when the deadline task ends, however it ends (its runtime may go before the store does).
struct Disarm(Arc<std::sync::atomic::AtomicBool>);

impl Drop for Disarm {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// The one deadline of a store's state hold: waits for the reading's `settle_at` (a fall that came inside the hold), then
/// tells the thread ([`Job::Settle`]), which applies the newest reading. It holds no strong sender between its waits and
/// ends with the store's watch.
async fn settle_loop(mut rx: watch::Receiver<Reading>, weak: mpsc::WeakSender<Job>) {
    loop {
        let due = rx.borrow().settle_at;
        match due {
            None => {
                if rx.changed().await.is_err() {
                    return;
                }
            }
            Some(at) => {
                let left = at.saturating_duration_since(Instant::now());
                tokio::select! {
                    changed = rx.changed() => {
                        if changed.is_err() {
                            return;
                        }
                    }
                    // timer: deadline: the state's hold is a bound the design sets; no event says it has passed
                    () = stund::sleep(left) => {
                        // a full queue is waited for (no spin); a store that ended has no queue
                        let Some(tx) = weak.upgrade() else {
                            return;
                        };
                        if tx.send(Job::Settle).await.is_err() {
                            return;
                        }
                        // the thread's answer moves the reading
                        if rx.changed().await.is_err() {
                            return;
                        }
                    }
                }
            }
        }
    }
}

/// Whether a checkpoint's report asks the next checkpoint at once: it copied frames back and more than [`WAL_SOFT`] bytes
/// of frames still wait. A report that copied nothing means a reader holds the log: asking again would only spin, and the
/// next write asks as it always did.
fn asks_again(copied: u64, pending_bytes: u64) -> bool {
    copied > 0 && pending_bytes > WAL_SOFT
}

/// The store thread's one writer of its pressure: EVENT goes to the GAUGE, and the reading is published when the pressure
/// moved (a reading that only got newer wakes nobody). A change is one log line.
fn feed(gauge: &mut Gauge, out: &Out, event: Event) {
    let now = Instant::now();
    let mut moved = false;
    out.watch.send_if_modified(|r| {
        moved = gauge.observe(now, event);
        let before = r.settle_at;
        *r = gauge.reading();
        // a fall that waits for the hold's end is news for the handle's deadline, though the state has not moved
        moved || before != r.settle_at
    });
    // the read lane names every read in flight while the log is behind (see `readers`)
    out.held.behind(matches!(
        gauge.reading().pressure,
        crate::pressure::Pressure::Saturated {
            why: crate::pressure::PressureWhy::CheckpointBehind { .. },
            ..
        }
    ));
    if moved {
        let reading = gauge.reading();
        tracing::info!(store = out.name.as_str(), state = %reading.text(now),"the store's pressure changed");
        // the fact on the change bus, when the hub made this store a publisher: one change for each move of the pressure
        if let Some(owner) = out.bus.get() {
            let at = stund::wall()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
            owner.transition(straumr::Delta::Pressure {
                store: out.name.clone(),
                state: reading.pressure.name().to_owned(),
                why: reading.pressure.why().map(|w| w.text()),
                at_ms: at,
            });
        }
    }
}

/// Where the store thread says its pressure: the watch every reader holds, and the change bus once the hub gives one.
struct Out {
    watch: watch::Sender<Reading>,
    /// The store's folder and file (`code/ab12.db`): its name in the fact.
    name: String,
    bus: Arc<std::sync::OnceLock<straumr::Volatile>>,
    /// The read lane's record of the reads in flight (the handles' too).
    held: Arc<crate::readers::Log>,
}

/// How many reader threads a store has (each owns a read-only connection of its file).
const READERS: usize = 2;

/// A message to a reader thread.
enum ReadMsg {
    Run(Box<dyn FnOnce(&Connection) + Send>),
    Stop,
}

/// The store's read lane: threads that each own a connection of the file that only reads, so a read never waits for a
/// request or a commit of the owner thread (WAL readers and the writer do not block each other). The owner thread ends them.
struct Readers {
    tx: std::sync::mpsc::Sender<ReadMsg>,
    threads: Vec<std::thread::JoinHandle<()>>,
}

impl Readers {
    /// [`READERS`] threads on read-only connections of PATH (opened here, so a failure is the caller's).
    fn start(path: &std::path::Path) -> Result<Readers> {
        let (tx, rx) = std::sync::mpsc::channel::<ReadMsg>();
        let rx = Arc::new(Mutex::new(rx));
        let mut threads = Vec::new();
        for _ in 0..READERS {
            // `mode=ro`: the owner thread is the store's one writer, and a `read` that writes fails with the error that
            // names it (it belongs on `write`, or on `on_owner` when it needs the owner connection)
            let conn = crate::open::open_readonly(path)?;
            let rx = rx.clone();
            let thread = saman::spawn_thread("urdr-read", move |b| {
                loop {
                    // one reader waits for the next message; the others wait for the lock
                    let msg = saman::recv(b, &saman::lock(&rx));
                    match msg {
                        Ok(ReadMsg::Run(job)) => job(&conn),
                        Ok(ReadMsg::Stop) | Err(_) => break,
                    }
                }
                drop(conn);
            })
            .map_err(|e| Error::Io(std::io::Error::other(e.to_string())))?;
            threads.push(thread);
        }
        Ok(Readers { tx, threads })
    }

    /// Every read asked so far runs, then the threads end and their connections close.
    fn end(self, b: &saman::Blocking) {
        for _ in &self.threads {
            saman::delivered(self.tx.send(ReadMsg::Stop), "urdr readers stop");
        }
        for t in self.threads {
            if saman::join(b, t).is_err() {
                tracing::warn!("a urdr reader thread panicked");
            }
        }
    }
}

/// What the store thread runs now: where its request came from and since when.
type Running = Arc<Mutex<Option<(&'static std::panic::Location<'static>, Instant)>>>;

/// Owns the store thread. `shutdown` ends it and waits (a blocking call: off the runtime); a drop without it only reports
/// and asks the thread to end, and never waits. Pending requests fail with `Error::Closed`.
pub struct Store {
    tx: mpsc::Sender<Job>,
    /// The thread and its end: the ask, the thread's own end signal, the join.
    thread: ThreadEnd,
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
    /// The store's read lane (none: a read-only store reads on its owner thread).
    reads: Option<std::sync::mpsc::Sender<ReadMsg>>,
    /// Whether `read` goes to the read lane; [`Handle::on_owner`] turns it off.
    pooled: bool,
    /// How many checkpoints the thread has run (a fact for `doctor`).
    checkpoints: Arc<std::sync::atomic::AtomicU64>,
    /// The reads of the read lane that run now ([`Handle::held_readers`]).
    held: Arc<crate::readers::Log>,
    /// The handles' one deadline task for the state's hold runs (a call from a runtime arms it; a task whose runtime ended,
    /// as a test's short one does, leaves it unarmed for the next call).
    settler: Arc<std::sync::atomic::AtomicBool>,
    /// What the thread says of its disk ([`Handle::pressure`]): the thread is its one writer.
    pressure: watch::Receiver<Reading>,
    /// The thread's owner of its pressure fact on the bus, once the hub gives a bus ([`Handle::publish_pressure`]).
    sink: Arc<std::sync::OnceLock<straumr::Volatile>>,
    /// The store's folder and file (`code/ab12.db`): the name of its fact.
    name: Arc<str>,
}

impl Store {
    /// Open the file (migrating a read-write one) on the caller, then move the connection to its own thread.
    pub fn spawn(b: &saman::Blocking, spec: StoreSpec) -> Result<(Store, Handle)> {
        Store::spawn_with(b, spec, Limits::DEFAULT)
    }

    /// [`Store::spawn`] judging its pressure by LIMITS (a test's small numbers).
    pub(crate) fn spawn_with(
        b: &saman::Blocking,
        spec: StoreSpec,
        limits: Limits,
    ) -> Result<(Store, Handle)> {
        Store::spawn_tuned(b, spec, limits, None)
    }

    /// [`Store::spawn_with`] with BEFORE, which the sync thread runs ahead of each checkpoint (a test holds the thread).
    pub(crate) fn spawn_tuned(
        b: &saman::Blocking,
        spec: StoreSpec,
        limits: Limits,
        before: Option<Before>,
    ) -> Result<(Store, Handle)> {
        let writable = !matches!(spec.mode, Mode::ReadOnly);
        let mut conn = open_store(b, &spec)?;
        // the frames in the log after the last commit: SQLite's WAL hook sets it on this thread, and this thread reads it
        let log = Arc::new(std::sync::atomic::AtomicU64::new(0));
        // the bytes of a WAL page, for the frames' size
        let page: u64 = if writable {
            // the WAL is checkpointed by the sync thread, never inside a commit and never by this thread (`WAL_SOFT`)
            conn.pragma_update(None, "wal_autocheckpoint", 0)?;
            conn.pragma_update(None, "journal_size_limit", WAL_LIMIT)?;
            // the hook comes after the pragma: `wal_autocheckpoint` registers a hook of its own and this one replaces it
            let held = log.clone();
            conn.wal_hook(Some(move |_wal: &mut rusqlite::hooks::Wal, frames| {
                held.store(u64::try_from(frames).unwrap_or(0), Ordering::Relaxed);
                Ok(())
            }))?;
            let size: i64 = conn.query_row("pragma page_size", [], |r| r.get(0))?;
            u64::try_from(size).unwrap_or(4096)
        } else {
            4096
        };
        let (tx, mut rx) = mpsc::channel::<Job>(QUEUE);
        // a writable store reads on connections of its own, and its WAL is flushed by a thread of its own
        let readers = if writable {
            Some(Readers::start(&spec.path)?)
        } else {
            None
        };
        let reads = readers.as_ref().map(|r| r.tx.clone());
        let syncer = if writable {
            let counted = Arc::new(std::sync::atomic::AtomicU64::new(0));
            Some((
                Syncer::start(&spec.path, counted.clone(), before, {
                    // weak: the report does not keep the thread's queue open
                    let weak = tx.downgrade();
                    Box::new(move |log, done| {
                        if let Some(tx) = weak.upgrade()
                            && tx.try_send(Job::Checkpointed(log, done)).is_err()
                        {
                            // the report is lost: the pending count stays high until the next checkpoint's report
                            tracing::debug!(
                                "urdr: a checkpoint's report found the store's queue full"
                            );
                        }
                    })
                })?,
                counted,
            ))
        } else {
            None
        };
        let running: Running = Arc::default();
        let seen = running.clone();
        let beat = beat_of(spec.schema.map_or("urdr-store", |s| s.file));
        let mine = beat.clone();
        let checkpoints = syncer.as_ref().map_or_else(
            || Arc::new(std::sync::atomic::AtomicU64::new(0)),
            |(_, counted)| counted.clone(),
        );
        let syncer = syncer.map(|(s, _)| s);
        let path = spec.path.clone();
        // the store's folder and file (`code/ab12.db`): its name in the pressure's fact
        let name = {
            let part = |p: Option<&std::ffi::OsStr>| {
                p.map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            };
            match path.parent().and_then(std::path::Path::file_name) {
                Some(dir) => format!("{}/{}", part(Some(dir)), part(path.file_name())),
                None => part(path.file_name()),
            }
        };
        let (pressure_tx, pressure) = watch::channel(Reading::UNSEEN);
        let sink = Arc::new(std::sync::OnceLock::new());
        let held = crate::readers::Log::new(name.as_str().into());
        let out = Out {
            watch: pressure_tx,
            name: name.clone(),
            bus: sink.clone(),
            held: held.clone(),
        };
        let asker = tx.clone();
        let thread = ThreadEnd::start(
            "urdr",
            move || {
                // a full queue refuses: the caller asks again once the thread has taken some
                if asker.try_send(Job::Stop).is_err() {
                    tracing::debug!("the urdr store's queue is full: the stop is asked again");
                }
            },
            move |b| {
                // a panic of a request reads as `Dead`, a quiet end as `Idle`
                let _alive = mine.guard();
                // the pressure: this thread is its one writer, and a restart starts it `Normal` again
                let mut gauge = Gauge::new(limits);
                let mut waiting = Waiting::default();
                // a write left the WAL past `WAL_SOFT`: a checkpoint is due (an event of a request, never a timer)
                let mut due = false;
                // the frames that wait for a checkpoint: this thread is their one writer
                let mut frames = Frames::default();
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
                    // the state's hold ended: a fall that waited is applied now
                    if std::mem::take(&mut waiting.settle) {
                        feed(&mut gauge, &out, Event::Settle);
                    }
                    // a checkpoint ran: what it copied back is no longer pending, and the gauge hears it
                    if let Some((in_log, copied)) = waiting.checkpointed.take() {
                        frames.checkpointed(in_log, copied);
                        let pending = frames.pending() * page;
                        feed(&mut gauge, &out, Event::Checkpointed(pending));
                        // the report is an event: it asks the next checkpoint while frames wait over the soft limit and
                        // this one made progress (no progress is a reader holding the log: a write asks again)
                        if asks_again(copied, pending)
                            && let Some(s) = &syncer
                        {
                            s.ask();
                        }
                    }
                    let next = waiting.interactive.pop_front();
                    let next = match next {
                        Some(req) => Some(req),
                        None if due => {
                            // asked of the sync thread, which flushes on a connection of its own: nothing here waits
                            due = false;
                            if let Some(s) = &syncer {
                                s.ask();
                            }
                            continue;
                        }
                        None => {
                            let depth = waiting.background.len();
                            let req = waiting.background.pop_front();
                            if let Some(req) = &req {
                                // what a background request waited, and how many wait with it: the pressure's evidence
                                let age = req.queued.since(Instant::now());
                                feed(&mut gauge, &out, Event::QueueAge(age));
                                feed(&mut gauge, &out, Event::Depth(depth));
                            }
                            req
                        }
                    };
                    let Some(Req {
                        at,
                        write,
                        run: job,
                        ..
                    }) = next
                    else {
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
                    let measured = job(&conn, &mine);
                    mine.idle();
                    *saman::lock(&seen) = None;
                    if let Some(event) = measured {
                        feed(&mut gauge, &out, event);
                    }
                    if write {
                        frames.committed(log.load(Ordering::Relaxed));
                        let wal = frames.pending() * page;
                        feed(&mut gauge, &out, Event::Wal(wal));
                        if wal > WAL_SOFT {
                            due = true;
                        }
                    }
                }
                debug_assert!(waiting.is_empty());
                // every connection of the file closes before the thread's end signal: the readers' and the sync
                // thread's too
                if let Some(r) = readers {
                    r.end(b);
                }
                if let Some(s) = syncer {
                    s.end(b);
                }
                drop(conn);
            },
        )
        .map_err(|e| Error::Io(std::io::Error::other(e.to_string())))?;
        let handle = Handle {
            tx: tx.clone(),
            writable,
            running,
            lane: Lane::Interactive,
            room: Arc::new(tokio::sync::Semaphore::new(BACKGROUND)),
            reads,
            pooled: true,
            checkpoints,
            held,
            settler: Arc::default(),
            pressure,
            sink,
            name: name.into(),
        };
        Ok((Store { tx, thread, beat }, handle))
    }

    /// The thread's heartbeat: `Busy` with label `request` while a request runs, `Idle` between them, `Dead` when the
    /// thread panics. The hub's control thread reads it (`saman::beat`).
    pub fn beat(&self) -> Arc<saman::beat::Beat> {
        self.beat.clone()
    }

    /// A handle that asks the thread to stop, and says when it has, with no runtime ([`Stopper`]): the hub's forced end.
    pub fn stopper(&self) -> Stopper {
        self.thread.stopper()
    }

    /// Stop the thread and wait for it, which closes the connection: the one end of a store (a drop only reports).
    /// Blocking: not for an async worker. The stop waits for room in a full queue, so it is always delivered.
    pub fn shutdown(mut self) {
        saman::delivered(self.tx.blocking_send(Job::Stop), "urdr store stop");
        if self.thread.end_unbounded() == End::Panicked {
            tracing::warn!("the urdr store thread panicked outside a request");
        }
    }
}

impl Handle {
    /// This handle's requests on the background lane: the thread runs every waiting interactive request first, and at most
    /// `BACKGROUND` background requests wait; a caller that finds the room taken waits for it. For the producers of the
    /// store (tier 1, tier 2, the sweeps): never for a request someone waits on.
    pub fn background(&self) -> Handle {
        Handle {
            lane: Lane::Background,
            ..self.clone()
        }
    }

    /// The reads of the read lane that have run for [`READER_LIMIT`](crate::readers::READER_LIMIT) or more, the oldest
    /// first: each holds its snapshot, so the checkpoint cannot copy the log back past it.
    pub fn held_readers(&self) -> Vec<crate::readers::HeldReader> {
        self.held.held(crate::readers::READER_LIMIT)
    }

    /// [`held_readers`](Self::held_readers) for reads of LIMIT or more (a test's limit, on its own clock).
    pub fn held_readers_over(&self, limit: std::time::Duration) -> Vec<crate::readers::HeldReader> {
        self.held.held(limit)
    }

    /// How many checkpoints the thread has run between two requests.
    pub fn checkpoints(&self) -> u64 {
        self.checkpoints.load(Ordering::Relaxed)
    }

    /// What the thread says of its disk now: the pressure and when the thread last measured it ([`Reading`]). The thread
    /// is the state's one writer; nothing here asks the disk.
    pub fn pressure(&self) -> Reading {
        *self.pressure.borrow()
    }

    /// A receiver of the thread's readings, for a producer that waits on the pressure: it reads the value
    /// (`borrow_and_update`) before it waits for `changed`, so a change in between is not lost. The receiver is told when
    /// the pressure moves, never for a reading that only got newer.
    pub fn pressure_watch(&self) -> watch::Receiver<Reading> {
        self.pressure.clone()
    }

    /// The store's pressure is the fact `store-pressure/<folder>/<file>` on BUS from now on: the store thread publishes one
    /// change for each move of its pressure (never a repeat), as the owner of that fact (made for this run of the hub).
    /// A store whose pressure never leaves `normal` publishes nothing: the fact is absent. Once only; a second call
    /// changes nothing.
    pub fn publish_pressure(&self, bus: &straumr::Bus) {
        // the read lane's fact (`store-readers/<name>`, see `urdr::readers`) goes on the same bus
        self.held.publish_to(bus);
        // two handles of one store race here: the first sets the owner, the other's is dropped before it publishes
        if self.sink.get().is_none() {
            let fact = format!("store-pressure/{}", self.name);
            let owner = straumr::Volatile::new(bus, &fact, crate::migrate::new_instance());
            if self.sink.set(owner).is_err() {
                tracing::debug!(fact, "the store's pressure fact has an owner already");
            }
        }
    }

    /// The thread takes EVENT as a measurement of its own (a test's way to put a store under pressure without a slow disk).
    #[cfg(feature = "test-hooks")]
    #[track_caller]
    pub fn observe(&self, event: Event) -> impl std::future::Future<Output = Result<()>> + Send {
        let at = std::panic::Location::caller();
        self.submit(at, |_| Ok(()), false, None, Some(event))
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

    /// This handle's reads on the owner thread and its connection, as the requests of the owner are: the connection's own
    /// state (an attached file, a pragma) and the order with the writes. For the one owner that keeps such state; every
    /// other read goes to the read lane.
    pub fn on_owner(&self) -> Handle {
        Handle {
            pooled: false,
            ..self.clone()
        }
    }

    /// Run `f` with a read-only connection of the file, on a reader thread of the store: a read never waits for a write,
    /// a commit or a checkpoint of the owner thread (a read-only store reads on its owner thread). It sees every commit
    /// that ended before it was asked.
    #[track_caller]
    pub fn read<R: Send + 'static>(
        &self,
        f: impl FnOnce(&Connection) -> Result<R> + Send + 'static,
    ) -> impl std::future::Future<Output = Result<R>> + Send {
        let at = std::panic::Location::caller();
        async move {
            match (&self.reads, self.pooled) {
                (Some(reads), true) => self.submit_read(reads, at, f).await,
                _ => self.submit(at, f, false, None, None).await,
            }
        }
    }

    /// [`read`](Self::read) on the read lane READS.
    async fn submit_read<R: Send + 'static>(
        &self,
        reads: &std::sync::mpsc::Sender<ReadMsg>,
        at: &'static std::panic::Location<'static>,
        f: impl FnOnce(&Connection) -> Result<R> + Send + 'static,
    ) -> Result<R> {
        #[cfg(feature = "test-hooks")]
        let _waiting = crate::wait::begin();
        self.arm_settler();
        // a background read holds its room until it has run, as a background request does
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
        let held = Arc::clone(&self.held);
        let label = format!("{}:{}", at.file(), at.line());
        let run = Box::new(move |conn: &Connection| {
            let _room = room;
            let _held = held.begin(label);
            let out = catch_unwind(AssertUnwindSafe(|| f(conn)));
            saman::delivered(
                reply.send(out.unwrap_or(Err(Error::Panicked))),
                "urdr read reply",
            );
        });
        reads.send(ReadMsg::Run(run)).map_err(|_| Error::Closed)?;
        answer.await.map_err(|_| Error::Closed)?
    }

    /// The one deadline task of the state's hold, on the runtime of the first call that has one: it waits for the reading's
    /// `settle_at` (a fall that came inside the hold) and then tells the thread, which applies the newest reading. It
    /// holds no strong sender, so it never keeps the store open, and it ends with the store's watch.
    fn arm_settler(&self) {
        if self.settler.load(Ordering::Acquire) {
            return;
        }
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        if self.settler.swap(true, Ordering::AcqRel) {
            return;
        }
        let armed = Disarm(Arc::clone(&self.settler));
        let (rx, weak) = (self.pressure.clone(), self.tx.downgrade());
        rt.spawn(async move {
            let _armed = armed;
            settle_loop(rx, weak).await;
        });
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
            self.submit(at, f, true, None, None).await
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
            self.submit(at, f, true, Some(Box::new(then)), None).await
        }
    }

    /// REPORT is a measurement the request hands its thread (a test's); a commit's time is reported by the commit itself.
    async fn submit<R: Send + 'static>(
        &self,
        at: &'static std::panic::Location<'static>,
        f: impl FnOnce(&Connection) -> Result<R> + Send + 'static,
        in_txn: bool,
        then: Option<Then<R>>,
        report: Option<Event>,
    ) -> Result<R> {
        #[cfg(feature = "test-hooks")]
        let _waiting = crate::wait::begin();
        self.arm_settler();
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
            self.lane,
            Req {
                at,
                write: in_txn,
                queued: stund::Pace::sent_at(Instant::now()),
                run: Box::new(move |conn: &Connection, beat: &saman::beat::Beat| {
                    let _room = room;
                    // how long the COMMIT took: the disk's own time (real time, whatever clock a test installs)
                    let mut committed = None;
                    let out = catch_unwind(AssertUnwindSafe(|| {
                        if !in_txn {
                            return f(conn);
                        }
                        conn.execute_batch("BEGIN IMMEDIATE")?;
                        match f(conn) {
                            // A failed COMMIT (BUSY, FULL, IOERR, a deferred constraint) may leave the transaction open:
                            // roll it back, or every later BEGIN IMMEDIATE fails and the write lock stays held.
                            Ok(v) => {
                                let began = stund::real::instant();
                                let ended = commit(conn, beat);
                                committed = Some(Event::Commit(began.elapsed()));
                                ended.map(|()| v).map_err(|e| {
                                    if !conn.is_autocommit() {
                                        rollback(conn);
                                    }
                                    Error::from(e)
                                })
                            }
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
                    committed.or(report)
                }),
            },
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
                mode: Mode::ReadWrite { file_mode: 0o600 },
                schema: Some(&TABLE_T),
            };
            let (store, h) = Store::spawn(b, spec).unwrap();
            saman::block_on_current(async {
                assert!(h.running().is_none(), "idle at first");
                let (held, holding) = std::sync::mpsc::channel::<()>();
                let (release, released) = std::sync::mpsc::channel::<()>();
                let h2 = h.clone();
                let job = saman::spawn("urdr-test", async move {
                    h2.on_owner()
                        .read(move |_| {
                            saman::delivered(held.send(()), "test: the job started");
                            // the store's own thread: no runtime owns it, so it takes a token of its own
                            saman::entry(|b| saman::recv(b, &released))
                                .unwrap()
                                .expect("the test releases the job");
                            Ok(())
                        })
                        .await
                });
                saman::spawn_blocking("urdr-test", move |b| saman::recv(b, &holding).unwrap())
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

    /// A store dropped without its end never waits for its thread (a drop reports and asks, on any thread): the thread
    /// runs its request and ends by itself. The bound is a fail-safe: a drop that waited would not return in it.
    #[test]
    fn a_store_dropped_without_its_end_does_not_wait_for_its_thread() {
        saman::entry(|b| {
            use std::time::Duration;
            let dir = tempfile::tempdir().unwrap();
            let (store, h) = Store::spawn(
                b,
                StoreSpec {
                    path: dir.path().join("t.db"),
                    mode: Mode::ReadWrite { file_mode: 0o600 },
                    schema: Some(&TABLE_T),
                },
            )
            .unwrap();
            let (held, holding) = std::sync::mpsc::channel::<()>();
            let (release, released) = std::sync::mpsc::channel::<()>();
            let request = saman::spawn_thread("urdr-test-request", move |_b| {
                saman::block_on_current(async move {
                    h.on_owner()
                        .read(move |_| {
                            saman::delivered(held.send(()), "test: the job started");
                            // the store's own thread: no runtime owns it, so it takes a token of its own
                            saman::entry(|b| saman::recv(b, &released))
                                .unwrap()
                                .expect("the test releases the job");
                            Ok(())
                        })
                        .await
                })
            })
            .unwrap();
            saman::recv_timeout(b, &holding, Duration::from_secs(30)).unwrap();
            let (dropped_tx, dropped) = std::sync::mpsc::channel::<()>();
            let dropper = saman::spawn_thread("urdr-test-drop", move |_b| {
                drop(store);
                saman::delivered(dropped_tx.send(()), "test: dropped");
            })
            .unwrap();
            let during = saman::recv_timeout(b, &dropped, Duration::from_secs(3));
            release.send(()).unwrap();
            saman::join(b, request).unwrap().unwrap();
            saman::join(b, dropper).unwrap();
            assert!(
                during.is_ok(),
                "the drop waited for the thread that ran its request"
            );
        })
        .unwrap();
    }

    /// A store opened on the file again after a runtime thread's holder ended the old one (its `shutdown`, on a blocking
    /// class) never meets the old thread: the close is done before the file opens.
    #[test]
    fn a_store_dropped_on_a_runtime_thread_is_ended_by_its_holder_before_the_file_opens_again() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let spec = |path: std::path::PathBuf| StoreSpec {
                path,
                mode: Mode::ReadWrite { file_mode: 0o600 },
                schema: Some(&TABLE_T),
            };
            let file = dir.path().join("t.db");
            let (store, h) = Store::spawn(b, spec(file.clone())).unwrap();
            let again = saman::block_on_current(async {
                drop(h);
                saman::spawn_blocking("urdr-test-end", move |_b| store.shutdown())
                    .await
                    .unwrap();
                assert!(
                    !saman::live_threads().contains(&"urdr".to_string()),
                    "the old thread is gone before the file opens again"
                );
                saman::spawn_blocking("urdr-test-open", move |b| {
                    Store::spawn(b, spec(file))
                        .map(|(again, _h)| again.shutdown())
                        .is_ok()
                })
                .await
                .unwrap()
            });
            assert!(again, "the file opens again");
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
                mode: Mode::ReadWrite { file_mode: 0o600 },
                schema: Some(&TABLE_T),
            };
            let (store, handle) = Store::spawn(b, spec).unwrap();
            saman::block_on_current(async {
                let me = std::thread::current().id();
                let r = handle
                    .on_owner()
                    .read(|_| Ok(std::thread::current().id()))
                    .await
                    .unwrap();
                // a read of the read lane runs on a thread of its own: neither the caller's nor the owner's
                let lane = handle
                    .read(|_| Ok(std::thread::current().id()))
                    .await
                    .unwrap();
                assert_ne!(lane, me);
                assert_ne!(lane, r, "a read does not run on the owner thread");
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
                mode: Mode::ReadWrite { file_mode: 0o600 },
                schema: Some(&DEFERRED),
            };
            let (store, handle) = Store::spawn(b, spec).unwrap();
            saman::block_on_current(async {
                handle
                    .on_owner()
                    .read(|c| Ok(c.execute_batch("pragma foreign_keys = on")?))
                    .await
                    .unwrap();
                let e = handle
                    .write(|c| Ok(c.execute("insert into c values (9)", [])?))
                    .await;
                assert!(e.is_err(), "the COMMIT must fail: {e:?}");
                assert!(
                    handle
                        .on_owner()
                        .read(|c| Ok(c.is_autocommit()))
                        .await
                        .unwrap()
                );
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
        saman::entry(|b2| {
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
                // the thread that commits: no runtime owns it, so it takes a token of its own
                saman::delivered(
                    saman::entry(|b| {
                        saman::recv_timeout(b, &released, std::time::Duration::from_secs(30))
                    })
                    .unwrap(),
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
            saman::recv(b2, &holding).unwrap();
            let now = beat.now();
            assert_eq!((now.state, now.label), (saman::beat::State::Slow, "commit"));
            release.send(()).unwrap();
            saman::join(b2, committing).unwrap().unwrap();
            assert_eq!(beat.now().state, saman::beat::State::Busy);
        })
        .unwrap();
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
            mode: Mode::ReadWrite { file_mode: 0o600 },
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
            h2.on_owner()
                .read(move |_| {
                    saman::delivered(held.send(()), "test: the job started");
                    // the store's own thread: no runtime owns it, so it takes a token of its own
                    saman::entry(|b| saman::recv(b, &released))
                        .unwrap()
                        .expect("the test releases the job");
                    Ok(())
                })
                .await
        });
        saman::spawn_blocking("urdr-test", move |b| saman::recv(b, &holding).unwrap())
            .await
            .unwrap();
        (release, job)
    }

    /// Until N requests wait on the channel.
    async fn queued(h: &Handle, n: usize) {
        let h = h.clone();
        saman::spawn_blocking("urdr-test", move |_b| {
            skuld::wait_until("the requests are queued", 10, || {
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
            h.on_owner()
                .read(move |_| {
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
                // each request is on the channel before the next is made: the order of arrival is the test's
                let mut tasks = Vec::new();
                for (n, (handle, name)) in [(&bg, "b1"), (&h, "i1"), (&bg, "b2"), (&h, "i2")]
                    .into_iter()
                    .enumerate()
                {
                    tasks.push(noting(handle, &order, name));
                    queued(&h, n + 1).await;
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

    /// The WAL is checkpointed by the sync thread when a write left it past `WAL_SOFT`, never by SQLite inside a commit
    /// (`wal_autocheckpoint` is 0): the thread counts the checkpoints it ran.
    #[test]
    fn the_sync_thread_checkpoints_a_large_wal_not_a_commit() {
        saman::entry(|b| {
            let (_dir, store, h) = open(b);
            saman::block_on_current(async {
                let auto: i64 = h
                    .on_owner()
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
                // the sync thread runs it after the write that crossed the size: a wait for the count, bounded
                let waiting = h.clone();
                saman::spawn_blocking("urdr-test", move |_b| {
                    skuld::wait_until("the sync thread checkpointed", 30, || {
                        (waiting.checkpoints() >= 1).then_some(())
                    });
                })
                .await
                .unwrap();
                saman::spawn_blocking("urdr-test", move |_b| store.shutdown())
                    .await
                    .unwrap();
            })
        })
        .unwrap();
    }

    /// A request is answered inside this bound or the test fails: the bound is a fail-safe, as no request waits.
    const ANSWER: std::time::Duration = std::time::Duration::from_secs(10);

    /// A write that holds the owner thread, as a commit that the disk holds does: until the sender is used.
    async fn hold_write(
        h: &Handle,
    ) -> (std::sync::mpsc::Sender<()>, saman::Task<crate::Result<()>>) {
        let (held, holding) = std::sync::mpsc::channel::<()>();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let h2 = h.clone();
        let job = saman::spawn("urdr-test", async move {
            h2.write(move |_| {
                saman::delivered(held.send(()), "test: the write started");
                // the store's own thread: no runtime owns it, so it takes a token of its own
                saman::entry(|b| saman::recv(b, &released))
                    .unwrap()
                    .expect("the test releases the write");
                Ok(())
            })
            .await
        });
        saman::spawn_blocking("urdr-test", move |b| saman::recv(b, &holding).unwrap())
            .await
            .unwrap();
        (release, job)
    }

    /// The disk holds a commit of the owner thread: a read still answers, on its own connection, and sees what was
    /// committed before.
    #[test]
    fn a_read_is_answered_while_the_owner_thread_holds_a_write() {
        saman::entry(|b| {
            let (_dir, store, h) = open(b);
            saman::block_on_current(async {
                h.write(|c| Ok(c.execute("insert into t values (x'01')", [])?))
                    .await
                    .unwrap();
                let (release, held) = hold_write(&h).await;
                let answered = stund::real::timeout(
                    ANSWER,
                    h.read(|c| {
                        Ok(c.query_row("select count(*) from t", [], |r| r.get::<_, i64>(0))?)
                    }),
                )
                .await;
                // let go before any assert, so a failure leaves no thread waiting
                release.send(()).unwrap();
                held.await.unwrap().unwrap();
                assert_eq!(
                    answered
                        .expect("the read waited for the held write")
                        .unwrap(),
                    1
                );
                saman::spawn_blocking("urdr-test", move |_b| store.shutdown())
                    .await
                    .unwrap();
            })
        })
        .unwrap();
    }

    /// A read of the read lane that has not ended is named with its code line and its age; one that ended is gone. A read
    /// of the owner thread is not a lane read, and is not listed.
    #[test]
    fn a_read_that_holds_its_snapshot_is_named_with_its_line() {
        saman::entry(|b| {
            let (_dir, _store, h) = open(b);
            saman::block_on_current(async {
                assert!(h.held_readers_over(std::time::Duration::ZERO).is_empty());
                let (started, running) = std::sync::mpsc::channel::<()>();
                let (release, released) = std::sync::mpsc::channel::<()>();
                let h2 = h.clone();
                let job = saman::spawn("urdr-test", async move {
                    h2.read(move |_| {
                        saman::delivered(started.send(()), "test: the read started");
                        saman::entry(|b| saman::recv(b, &released))
                            .unwrap()
                            .expect("the test releases the read");
                        Ok(())
                    })
                    .await
                });
                saman::spawn_blocking("urdr-test", move |b| saman::recv(b, &running).unwrap())
                    .await
                    .unwrap();
                let held = h.held_readers_over(std::time::Duration::ZERO);
                assert_eq!(held.len(), 1, "{held:?}");
                assert!(held[0].label.contains("thread.rs:"), "{held:?}");
                // the limit of the status: this read has not run for it yet
                assert!(h.held_readers().is_empty());
                saman::delivered(release.send(()), "test: release the read");
                job.await.unwrap().unwrap();
                assert!(h.held_readers_over(std::time::Duration::ZERO).is_empty());
            });
        })
        .unwrap();
    }

    /// The sync thread is held (the disk's flush does not end): the owner thread goes on with writes, and a read answers.
    #[test]
    fn a_held_flush_stops_no_write_and_no_read() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let spec = StoreSpec {
                path: dir.path().join("l.db"),
                mode: Mode::ReadWrite { file_mode: 0o600 },
                schema: Some(&LANES),
            };
            let (release, gate) = std::sync::mpsc::channel::<()>();
            // the first checkpoint takes the receiver out and waits on it; a later one finds none and goes on
            let gate = Arc::new(Mutex::new(Some(gate)));
            let before: Before = Arc::new(move || {
                let Some(rx) = saman::lock(&gate).take() else {
                    return;
                };
                // the sync thread: no runtime owns it, so it takes a token of its own
                saman::entry(|b| {
                    // a bound on a failure only: the test lets the flush go as soon as it has looked
                    saman::delivered(
                        saman::recv_timeout(b, &rx, std::time::Duration::from_secs(60)).map(|_| ()),
                        "test: the flush's release",
                    );
                })
                .unwrap();
            });
            let (store, h) = Store::spawn_tuned(b, spec, Limits::DEFAULT, Some(before)).unwrap();
            saman::block_on_current(async {
                async fn big(h: &Handle) -> crate::Result<usize> {
                    h.write(|c| Ok(c.execute("insert into t values (zeroblob(1048576))", [])?))
                        .await
                }
                // the WAL passes its soft size: a checkpoint is asked of the held sync thread
                // each warm-up write is bounded too: a write held by the flush fails the test here
                for _ in 0..6 {
                    stund::real::timeout(ANSWER, big(&h))
                        .await
                        .expect("a write waited for the held flush")
                        .unwrap();
                }
                let more = stund::real::timeout(ANSWER, big(&h)).await;
                let read = stund::real::timeout(
                    ANSWER,
                    h.read(|c| {
                        Ok(c.query_row("select count(*) from t", [], |r| r.get::<_, i64>(0))?)
                    }),
                )
                .await;
                // every later wait of the flush ends at once
                drop(release);
                assert!(more.is_ok(), "a write waited for the held flush");
                assert_eq!(read.expect("a read waited for the held flush").unwrap(), 7);
                saman::spawn_blocking("urdr-test", move |_b| store.shutdown())
                    .await
                    .unwrap();
            })
        })
        .unwrap();
    }
}

#[cfg(test)]
mod pressure_tests {
    //! The store thread's pressure: it measures its own commits, the age and the depth of its background requests, and is
    //! the one writer of what it publishes.
    //!
    //! test-pattern: handshake (C): the thread feeds the gauge after it has answered a request, so each wait is on the
    //! reading itself (`skuld::wait_until`, bounded), never on a sleep.

    use super::*;
    use crate::Schema;
    use crate::pressure::{Pressure, PressureWhy};

    static PRESSURE: Schema = Schema::once("p.db", || "create table t(x);".into());

    fn spec(dir: &std::path::Path) -> StoreSpec {
        StoreSpec {
            path: dir.join("p.db"),
            mode: Mode::ReadWrite { file_mode: 0o600 },
            schema: Some(&PRESSURE),
        }
    }

    /// Until the reading of H is one that WHAT accepts (at most 10 s).
    async fn until(h: &Handle, what: &'static str, accept: fn(Reading) -> bool) {
        let h = h.clone();
        saman::spawn_blocking("urdr-test", move |_b| {
            skuld::wait_until(what, 10, || accept(h.pressure()).then_some(()));
        })
        .await
        .unwrap();
    }

    /// A commit past the limit is `Elevated` with its reason, the watch is told, an interactive read is no evidence, and a
    /// restart starts `Normal` and unmeasured again (the state is never stored).
    #[test]
    fn a_slow_commit_raises_the_pressure_and_a_restart_starts_normal() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let limits = Limits {
                commit_slow: Duration::ZERO,
                commit_stall: Duration::from_secs(3600),
                ..Limits::DEFAULT
            };
            let (store, h) = Store::spawn_with(b, spec(dir.path()), limits).unwrap();
            // the owner thread's own queue is what these tests judge: a read on a reader thread never queues there
            let h = h.on_owner();
            saman::block_on_current(async {
                let rx = h.pressure_watch();
                h.read(|_| Ok(())).await.unwrap();
                assert_eq!(h.pressure(), Reading::UNSEEN, "a read measures no disk");
                h.write(|c| Ok(c.execute("insert into t values (1)", [])?))
                    .await
                    .unwrap();
                until(&h, "the commit raised the pressure", |r| {
                    matches!(
                        r.pressure,
                        Pressure::Elevated {
                            why: PressureWhy::CommitSlow { .. },
                            ..
                        }
                    ) && r.seen_at.is_some()
                })
                .await;
                assert!(rx.has_changed().unwrap(), "the watch was told");
                saman::spawn_blocking("urdr-test", move |_b| store.shutdown())
                    .await
                    .unwrap();
            });
            let (store, h) = Store::spawn_with(b, spec(dir.path()), limits).unwrap();
            assert_eq!(h.pressure(), Reading::UNSEEN, "a restart measures again");
            store.shutdown();
        })
        .unwrap();
    }

    /// A test that waits for a store's work can take the disk's speed out of the judgement: a store told to judge by
    /// limits no disk reaches stays `normal` through commits that its own limits would call slow.
    #[test]
    fn a_store_told_to_judge_by_other_limits_ignores_a_slow_commit() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let slow = Limits {
                commit_slow: Duration::ZERO,
                commit_stall: Duration::from_secs(3600),
                ..Limits::DEFAULT
            };
            let (store, h) = Store::spawn_with(b, spec(dir.path()), slow).unwrap();
            let h = h.on_owner();
            saman::block_on_current(async {
                h.observe(Event::JudgeBy(Limits::never_moved()))
                    .await
                    .unwrap();
                for _ in 0..4 {
                    h.write(|c| Ok(c.execute("insert into t values (1)", [])?))
                        .await
                        .unwrap();
                }
                // the thread has fed the earlier writes before it takes this request
                h.read(|_| Ok(())).await.unwrap();
                let reading = h.pressure();
                assert!(reading.seen_at.is_some(), "the commits were measured");
                assert_eq!(reading.pressure, Pressure::Normal, "{reading:?}");
            });
            store.shutdown();
        })
        .unwrap();
    }

    /// A store the hub made a publisher gives each move of its pressure as one change on the bus, with the reason and
    /// the time; a commit that leaves the pressure where it is publishes nothing; before the first move there is no fact.
    #[test]
    fn a_store_publishes_each_move_of_its_pressure_once_on_the_bus() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let limits = Limits {
                commit_slow: Duration::ZERO,
                commit_stall: Duration::from_secs(3600),
                ..Limits::DEFAULT
            };
            let (store, h) = Store::spawn_with(b, spec(dir.path()), limits).unwrap();
            let bus = straumr::Bus::new(straumr::Limits::default());
            let folder = dir
                .path()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let id = straumr::StoreId::from(format!("store-pressure/{folder}/p.db").as_str());
            let h = h.on_owner();
            saman::block_on_current(async {
                h.publish_pressure(&bus);
                h.publish_pressure(&bus);
                assert!(bus.last(&id).is_none(), "nothing moved yet");
                for _ in 0..4 {
                    h.write(|c| Ok(c.execute("insert into t values (1)", [])?))
                        .await
                        .unwrap();
                }
                // the thread has fed the earlier writes before it takes this request
                h.read(|_| Ok(())).await.unwrap();
                let last = bus.last(&id).expect("the pressure moved once");
                assert_eq!(last.version, 1, "four slow commits are one move");
                let straumr::Delta::Pressure {
                    store: file,
                    state,
                    why,
                    at_ms,
                } = last.delta
                else {
                    panic!("{:?}", last.delta);
                };
                assert_eq!(file, format!("{folder}/p.db"));
                assert_eq!(state, "elevated");
                assert!(why.is_some_and(|w| w.contains("commits take")));
                assert!(at_ms > 0);
            });
            store.shutdown();
        })
        .unwrap();
    }

    /// A background request that the thread takes is evidence of its queue (its age); an interactive one is not.
    #[test]
    fn a_background_request_reports_how_long_it_waited() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let limits = Limits {
                queue_slow: Duration::ZERO,
                ..Limits::DEFAULT
            };
            let (store, h) = Store::spawn_with(b, spec(dir.path()), limits).unwrap();
            let h = h.on_owner();
            saman::block_on_current(async {
                h.read(|_| Ok(())).await.unwrap();
                assert_eq!(h.pressure().pressure, Pressure::Normal);
                h.background().read(|_| Ok(())).await.unwrap();
                until(&h, "the age raised the pressure", |r| {
                    matches!(r.pressure.why(), Some(PressureWhy::QueueAge { .. }))
                })
                .await;
                saman::spawn_blocking("urdr-test", move |_b| store.shutdown())
                    .await
                    .unwrap();
            })
        })
        .unwrap();
    }

    /// Requests that fill the background lane saturate the store (producers wait for room).
    #[test]
    fn a_full_background_lane_saturates_the_store() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let limits = Limits {
                depth_full: 2,
                ..Limits::DEFAULT
            };
            let (store, h) = Store::spawn_with(b, spec(dir.path()), limits).unwrap();
            let h = h.on_owner();
            saman::block_on_current(async {
                let bg = h.background();
                // one request holds the thread; two more wait behind it on the background lane
                let (held, holding) = std::sync::mpsc::channel::<()>();
                let (release, released) = std::sync::mpsc::channel::<()>();
                let first = {
                    let bg = bg.clone();
                    saman::spawn("urdr-test", async move {
                        bg.read(move |_| {
                            saman::delivered(held.send(()), "test: the job started");
                            // the store's own thread: no runtime owns it, so it takes a token of its own
                            saman::entry(|b| saman::recv(b, &released))
                                .unwrap()
                                .expect("the test releases the job");
                            Ok(())
                        })
                        .await
                    })
                };
                saman::spawn_blocking("urdr-test", move |b| saman::recv(b, &holding).unwrap())
                    .await
                    .unwrap();
                let waiting: Vec<_> = (0..2)
                    .map(|_| {
                        let bg = bg.clone();
                        saman::spawn("urdr-test", async move { bg.read(|_| Ok(())).await })
                    })
                    .collect();
                let hq = h.clone();
                saman::spawn_blocking("urdr-test", move |_b| {
                    skuld::wait_until("both wait", 10, || (hq.queued() == 2).then_some(()));
                })
                .await
                .unwrap();
                release.send(()).unwrap();
                first.await.unwrap().unwrap();
                for t in waiting {
                    t.await.unwrap().unwrap();
                }
                until(&h, "a full lane saturated the store", |r| {
                    matches!(
                        r.pressure,
                        Pressure::Saturated {
                            why: PressureWhy::BackgroundFull,
                            ..
                        }
                    )
                })
                .await;
                saman::spawn_blocking("urdr-test", move |_b| store.shutdown())
                    .await
                    .unwrap();
            })
        })
        .unwrap();
    }

    /// The pressure reads the frames that no checkpoint has copied back, not the size of the WAL file: a file that a
    /// checkpoint left large (SQLite cuts it to `journal_size_limit`, not to nothing) with no frame pending is `normal`,
    /// and a write after it asks for no checkpoint.
    ///
    /// The verdict is the WAL's alone, so it is the same on any disk: the file is made large by its length (a sparse
    /// extension, no 70 MiB write), the limits of a commit's time and a request's age are out of reach (the real WAL
    /// limits stay), and a slow commit is forced by an event to show that the disk's speed decides nothing here (a loaded
    /// disk once made the small commit that cuts the log take 4.4 s, and the old test read `saturated` for it).
    #[test]
    fn a_large_wal_file_with_no_frame_pending_reads_normal_and_asks_for_no_checkpoint() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let hour = Duration::from_secs(3600);
            let limits = Limits {
                commit_slow: hour,
                commit_stall: hour,
                queue_slow: hour,
                ..Limits::DEFAULT
            };
            let (store, h) = Store::spawn_with(b, spec(dir.path()), limits).unwrap();
            let h = h.on_owner();
            saman::block_on_current(async {
                // one small write makes the WAL file; its length is then set past `wal_hard` and `journal_size_limit`
                h.write(|c| Ok(c.execute("insert into t values (0)", [])?))
                    .await
                    .unwrap();
                let wal = dir.path().join("p.db-wal");
                let file = eitri::open_existing(b, &wal).unwrap();
                file.set_len(72 << 20).unwrap();
                assert_eq!(file.metadata().unwrap().len(), 72 << 20);
                // the gauge judges again, as the hub's does after a restart: the file is over `wal_hard`
                h.observe(Event::JudgeBy(limits)).await.unwrap();
                h.write(|c| Ok(c.execute("insert into t values (1)", [])?))
                    .await
                    .unwrap();
                // a slow disk, forced: a commit that took 4.4 s
                h.observe(Event::Commit(Duration::from_millis(4470)))
                    .await
                    .unwrap();
                h.read(|_| Ok(())).await.unwrap();
                let reading = h.pressure();
                assert_eq!(reading.pressure, Pressure::Normal, "{reading:?}");
                assert_eq!(h.checkpoints(), 0, "a small write asks for no checkpoint");
                saman::spawn_blocking("urdr-test", move |_b| store.shutdown())
                    .await
                    .unwrap();
            })
        })
        .unwrap();
    }

    /// Frames that wait for a checkpoint past the limit still raise `checkpoint-behind`.
    #[test]
    fn pending_frames_past_the_limit_raise_checkpoint_behind() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let limits = Limits {
                wal_warn: 1 << 20,
                wal_hard: 2 << 20,
                ..Limits::DEFAULT
            };
            let (store, h) = Store::spawn_with(b, spec(dir.path()), limits).unwrap();
            let h = h.on_owner();
            saman::block_on_current(async {
                // 3 MiB: past the hard limit and under `WAL_SOFT`, so no checkpoint runs
                h.write(|c| Ok(c.execute("insert into t values (zeroblob(3145728))", [])?))
                    .await
                    .unwrap();
                until(&h, "the pending frames saturated the store", |r| {
                    matches!(
                        r.pressure,
                        Pressure::Saturated {
                            why: PressureWhy::CheckpointBehind { .. },
                            ..
                        }
                    )
                })
                .await;
                assert_eq!(h.checkpoints(), 0);
                saman::spawn_blocking("urdr-test", move |_b| store.shutdown())
                    .await
                    .unwrap();
            })
        })
        .unwrap();
    }
}

#[cfg(test)]
mod hold_tests {
    //! test-pattern: pure (a gauge, a watch, a queue and a clock the test moves; no store thread, no disk): the state's hold
    //! and the one deadline that ends it.
    use super::*;
    use crate::pressure::Pressure;

    /// The lost wakeup of a hold: a store saturates, its checkpoint report (calm) comes two seconds later inside the hold,
    /// and nothing else happens. The deadline at the hold's end tells the thread, and the state falls to `normal`.
    #[test]
    fn a_calm_report_inside_the_hold_ends_the_state_at_the_holds_end_with_no_other_event() {
        let clock = stund::Manual::default();
        let _on = clock.on_this_thread();
        saman::block_on_current(async {
            let limits = Limits::DEFAULT;
            let mut gauge = Gauge::new(limits);
            let (tx_reading, rx_reading) = watch::channel(Reading::UNSEEN);
            let (tx, mut rx) = mpsc::channel::<Job>(8);
            let publish = |gauge: &Gauge| {
                tx_reading.send_replace(gauge.reading());
            };
            let settler = saman::spawn("urdr-test", settle_loop(rx_reading, tx.downgrade()));
            let settle = async || {
                for _ in 0..8 {
                    tokio::task::yield_now().await;
                }
            };
            // t = 0: the WAL is behind
            gauge.observe(Instant::ORIGIN + clock.elapsed(), Event::Wal(80 << 20));
            publish(&gauge);
            settle().await;
            assert_eq!(clock.sleepers(), 0, "no fall waits yet");
            // t = 2 s: the checkpoint's report, calm
            clock.advance(Duration::from_secs(2));
            assert!(!gauge.observe(Instant::ORIGIN + clock.elapsed(), Event::Checkpointed(0)));
            publish(&gauge);
            settle().await;
            assert_eq!(clock.sleepers(), 1, "the one deadline is armed");
            assert!(matches!(
                gauge.reading().pressure,
                Pressure::Saturated { .. }
            ));
            assert!(rx.try_recv().is_err(), "nothing yet");
            // t = 10 s: the hold ends, and no other event came
            clock.advance(Duration::from_secs(8));
            settle().await;
            let Ok(Job::Settle) = rx.try_recv() else {
                panic!("the deadline did not tell the thread");
            };
            assert!(gauge.observe(Instant::ORIGIN + clock.elapsed(), Event::Settle));
            publish(&gauge);
            assert_eq!(gauge.reading().pressure, Pressure::Normal);
            drop(tx);
            drop(settler);
        });
    }

    /// Every waiter on the gauge wakes on its watch, whatever event moved the state: the fall at the hold's end (an event
    /// of the deadline, not of a checkpoint or a commit) is published to the same watch that tier 2 and the merges wait on.
    #[test]
    fn the_fall_at_the_holds_end_wakes_the_waiters_on_the_watch() {
        let clock = stund::Manual::default();
        let _on = clock.on_this_thread();
        let (tx_reading, mut rx_reading) = watch::channel(Reading::UNSEEN);
        let out = Out {
            watch: tx_reading,
            name: "code/ab.db".into(),
            bus: Arc::default(),
            held: crate::readers::Log::new("code/ab.db".into()),
        };
        let mut gauge = Gauge::new(Limits::DEFAULT);
        feed(&mut gauge, &out, Event::Wal(80 << 20));
        assert!(rx_reading.has_changed().unwrap(), "the rise wakes");
        rx_reading.mark_unchanged();
        // two seconds on: the calm report is inside the hold, the state stays and the pending fall is news
        clock.advance(Duration::from_secs(2));
        feed(&mut gauge, &out, Event::Checkpointed(0));
        assert!(rx_reading.has_changed().unwrap(), "the pending fall wakes");
        rx_reading.mark_unchanged();
        assert!(matches!(
            rx_reading.borrow().pressure,
            crate::pressure::Pressure::Saturated { .. }
        ));
        // the hold's end: only the deadline's event comes, and the watch carries the fall
        clock.advance(Duration::from_secs(8));
        feed(&mut gauge, &out, Event::Settle);
        assert!(rx_reading.has_changed().unwrap(), "the fall wakes");
        assert_eq!(
            rx_reading.borrow().pressure,
            crate::pressure::Pressure::Normal
        );
    }

    /// A report that made progress and leaves more than the soft limit pending asks the next checkpoint at once; one that
    /// copied nothing (a reader holds the log) does not, or the thread would spin.
    #[test]
    fn a_report_asks_the_next_checkpoint_only_when_it_made_progress_and_frames_still_wait() {
        assert!(asks_again(100, WAL_SOFT + 1));
        assert!(!asks_again(100, WAL_SOFT), "at the limit nothing is due");
        assert!(
            !asks_again(0, WAL_SOFT * 10),
            "no progress: a reader holds the log"
        );
        assert!(!asks_again(100, 0));
    }
}
