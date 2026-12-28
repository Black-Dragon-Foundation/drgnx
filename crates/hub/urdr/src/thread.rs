//! The store thread: it owns the connection and runs closures sent over a bounded channel (design 5.2); its body, the
//! one commit loop, is [`crate::serve`].

use crate::disk::Disks;
use crate::keeper::Keeper;
use crate::pressure::{Event, Gauge, Limits, Reading};
use crate::serve::{Ask, Body, Job, Kind, Req, Serve, Then};
use crate::state::{Input, StoreState, Track};
use crate::sync::{Before, Syncer};
use crate::writes::{Acks, Seq, Writes};
use crate::{Connection, Error, Mode, Result, Stopper, StoreSpec};
use saman::owner::ThreadEnd;
use saman::tree::End;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use stund::Instant;
use tokio::sync::{mpsc, oneshot, watch};

/// The bound of a store's queue (an owner that hands over writes reads [`Handle::queued`] against it).
pub const QUEUE: usize = 256;

/// How many background requests wait for the thread at most, the one that runs not counted: a background caller that
/// finds the room taken waits for it (its own backpressure), an interactive caller never does.
pub(crate) const BACKGROUND: usize = 32;

/// The bytes of frames that wait for a checkpoint (the WAL's frames that none has copied back, times the page size) from
/// which the thread checkpoints between two requests (about 1000 pages: SQLite's own automatic threshold, which runs
/// inside the commit that crosses it and so makes that commit, and every request behind it, wait for the disk). The
/// file's size is no measure: a checkpoint leaves it as large as it was.
pub(crate) const WAL_SOFT: u64 = 4 << 20;

/// `journal_size_limit`: the WAL a restart of the log cuts back to this size. It only bounds the file on the disk; the
/// pressure and the checkpoint trigger read the pending frames ([`crate::wal::Frames`]), so a file that stays at this size with
/// nothing pending is calm.
pub(crate) const WAL_LIMIT: i64 = 64 << 20;

/// Whose request it is. The thread takes every waiting interactive request before a background one: a request of the
/// editor, a query or the control plane waits for the one request that runs, never for the work behind it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lane {
    /// What a user waits for (the default of every handle).
    Interactive,
    /// What tier 1, tier 2 and the sweeps write: it yields to the interactive lane ([`Handle::background`]).
    Background,
}

/// Whether a checkpoint's report asks the next checkpoint at once: it copied frames back and more than [`WAL_SOFT`] bytes
/// of frames still wait. A report that copied nothing means a reader holds the log: asking again would only spin, and the
/// next write asks as it always did.
pub(crate) fn asks_again(copied: u64, pending_bytes: u64) -> bool {
    copied > 0 && pending_bytes > WAL_SOFT
}

/// The store thread's one writer of its own pressure: EVENT goes to the GAUGE, the store's own reading is published when
/// the pressure moved (a reading that only got newer wakes nobody), and the store tells its disk its level: the disk's one
/// state is what producers wait on ([`crate::disk`]). A change is one log line.
pub(crate) fn feed(gauge: &mut Gauge, out: &Out, event: Event) {
    let now = Instant::now();
    let mut moved = false;
    out.watch.send_if_modified(|r| {
        moved = gauge.observe(now, event);
        *r = gauge.reading();
        moved
    });
    // every event is a measurement of the disk: the disk's reading is as new as the newest event
    out.member.report(now, gauge.own());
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
pub(crate) struct Out {
    pub(crate) watch: watch::Sender<Reading>,
    /// The store's place on its disk: it says the store's level, and leaves when the thread ends.
    pub(crate) member: crate::disk::Member,
    /// The store's folder and file (`code/ab12.db`): its name in the fact.
    pub(crate) name: String,
    pub(crate) bus: Arc<std::sync::OnceLock<straumr::Volatile>>,
    /// The read lane's record of the reads in flight (the handles' too).
    pub(crate) held: Arc<crate::readers::Log>,
}

/// How many reader threads a writable store has (each owns a read-only connection of its file); a read-only store's
/// [`Mode::ReadOnly`] names its own.
pub const READERS: usize = 2;

/// One read: the reader thread's token and its connection (`&mut`, for a caller that uses a backup or a savepoint).
pub(crate) type ReadJob = Box<dyn FnOnce(&saman::Blocking, &mut Connection) + Send>;

/// A message to a reader thread.
pub(crate) enum ReadMsg {
    /// A read.
    Run(ReadJob),
    Stop,
}

/// The store's read lane: threads that each own a connection of the file that only reads, so a read never waits for a
/// request or a commit of the owner thread (WAL readers and the writer do not block each other). The owner thread ends them.
pub(crate) struct Readers {
    pub(crate) tx: std::sync::mpsc::Sender<ReadMsg>,
    rx: Arc<Mutex<std::sync::mpsc::Receiver<ReadMsg>>>,
    threads: Vec<std::thread::JoinHandle<()>>,
    /// How many threads the lane has once its file is open.
    n: usize,
    /// Where each read is recorded while it runs.
    reads: crate::running::Reads,
}

impl Readers {
    /// N threads on read-only connections of PATH (opened here, so a failure is the caller's); each read is recorded in
    /// READS while it runs.
    pub(crate) fn start(
        path: &std::path::Path,
        n: usize,
        reads: crate::running::Reads,
    ) -> Result<Readers> {
        let mut lane = Readers::deferred(n, reads);
        lane.threads = lane.threads_on(path)?;
        Ok(lane)
    }

    /// The lane of a store whose file is not there yet (`NotReady(Missing)`): no thread until the open
    /// ([`Readers::restart`]), so a read asked meanwhile waits for the file.
    pub(crate) fn deferred(n: usize, reads: crate::running::Reads) -> Readers {
        let (tx, rx) = std::sync::mpsc::channel::<ReadMsg>();
        Readers {
            tx,
            rx: Arc::new(Mutex::new(rx)),
            threads: Vec::new(),
            n,
            reads,
        }
    }

    /// The threads end and new ones open the file at PATH (another file stands there, or the file is there now): the
    /// channel stays, so a read asked meanwhile waits for the new threads.
    pub(crate) fn restart(&mut self, b: &saman::Blocking, path: &std::path::Path) -> Result<()> {
        self.stop(b);
        self.threads = self.threads_on(path)?;
        Ok(())
    }

    /// The threads end and their connections close; the channel stays, so a read asked meanwhile waits for the next
    /// threads ([`Readers::restart`]).
    pub(crate) fn stop(&mut self, b: &saman::Blocking) {
        for _ in 0..self.threads.len() {
            saman::delivered(self.tx.send(ReadMsg::Stop), "urdr readers stop");
        }
        for t in self.threads.drain(..) {
            if saman::join(b, t).is_err() {
                tracing::warn!("a urdr reader thread panicked");
            }
        }
    }

    /// The lane's reader threads, each on a read-only connection of PATH.
    fn threads_on(&self, path: &std::path::Path) -> Result<Vec<std::thread::JoinHandle<()>>> {
        let mut threads = Vec::new();
        for _ in 0..self.n {
            // `mode=ro`: the owner thread is the store's one writer, and a `read` that writes fails with the error that
            // names it (it belongs on `write`, or on `on_owner` when it needs the owner connection)
            let mut conn = crate::open::open_readonly(path)?;
            let (rx, reads) = (self.rx.clone(), self.reads.clone());
            let path = path.to_path_buf();
            let thread = saman::spawn_thread("urdr-read", move |b| {
                mark_own_thread();
                loop {
                    // one reader waits for the next message; the others wait for the lock
                    let msg = saman::recv(b, &saman::lock(&rx));
                    match msg {
                        Ok(ReadMsg::Run(job)) => {
                            // to the end of the arm: until the connection has no state of the file any more
                            let _runs = reads.begin();
                            job(b, &mut conn);
                            // a read that left its connection inside a transaction holds a snapshot that would block
                            // the checkpoints: the connection is closed and a fresh one takes its place
                            if !conn.is_autocommit() {
                                match crate::open::open_readonly(&path) {
                                    Ok(fresh) => conn = fresh,
                                    Err(e) => {
                                        tracing::warn!("a urdr reader cannot reopen its file: {e}");
                                        break;
                                    }
                                }
                            }
                        }
                        Ok(ReadMsg::Stop) | Err(_) => break,
                    }
                }
                drop(conn);
            })
            .map_err(|e| Error::Io(std::io::Error::other(e.to_string())))?;
            threads.push(thread);
        }
        Ok(threads)
    }

    /// Every read asked so far runs, then the threads end and their connections close.
    pub(crate) fn end(self, b: &saman::Blocking) {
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

/// F on a reader thread of the lane READS, recorded in HELD while it runs (ROOM, when there is one, is held until it has
/// run). The one send of a read to a lane: a store's handle and an owned file's [`crate::ReadLane`] both use it.
pub(crate) async fn lane_read<R: Send + 'static>(
    reads: &std::sync::mpsc::Sender<ReadMsg>,
    held: &Arc<crate::readers::Log>,
    room: Option<tokio::sync::OwnedSemaphorePermit>,
    at: &'static std::panic::Location<'static>,
    f: impl FnOnce(&saman::Blocking, &mut Connection) -> Result<R> + Send + 'static,
) -> Result<R> {
    let (reply, answer) = oneshot::channel();
    let held = Arc::clone(held);
    let label = format!("{}:{}", at.file(), at.line());
    let run = Box::new(move |b: &saman::Blocking, conn: &mut Connection| {
        let _room = room;
        let held = held.begin(label);
        let out = catch_unwind(AssertUnwindSafe(|| f(b, conn)));
        // the read is no longer in flight when its caller has the answer
        drop(held);
        saman::delivered(
            reply.send(out.unwrap_or(Err(Error::Panicked))),
            "urdr read reply",
        );
    });
    reads.send(ReadMsg::Run(run)).map_err(|_| Error::Closed)?;
    answer.await.map_err(|_| Error::Closed)?
}

/// FOLDER, or the nearest folder above it that is there (a store's folder that is not made yet is on that disk).
fn nearest_folder<'p>(b: &saman::Blocking, folder: &'p std::path::Path) -> &'p std::path::Path {
    let mut at = folder;
    loop {
        if eitri::fs::metadata(b, at).is_ok_and(|m| m.is_dir()) {
            return at;
        }
        match at.parent().filter(|p| !p.as_os_str().is_empty()) {
            Some(up) => at = up,
            None => return std::path::Path::new("."),
        }
    }
}

/// The name of the store thread of the file at PATH, `urdr:<file name>`: a thread list or a stack names the file.
pub(crate) fn thread_name(path: &std::path::Path) -> String {
    format!(
        "urdr:{}",
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    )
}

/// The store's folder and file (`code/ab12.db`): its name in the pressure's fact.
pub(crate) fn name_of(path: &std::path::Path) -> String {
    let part = |p: Option<&std::ffi::OsStr>| {
        p.map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    match path.parent().and_then(std::path::Path::file_name) {
        Some(dir) => format!("{}/{}", part(Some(dir)), part(path.file_name())),
        None => part(path.file_name()),
    }
}

/// What the store thread runs now: where its request came from and since when.
pub(crate) type Running = Arc<Mutex<Option<(&'static std::panic::Location<'static>, Instant)>>>;

/// Owns the store thread. `shutdown` ends it and waits (a blocking call: off the runtime). A drop without it asks the
/// thread to end; the drop of the last of the store and its handles also joins the thread when it is not on a runtime's
/// thread or on one of the store's own threads, so the file's lease is free when that drop returns ([`Ends`]). Pending
/// requests fail with `Error::Closed`.
pub struct Store {
    /// The thread's end and the store's state, shared with every handle: the last of them to go ends the thread.
    ends: Arc<Ends>,
    /// The thread's heartbeat (see [`Store::beat`]).
    beat: Arc<saman::beat::Beat>,
    /// What the thread runs now, for a close that does not end in its bound.
    running: Running,
}

/// The store thread's end and the store's state: one per store, held by the store and by each of its handles. When the
/// last of them goes, the thread is ended and joined there, unless that drop runs on a runtime's thread (it must not
/// block) or on one of the store's own threads (it would wait for itself): then the thread's own drop reports once and
/// asks, and the lease goes when the thread ends.
pub(crate) struct Ends {
    /// The thread and its end: the ask, the thread's own end signal, the join.
    thread: Mutex<ThreadEnd>,
    /// The store's state: its thread writes it; the close gives only `Stuck` and `Panicked`, through the same transition.
    track: Track,
}

std::thread_local! {
    /// Whether this thread is one of a store's own (its owner thread, a reader, the sync thread): a drop there never
    /// joins the store thread.
    static OWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Mark the calling thread as one of a store's own threads ([`Ends`]).
pub(crate) fn mark_own_thread() {
    OWN.with(|own| own.set(true));
}

impl Drop for Ends {
    fn drop(&mut self) {
        let thread = self
            .thread
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if tokio::runtime::Handle::try_current().is_ok() || OWN.with(std::cell::Cell::get) {
            // the thread's own drop reports (once) and asks; the lease goes when the thread ends
            return;
        }
        if thread.end_unbounded() == End::Panicked {
            tracing::warn!("the urdr store thread panicked outside a request");
            self.track.transition(Input::Panicked);
        }
    }
}

/// Held by the store thread's body: when the thread unwinds from a panic, the store's state is `Ended(Panicked)` through
/// its one transition, and the owner is woken to read it. A quiet end writes nothing here (the thread wrote `Closed`).
struct PanicEnd {
    track: Track,
    wake: Option<crate::writes::OnAcks>,
}

impl Drop for PanicEnd {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            return;
        }
        tracing::error!("the urdr store thread panicked: the store has ended");
        self.track.transition(Input::Panicked);
        if let Some(wake) = &self.wake
            && std::panic::catch_unwind(std::panic::AssertUnwindSafe(wake.as_ref())).is_err()
        {
            tracing::warn!("a store's owner wake panicked");
        }
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        // the owner's drop ends the thread: a handle left is served `Error::Closed`, and the last of them joins it
        let thread = saman::lock(&self.ends.thread);
        if !thread.ended() {
            thread.ask();
        }
    }
}

/// How a store opens: what [`Store::spawn_in`] takes besides the file.
pub(crate) struct Opts<'a> {
    pub(crate) limits: Limits,
    /// What the sync thread runs ahead of each checkpoint (a test holds the thread).
    pub(crate) before: Option<Before>,
    /// The disks the store joins (none: a private one).
    pub(crate) disks: Option<&'a Disks>,
    /// The threads of the read lane (none: the mode's).
    pub(crate) readers: Option<usize>,
    pub(crate) health: saman::beat::Health,
    pub(crate) writes: Writes,
}

impl Opts<'_> {
    pub(crate) fn standard() -> Opts<'static> {
        Opts {
            limits: Limits::standard(),
            before: None,
            disks: None,
            readers: None,
            health: saman::beat::Health::Shown,
            writes: Writes::default(),
        }
    }
}

/// A thread's beat named NAME, whose stall means HEALTH for the hub: the owner that opens the store knows its place in
/// the hub (`Health::Service` for a store whose stall stops the hub's work, `Health::Shown` for the others) and gives it
/// at the open, so the beat says so from the open on.
pub(crate) fn beat_of(name: &'static str, health: saman::beat::Health) -> Arc<saman::beat::Beat> {
    saman::beat::Beat::new(name, &["request", "commit", "open"], BUDGET, health)
}

/// The label of a `COMMIT` in the beat (see [`beat_of`]).
pub(crate) const COMMIT: usize = 1;

/// The label of a store's open (its file, a schema step and the backup before it) in the beat (see [`beat_of`]).
const OPEN: usize = 2;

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

/// The opens of the process so far: what makes the versions of two opens of one file unlike.
static OPENS: AtomicU64 = AtomicU64::new(0);

/// The version of a store's file in this process ([`Handle::version`]): the open it belongs to and the commits since. The
/// versions of two opens say nothing about each other, so neither reaches the other.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Version {
    open: u64,
    commits: u64,
}

impl Version {
    /// The version of the open numbered OPEN after COMMITS commits, for a test of what keeps values by version.
    pub const fn of(open: u64, commits: u64) -> Version {
        Version { open, commits }
    }

    /// Whether what was read at SELF holds every commit that NOW counts.
    pub const fn reaches(self, now: Version) -> bool {
        self.open == now.open && self.commits >= now.commits
    }
}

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
    /// The store's read lane.
    reads: Option<std::sync::mpsc::Sender<ReadMsg>>,
    /// Whether `read` goes to the read lane; [`Handle::on_owner`] turns it off.
    pooled: bool,
    /// How many checkpoints the thread has run (a fact for `doctor`).
    checkpoints: Arc<std::sync::atomic::AtomicU64>,
    /// This open of the store, unlike each other one of the process ([`Version`]).
    open: u64,
    /// How many times the file changed since the store opened ([`Handle::version`]).
    version: Arc<std::sync::atomic::AtomicU64>,
    /// Who the store's thread tells of each change ([`Handle::on_commit`]).
    commits: crate::serve::Commits,
    /// The reads of the read lane that run now ([`Handle::held_readers`]).
    held: Arc<crate::readers::Log>,
    /// What the store's own thread says of its work ([`Handle::own_pressure`]): the thread is its one writer.
    own: watch::Receiver<Reading>,
    /// What the store's disk says ([`Handle::pressure`]): the disk's state, shared by every store on it (`urdr::disk`).
    pressure: crate::pressure::Watch,
    /// The way to give the disk's fact a bus, with no share in the disk's life.
    disk: crate::disk::Viewer,
    /// The thread's owner of its pressure fact on the bus, once the hub gives a bus ([`Handle::publish_pressure`]).
    sink: Arc<std::sync::OnceLock<straumr::Volatile>>,
    /// The store's folder and file (`code/ab12.db`): the name of its fact.
    name: Arc<str>,
    /// The last write's number, and the lock that makes the order of the numbers the order of the queue.
    seq: Arc<Mutex<Seq>>,
    /// The store's acks: its thread is the one writer.
    acks: Acks,
    /// The store's state.
    state: watch::Receiver<StoreState>,
    /// The posts and handed-over writes the full queue refused ([`Handle::dropped_posts`]).
    dropped: Arc<AtomicU64>,
    /// The thread's end, shared with the store: the last of the store and its handles to go ends it ([`Ends`]).
    _ends: Arc<Ends>,
}

impl Store {
    /// Open the file (migrating a read-write one) on the caller, then move the connection to its own thread.
    pub fn spawn(b: &saman::Blocking, spec: StoreSpec) -> Result<(Store, Handle)> {
        Store::spawn_with(b, spec, Limits::standard())
    }

    /// [`Store::spawn`] judging its pressure by LIMITS (a test's small numbers).
    pub(crate) fn spawn_with(
        b: &saman::Blocking,
        spec: StoreSpec,
        limits: Limits,
    ) -> Result<(Store, Handle)> {
        Store::spawn_tuned(b, spec, limits, None)
    }

    /// [`Store::spawn`] on the disks of DISKS: the store shares its disk's one pressure with every store that DISKS holds
    /// on the same device (the hub makes one `Disks` and opens every store on it). [`Store::spawn`] makes a private
    /// `Disks`, on which the store is alone. HEALTH is what a stall of the store means for the hub (its beat's class,
    /// from the open on): `Health::Service` for a store whose stall stops the hub's work, else `Health::Shown`.
    pub fn spawn_on(
        b: &saman::Blocking,
        spec: StoreSpec,
        disks: &Disks,
        health: saman::beat::Health,
    ) -> Result<(Store, Handle)> {
        Store::spawn_in(
            b,
            spec,
            Opts {
                disks: Some(disks),
                health,
                ..Opts::standard()
            },
        )
    }

    /// [`Store::spawn_on`] for a store whose owner says how it commits (WRITES: what a failed write does, the group limit,
    /// the publish hook).
    pub fn spawn_writes(
        b: &saman::Blocking,
        spec: StoreSpec,
        disks: &Disks,
        health: saman::beat::Health,
        writes: Writes,
    ) -> Result<(Store, Handle)> {
        Store::spawn_in(
            b,
            spec,
            Opts {
                disks: Some(disks),
                health,
                writes,
                ..Opts::standard()
            },
        )
    }

    /// [`Store::spawn_on`] with READERS threads on the read lane (at least one), for a store whose readers run long and
    /// many at once (Hrafn's queries): the number is the owner's data, never a literal at the call.
    pub fn spawn_readers(
        b: &saman::Blocking,
        spec: StoreSpec,
        disks: &Disks,
        readers: usize,
    ) -> Result<(Store, Handle)> {
        Store::spawn_in(
            b,
            spec,
            Opts {
                disks: Some(disks),
                readers: Some(readers.max(1)),
                ..Opts::standard()
            },
        )
    }

    /// [`Store::spawn_with`] with BEFORE, which the sync thread runs ahead of each checkpoint (a test holds the thread).
    pub(crate) fn spawn_tuned(
        b: &saman::Blocking,
        spec: StoreSpec,
        limits: Limits,
        before: Option<Before>,
    ) -> Result<(Store, Handle)> {
        Store::spawn_in(
            b,
            spec,
            Opts {
                limits,
                before,
                ..Opts::standard()
            },
        )
    }

    /// The one open: OPTS' disks (none: a private one, with the limits' hold) say which disk the store joins; its health
    /// is the class of the store's beat; its writes say how the store commits. A writable store takes the file's lease
    /// (`<file>.writer`) first: a writer of the file in another process refuses it ([`Error::Leased`]), and one of this
    /// process is waited for until its end.
    pub(crate) fn spawn_in(
        b: &saman::Blocking,
        spec: StoreSpec,
        opts: Opts<'_>,
    ) -> Result<(Store, Handle)> {
        let Opts {
            limits,
            before,
            disks,
            readers,
            health,
            writes,
        } = opts;
        let writable = !matches!(spec.mode, Mode::ReadOnly { .. });
        // the store's place on its disk (the device of the file's folder): a store opened with no `Disks` is alone on a
        // private one
        let private;
        let disks = match disks {
            Some(d) => d,
            None => {
                private = Disks::default();
                &private
            }
        };
        // one writer of the file, in this process and in any other: the lease is held until the connection is closed. A
        // store with an opening rule whose file cannot be made yet (its folder is not there) starts `NotReady(Missing)`:
        // its next group (or `open_again`) takes the lease and opens the file (`Serve::reopen`). Why, for the log.
        let mut missing: Option<String> = None;
        let lease = if writable {
            match crate::lease::Lease::take(b, &spec.path) {
                Ok(l) => Some(l),
                Err(e @ Error::Leased { .. }) => return Err(e),
                Err(e) if writes.open.is_some() => {
                    missing = Some(e.to_string());
                    None
                }
                Err(e) => return Err(e),
            }
        } else {
            None
        };
        // the beat exists before the open and is busy in `open` during it: a slow open (a slow disk, a schema step, the
        // backup before it) is the store's stall, judged by its health class (a `Service` store is `degraded`, the hub
        // is not killed); an open that fails drops the beat with it
        let beat = beat_of(spec.schema.map_or("urdr-store", |s| s.file), health);
        beat.busy(OPEN);
        // the drill's slow open (test-hooks)
        #[cfg(feature = "test-hooks")]
        disks.wait_open_hold(Some(&beat));
        let opened = match &missing {
            Some(_) => None,
            None => match crate::serve::open_owner(b, &spec, writes.open.as_ref()) {
                Ok(x) => Some(x),
                Err(e) if writes.open.is_some() => {
                    missing = Some(e.to_string());
                    None
                }
                Err(e) => return Err(e),
            },
        };
        // a store with no file yet holds a stand-in connection that serves nothing (every group opens the file first)
        let (mut conn, outcome) = match opened {
            Some(x) => x,
            None => (crate::open::stand_in()?, None),
        };
        let id = crate::serve::file_id(b, &spec.path);
        // the frames in the log after the last commit: SQLite's WAL hook sets it on this thread, and this thread reads it
        let log = Arc::new(AtomicU64::new(0));
        // the rows each write touches, for the publish hook
        let touched: Option<crate::serve::Touched> =
            writes.publish.as_ref().map(|_| Arc::default());
        // the bytes of a WAL page, for the frames' size
        let page: u64 = if writable && missing.is_none() {
            crate::serve::prepare(&mut conn, &log, touched.as_ref())?
        } else {
            4096
        };
        // one place more than the requests may take: the stop's own ([`ThreadEnd`]'s ask, below)
        let (tx, rx) = mpsc::channel::<Job>(QUEUE + 1);
        // every store reads on connections of its own (a read-only store too: its owner thread only holds the file open);
        // a writable store's WAL is flushed by a thread of its own
        let n = readers.unwrap_or_else(|| spec.mode.readers());
        let readers = Some(match missing {
            Some(_) => Readers::deferred(n, disks.reads().clone()),
            None => Readers::start(&spec.path, n, disks.reads().clone())?,
        });
        let reads = readers.as_ref().map(|r| r.tx.clone());
        // the fault drill's hold of these disks' sync threads (test-hooks)
        #[cfg(feature = "test-hooks")]
        let before = disks.held_before(before);
        let counted = Arc::new(AtomicU64::new(0));
        // the sync thread's start, again after a re-open: its reports go to the store's queue
        let make_syncer: Option<crate::serve::MakeSyncer> = writable.then(|| {
            let (counted, weak, limit) = (counted.clone(), tx.downgrade(), limits.wal_hard);
            let running = disks.reads().clone();
            Box::new(move |path: &std::path::Path| {
                let weak = weak.clone();
                Syncer::start(
                    path,
                    limit,
                    running.clone(),
                    counted.clone(),
                    before.clone(),
                    Box::new(move |ran| {
                        // weak: the report does not keep the thread's queue open
                        if let Some(tx) = weak.upgrade()
                            && tx.try_send(Job::Checkpointed(ran)).is_err()
                        {
                            // the report is lost: the pending count stays high until the next checkpoint's report
                            tracing::debug!(
                                "urdr: a checkpoint's report found the store's queue full"
                            );
                        }
                    }),
                )
            }) as crate::serve::MakeSyncer
        });
        // a store with no file yet starts its sync thread at its open (`Serve::reopen`)
        let syncer = match &make_syncer {
            Some(make) if missing.is_none() => Some(make(&spec.path)?),
            _ => None,
        };
        let running: Running = Arc::default();
        // the open is done: the thread waits for work
        beat.idle();
        let mine = beat.clone();
        let checkpoints = counted;
        let path = spec.path.clone();
        // the store's folder and file (`code/ab12.db`): its name in the pressure's fact
        let name = name_of(&path);
        let (pressure_tx, own) = watch::channel(Reading::UNSEEN);
        let sink = Arc::new(std::sync::OnceLock::new());
        let held = crate::readers::Log::new(name.as_str().into());
        #[cfg(feature = "test-hooks")]
        if let Some(s) = &syncer {
            disks.hold_asks(s.asker());
        }
        let folder = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(std::path::Path::new("."));
        // a folder that is not there yet is on the disk of the nearest one that is
        let member = disks.join(b, nearest_folder(b, folder), &name)?;
        let pressure = member.watch();
        let disk = member.viewer();
        let out = Out {
            member,
            watch: pressure_tx,
            name: name.clone(),
            bus: sink.clone(),
            held: held.clone(),
        };
        let (track, state) = Track::new();
        match &missing {
            Some(why) => {
                tracing::info!(path = %path.display(), "urdr: the store's file cannot be made yet ({why}): it opens at its next group");
                track.transition(Input::Opened(Err(crate::state::NotReady::Missing(
                    why.clone(),
                ))));
            }
            None => track.transition(crate::serve::input_of(outcome.as_ref())),
        }
        let (acks_tx, acks) = watch::channel(0);
        let on_panic = PanicEnd {
            track: track.clone(),
            wake: writes.on_acks.clone(),
        };
        let version = Arc::new(AtomicU64::new(0));
        let open = OPENS.fetch_add(1, Ordering::Relaxed);
        let commits = crate::serve::Commits::default();
        let serve = Serve::new(crate::serve::Parts {
            spec,
            writes,
            writable,
            conn,
            id,
            log: log.clone(),
            touched,
            readers,
            make_syncer,
            track: track.clone(),
            acks: acks_tx,
            running: running.clone(),
            reads: disks.reads().clone(),
            version: version.clone(),
            open,
            commits: commits.clone(),
            lease,
        });
        // the stop's own place in the queue, taken now: a full queue cannot refuse it, and it is sent once
        let place = tx.clone().try_reserve_owned().map_err(|_| Error::Closed)?;
        let place = Mutex::new(Some(place));
        let thread = ThreadEnd::start(
            &thread_name(&path),
            move || {
                if let Some(place) = saman::lock(&place).take() {
                    place.send(Job::Stop);
                }
            },
            move |b| {
                // a panic of a request reads as `Dead`, a quiet end as `Idle`
                let _alive = mine.guard();
                // a panic of the thread itself is its end, written as it unwinds (never found out later by a close)
                let _on_panic = on_panic;
                mark_own_thread();
                // the pressure, the frames that wait for a checkpoint and the sync thread: this thread is their one writer,
                // and a restart starts the pressure `Normal` again
                let keeper = Keeper::new(Gauge::new(limits), out, page, log.clone(), syncer);
                serve.run(b, rx, keeper, &mine);
            },
        )
        .map_err(|e| Error::Io(std::io::Error::other(e.to_string())))?;
        let ends = Arc::new(Ends {
            thread: Mutex::new(thread),
            track,
        });
        let handle = Handle {
            tx,
            writable,
            running: running.clone(),
            lane: Lane::Interactive,
            room: Arc::new(tokio::sync::Semaphore::new(BACKGROUND)),
            reads,
            pooled: true,
            checkpoints,
            open,
            version,
            commits,
            held,
            own,
            pressure,
            disk,
            sink,
            name: name.into(),
            seq: Arc::default(),
            acks,
            state,
            dropped: Arc::default(),
            _ends: ends.clone(),
        };
        Ok((
            Store {
                ends,
                beat,
                running,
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
        saman::lock(&self.ends.thread).stopper()
    }

    /// Stop the thread and wait for it, which closes the connection: the store's end on any thread ([`Ends`] for a drop).
    /// It blocks until the thread has written what was queued before and has ended; it never waits for room in the queue
    /// (so a runtime's thread may call it, as the graph writer's callers do): the stop has its own place there.
    pub fn shutdown(self) {
        if saman::lock(&self.ends.thread).end_unbounded() == End::Panicked {
            tracing::warn!("the urdr store thread panicked outside a request");
            self.ends.track.transition(Input::Panicked);
        }
    }

    /// The store's state now ([`StoreState`]).
    pub fn state(&self) -> StoreState {
        self.ends.track.now()
    }

    /// Stop the thread and wait for its end at most BOUND (real time; a protocol deadline: the hub's stop gives it). The
    /// end, `Ended(Closed)` (or `Ended(Panicked)`), or `Stuck` with what the thread runs: such a thread is left, and the
    /// hub's stop forces its end. Blocking: not for an async worker. What is queued before the stop is written first; the
    /// stop has its own place in the queue, so a full one takes it too, and a `Stuck` thread that goes on ends by it.
    pub fn close(&self, bound: Duration) -> StoreState {
        let end = saman::lock(&self.ends.thread).end(bound);
        match end {
            End::Stuck { after, call } => {
                let (call, since) = match *saman::lock(&self.running) {
                    Some((at, since)) => (format!("{}:{}", at.file(), at.line()), since.elapsed()),
                    None => (call, after),
                };
                self.ends.track.transition(Input::Stuck {
                    since_ms: u64::try_from(since.as_millis()).unwrap_or(u64::MAX),
                    call,
                });
            }
            End::Panicked => self.ends.track.transition(Input::Panicked),
            // the thread's own end gave `Closed` (or an end before it)
            _ => {}
        }
        self.ends.track.now()
    }

    /// The end of a store whose close was `Stuck`, waited for with no bound: `Ended`. Only the forced end's wait calls
    /// it (the process ends first when the thread does not). Blocking: not for an async worker.
    pub fn join(&self) -> StoreState {
        // the thread writes its own end as it ends (`Closed`, or `Panicked` as it unwinds): nothing is read in here
        if saman::lock(&self.ends.thread).end_unbounded() == End::Panicked {
            self.ends.track.transition(Input::Panicked);
        }
        // a thread that ended with neither (it never reached its own end): its own typed end, never read as a panic
        if !self.ends.track.now().is_end() {
            tracing::warn!(
                "the urdr store thread ended after a stuck close with no end of its own"
            );
            self.ends.track.transition(Input::JoinedStuck);
        }
        self.ends.track.now()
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

    /// The version of the file in this process: it goes up with each commit of the store's thread (its one writer), before
    /// a write of that commit is answered. What is made from a read and kept has this version as its key: take the version
    /// first and begin the read after that, so the value is never older than its key. The commits to a file that this
    /// process only reads are another's and are not counted here, so each call then gives a version that nothing reaches:
    /// what is made from such a file is never kept.
    pub fn version(&self) -> Version {
        if !self.writable {
            return Version {
                open: OPENS.fetch_add(1, Ordering::SeqCst),
                commits: 0,
            };
        }
        Version {
            open: self.open,
            commits: self.version.load(Ordering::SeqCst),
        }
    }

    /// How many checkpoints the thread has run between two requests.
    pub fn checkpoints(&self) -> u64 {
        self.checkpoints.load(Ordering::Relaxed)
    }

    /// What the store's disk says now: the pressure of the disk, shared by every store on it, and when a store of the disk
    /// last measured it ([`Reading`]). The disk is the state's one writer (`urdr::disk`); nothing here asks the disk.
    pub fn pressure(&self) -> Reading {
        *self.pressure.borrow()
    }

    /// What this store's own thread says of its own work (its own commits and queue): the store's own reading, for a
    /// status that names the store. Producers wait on [`Handle::pressure`], not on this.
    pub fn own_pressure(&self) -> Reading {
        *self.own.borrow()
    }

    /// A receiver of the disk's readings, for a producer that waits on the pressure: it reads the value
    /// (`borrow_and_update`) before it waits for `changed`, so a change in between is not lost. The receiver is told when
    /// the pressure moves (a report, a leave), never for a reading that only got newer. It closes when the last store of
    /// the disk has ended ([`crate::pressure::calm`] returns then).
    pub fn pressure_watch(&self) -> crate::pressure::Watch {
        self.pressure.clone()
    }

    /// The store's disk: which one it is, its reading and the store that holds it; none once the disk has ended.
    pub fn disk_view(&self) -> Option<crate::disk::DiskView> {
        self.disk.view()
    }

    /// The store's pressure is the fact `store-pressure/<folder>/<file>` on BUS from now on: the store thread publishes one
    /// change for each move of its pressure (never a repeat), as the owner of that fact (made for this run of the hub).
    /// A store whose pressure never leaves `normal` publishes nothing: the fact is absent. Once only; a second call
    /// changes nothing.
    pub fn publish_pressure(&self, bus: &straumr::Bus) {
        // the read lane's fact (`store-readers/<name>`, see `urdr::readers`) goes on the same bus, and the disk's
        // (`disk-pressure/<device>`, see `urdr::disk`)
        self.held.publish_to(bus);
        self.disk.publish(bus);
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
        self.ask(at, Kind::Read, Box::new(|_, _| Ok(())), None, Some(event))
    }

    /// How many requests wait on the channel now (the one running is not counted, nor the place kept for the stop).
    pub fn queued(&self) -> usize {
        (self.tx.max_capacity() - self.tx.capacity()).saturating_sub(1)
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
    /// a commit or a checkpoint of the owner thread (every store has the lane, a read-only one too). It sees every commit
    /// that ended before it was asked.
    #[track_caller]
    pub fn read<R: Send + 'static>(
        &self,
        f: impl FnOnce(&Connection) -> Result<R> + Send + 'static,
    ) -> impl std::future::Future<Output = Result<R>> + Send {
        let at = std::panic::Location::caller();
        async move {
            match (&self.reads, self.pooled) {
                (Some(reads), true) => self.submit_read(reads, at, move |_b, c| f(c)).await,
                _ => {
                    self.ask(at, Kind::Read, Box::new(move |c, _| f(c)), None, None)
                        .await
                }
            }
        }
    }

    /// [`read`](Self::read) inside one read transaction: every statement of `f` sees the file as it was at `f`'s first
    /// read, whatever commits meanwhile (a reader that needs one version of several queries, as Hrafn's planned read does).
    /// The transaction ends with `f`.
    #[track_caller]
    pub fn read_tx<R: Send + 'static>(
        &self,
        f: impl FnOnce(&Connection) -> Result<R> + Send + 'static,
    ) -> impl std::future::Future<Output = Result<R>> + Send {
        self.read(move |c| {
            // deferred: the snapshot starts at the first read of `f`; the guard rolls back at the end, `Ok` or `Err`
            let tx = c.unchecked_transaction()?;
            let out = f(&tx);
            drop(tx);
            out
        })
    }

    /// [`read`](Self::read) for a caller that needs the reader thread's own token and its connection as `&mut` (a backup
    /// copy, a savepoint): `f` runs on a reader thread. A connection that `f` leaves inside a transaction is closed and
    /// replaced, so it never holds a snapshot that would block a checkpoint.
    #[track_caller]
    pub fn read_with<R: Send + 'static>(
        &self,
        f: impl FnOnce(&saman::Blocking, &mut Connection) -> R + Send + 'static,
    ) -> impl std::future::Future<Output = Result<R>> + Send {
        let at = std::panic::Location::caller();
        async move {
            let reads = self.reads.as_ref().ok_or(Error::Closed)?;
            self.submit_read(reads, at, move |b, c| Ok(f(b, c))).await
        }
    }

    /// [`read`](Self::read) on the read lane READS.
    async fn submit_read<R: Send + 'static>(
        &self,
        reads: &std::sync::mpsc::Sender<ReadMsg>,
        at: &'static std::panic::Location<'static>,
        f: impl FnOnce(&saman::Blocking, &mut Connection) -> Result<R> + Send + 'static,
    ) -> Result<R> {
        #[cfg(feature = "test-hooks")]
        let _waiting = crate::wait::begin();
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
        lane_read(reads, &self.held, room, at, f).await
    }

    /// Run `f` on the store thread in the next group (`BEGIN IMMEDIATE`, with the writes queued behind it); answered after
    /// the group's `COMMIT`. An `Err` or a panic rolls back `f`'s own savepoint (`OnFail::Isolate`) or ends the store
    /// (`OnFail::EndStore`); a group whose `COMMIT` fails answers [`Error::Group`].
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
            self.ask(at, Kind::Write(0), Box::new(move |c, _| f(c)), None, None)
                .await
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
            self.ask(
                at,
                Kind::Write(0),
                Box::new(move |c, _| f(c)),
                Some(Box::new(then)),
                None,
            )
            .await
        }
    }

    /// F as a write with no answer, for a record nobody waits for (a write that a later write repeats): it returns at once,
    /// whatever the disk does, and F runs in the next group. It never waits for the queue: a full queue refuses the post
    /// ([`Error::Full`]), counted in [`Handle::dropped_posts`], so a storm of posts never blocks its caller and never grows
    /// without bound. A post whose closure refuses, or whose group fails, is lost.
    #[track_caller]
    pub fn post(&self, f: impl FnOnce(&Connection) -> Result<()> + Send + 'static) -> Result<()> {
        let at = std::panic::Location::caller();
        self.post_body(at, Box::new(move |c: &mut Connection, _| f(c)))
    }

    /// [`write`](Self::write) of a body that takes the owner connection and its write's [`Seq`] (the graph writer: its
    /// publish hook joins what each write did with the group's rows by that number).
    pub(crate) fn write_body<R: Send + 'static>(
        &self,
        at: &'static std::panic::Location<'static>,
        f: Body<R>,
    ) -> impl std::future::Future<Output = Result<R>> + Send {
        let writable = self.writable;
        async move {
            if !writable {
                return Err(Error::ReadOnly);
            }
            self.ask(at, Kind::Write(0), f, None, None).await
        }
    }

    /// [`post`](Self::post) of a body that takes the owner connection and its write's [`Seq`].
    pub(crate) fn post_body(
        &self,
        at: &'static std::panic::Location<'static>,
        f: Body<()>,
    ) -> Result<()> {
        self.hand_over(at, f).map(drop).inspect_err(|e| {
            if matches!(e, Error::Full) {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
        })
    }

    /// F as a write with no answer for a caller that cannot wait (a queue owner on its own thread): its [`Seq`], at once.
    /// The store's [`Handle::acks`] say when it has its final answer. A full queue refuses it ([`Error::Full`]): never a
    /// wait. A store whose owner hands its writes over this way commits with `OnFail::EndStore`, so a write that fails ends
    /// the store, and the owner opens it again.
    #[track_caller]
    pub fn enqueue(
        &self,
        f: impl FnOnce(&Connection) -> Result<()> + Send + 'static,
    ) -> Result<Seq> {
        let at = std::panic::Location::caller();
        self.hand_over(at, Box::new(move |c: &mut Connection, _| f(c)))
    }

    /// The write F, handed over with no answer: a [`Seq`], or [`Error::Full`].
    fn hand_over(&self, at: &'static std::panic::Location<'static>, f: Body<()>) -> Result<Seq> {
        if !self.writable {
            return Err(Error::ReadOnly);
        }
        let permit = self.tx.try_reserve().map_err(|e| match e {
            mpsc::error::TrySendError::Full(()) => Error::Full,
            mpsc::error::TrySendError::Closed(()) => Error::Closed,
        })?;
        let ask = Ask {
            f: Some(f),
            out: None,
            then: None,
            reply: None,
            room: None,
        };
        Ok(self.send_write(permit, at, Box::new(ask), None))
    }

    /// The posts and handed-over writes that the full queue refused since the store opened.
    pub fn dropped_posts(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// The store's acks: the highest [`Seq`] up to which every write has its final answer. It never goes back.
    pub fn acks(&self) -> Acks {
        self.acks.clone()
    }

    /// The store's state now.
    pub fn state(&self) -> StoreState {
        self.state.borrow().clone()
    }

    /// The store's state as an event ([`state`](Self::state)).
    pub fn state_watch(&self) -> watch::Receiver<StoreState> {
        self.state.clone()
    }

    /// F on the store thread, after the group that holds the write SEQ has committed and before that group's answers:
    /// it sees that write and every one before it (a queue owner's read of what it wrote). A request of the same queue as
    /// the writes, so it is bounded with them.
    #[track_caller]
    pub fn after_commit<R: Send + 'static>(
        &self,
        seq: Seq,
        f: impl FnOnce(&Connection) -> Result<R> + Send + 'static,
    ) -> impl std::future::Future<Output = Result<R>> + Send {
        let at = std::panic::Location::caller();
        async move {
            self.ask(
                at,
                Kind::After(seq),
                Box::new(move |c: &mut Connection, _| f(c)),
                None,
                None,
            )
            .await
        }
    }

    /// [`after_commit`](Self::after_commit) with no answer, for a caller that cannot wait (a queue owner on its own
    /// thread): F runs on the store thread after the group that holds the write SEQ has committed, and sends its result
    /// where it wants. It never waits for the queue: a full queue refuses it ([`Error::Full`]). An F that does not run
    /// (the store ended first) is dropped.
    #[track_caller]
    pub fn after_commit_post(
        &self,
        seq: Seq,
        f: impl FnOnce(&Connection) + Send + 'static,
    ) -> Result<()> {
        let at = std::panic::Location::caller();
        let permit = self.tx.try_reserve().map_err(|e| match e {
            mpsc::error::TrySendError::Full(()) => Error::Full,
            mpsc::error::TrySendError::Closed(()) => Error::Closed,
        })?;
        let ask = Ask::<()> {
            f: Some(Box::new(move |c: &mut Connection, _| {
                f(c);
                Ok(())
            })),
            out: None,
            then: None,
            reply: None,
            room: None,
        };
        permit.send(Job::Run(
            self.lane,
            Req {
                at,
                kind: Kind::After(seq),
                ask: Box::new(ask),
                queued: stund::Pace::sent_at(Instant::now()),
                report: None,
            },
        ));
        Ok(())
    }

    /// F on the store thread after each change of the file, with the version that counts it, before the writes of that
    /// change are answered. F is short: the store takes nothing while it runs.
    pub fn on_commit(&self, f: Arc<dyn Fn(Version) + Send + Sync>) {
        saman::lock(&self.commits).push(f);
    }

    /// A `TRUNCATE` checkpoint, run by the store's sync thread on its own connection: it copies the whole log back and
    /// cuts it to nothing (the scrub after an excision). Answers whether it did; a reader that holds the log keeps it
    /// from doing so.
    pub async fn checkpoint_truncate(&self) -> Result<bool> {
        if !self.writable {
            return Err(Error::ReadOnly);
        }
        #[cfg(feature = "test-hooks")]
        let _waiting = crate::wait::begin();
        let (reply, answer) = oneshot::channel();
        self.tx
            .send(Job::Truncate(reply))
            .await
            .map_err(|_| Error::Closed)?;
        answer.await.map_err(|_| Error::Closed)?
    }

    /// The write ASK on the reserved place PERMIT: its number is given under the lock, so the order of the numbers is the
    /// order of the queue.
    fn send_write(
        &self,
        permit: mpsc::Permit<'_, Job>,
        at: &'static std::panic::Location<'static>,
        ask: Box<dyn crate::serve::Asked>,
        report: Option<Event>,
    ) -> Seq {
        let mut last = saman::lock(&self.seq);
        *last += 1;
        let seq = *last;
        permit.send(Job::Run(
            self.lane,
            Req {
                at,
                kind: Kind::Write(seq),
                ask,
                queued: stund::Pace::sent_at(Instant::now()),
                report,
            },
        ));
        seq
    }

    /// The request F of KIND, answered on the store thread. REPORT is a measurement the request hands its thread (a
    /// test's); a commit's time is reported by the group itself.
    async fn ask<R: Send + 'static>(
        &self,
        at: &'static std::panic::Location<'static>,
        kind: Kind,
        f: Body<R>,
        then: Option<Then<R>>,
        report: Option<Event>,
    ) -> Result<R> {
        #[cfg(feature = "test-hooks")]
        let _waiting = crate::wait::begin();
        // a background request holds its room until it has answered (or was dropped unrun)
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
        let ask = Box::new(Ask {
            f: Some(f),
            out: None,
            then,
            reply: Some(reply),
            room,
        });
        let permit = self.tx.reserve().await.map_err(|_| Error::Closed)?;
        match kind {
            Kind::Write(_) => {
                self.send_write(permit, at, ask, report);
            }
            other => permit.send(Job::Run(
                self.lane,
                Req {
                    at,
                    kind: other,
                    ask,
                    queued: stund::Pace::sent_at(Instant::now()),
                    report,
                },
            )),
        }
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
mod full_queue_tests;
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
                must_exist: false,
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
                    must_exist: false,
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

    /// The drop of a store's last handle off a runtime thread ends the store and joins its thread: the lease is free when
    /// the drop returns, so the file opens again at once with no `Leased` (the owner goes first, a handle last).
    #[test]
    fn a_store_whose_last_handle_is_dropped_opens_again_at_once() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let spec = |path: std::path::PathBuf| StoreSpec {
                path,
                mode: Mode::ReadWrite { file_mode: 0o600 },
                must_exist: false,
                schema: Some(&TABLE_T),
            };
            let file = dir.path().join("t.db");
            let (store, h) = Store::spawn(b, spec(file.clone())).unwrap();
            let more = h.clone();
            drop(store);
            drop(h);
            drop(more);
            match Store::spawn(b, spec(file)) {
                Ok((again, _h)) => again.shutdown(),
                Err(e) => panic!("the file did not open again after the last handle's drop: {e}"),
            }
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
                must_exist: false,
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
                    !saman::live_threads().contains(&"urdr:t.db".to_string()),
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
                must_exist: false,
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
                must_exist: false,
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
            let beat = beat_of("urdr-test-commit", saman::beat::Health::Shown);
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
            must_exist: false,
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
                must_exist: false,
                schema: Some(&LANES),
            };
            let (release, gate) = std::sync::mpsc::channel::<()>();
            // the first checkpoint takes the receiver out and waits on it; a later one finds none and goes on
            let gate = Arc::new(Mutex::new(Some(gate)));
            let before: Before = Arc::new(move |_at| {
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

    /// The fault drill's hold of a `Disks` value: every sync thread of its stores is asked and waits in the hold, the
    /// stores still write and read, a store of another `Disks` is not held, and the end of the hold lets each checkpoint
    /// run.
    #[cfg(feature = "test-hooks")]
    #[test]
    fn the_disks_hold_holds_every_sync_thread_of_its_stores_and_no_other() {
        saman::entry(|b| {
            // one folder for each store: the schema names the file
            let dirs = [(); 3].map(|()| tempfile::tempdir().unwrap());
            let spec = |i: usize| StoreSpec {
                path: dirs[i].path().join("l.db"),
                mode: Mode::ReadWrite { file_mode: 0o600 },
                must_exist: false,
                schema: Some(&LANES),
            };
            let (disks, other) = (Disks::default(), Disks::default());
            let shown = saman::beat::Health::Shown;
            let (s1, h1) = Store::spawn_on(b, spec(0), &disks, shown).unwrap();
            let (s2, h2) = Store::spawn_on(b, spec(1), &disks, shown).unwrap();
            let (s3, h3) = Store::spawn_on(b, spec(2), &other, shown).unwrap();
            assert_eq!(
                disks.hold_sync(true, true),
                2,
                "both stores' sync threads are asked"
            );
            skuld::wait_until("both sync threads wait in the hold", 10, || {
                (disks.held_syncs() == 2).then_some(())
            });
            assert_eq!(other.held_syncs(), 0);
            saman::block_on_current(async {
                for h in [&h1, &h2, &h3] {
                    stund::real::timeout(
                        ANSWER,
                        h.write(|c| Ok(c.execute("insert into t values (1)", [])?)),
                    )
                    .await
                    .expect("a write waited for the held sync thread")
                    .unwrap();
                    let n = stund::real::timeout(
                        ANSWER,
                        h.read(|c| {
                            Ok(c.query_row("select count(*) from t", [], |r| r.get::<_, i64>(0))?)
                        }),
                    )
                    .await
                    .expect("a read waited for the held sync thread")
                    .unwrap();
                    assert_eq!(n, 1);
                }
            });
            let before = (h1.checkpoints(), h2.checkpoints());
            assert_eq!(disks.hold_sync(false, false), 0);
            skuld::wait_until("the held checkpoints run", 10, || {
                (disks.held_syncs() == 0
                    && h1.checkpoints() > before.0
                    && h2.checkpoints() > before.1)
                    .then_some(())
            });
            for s in [s1, s2, s3] {
                s.shutdown();
            }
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
            must_exist: false,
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
    #[cfg(feature = "test-hooks")]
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
    #[cfg(feature = "test-hooks")]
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
                // the sync thread cuts a large log that it finds at its start. Its first answer comes after that look, so
                // the file below is not what it finds there
                assert!(h.checkpoint_truncate().await.unwrap());
                let ran = h.checkpoints();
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
                h.observe(Event::Commit {
                    took: Duration::from_millis(4470),
                    bytes: 0,
                })
                .await
                .unwrap();
                h.read(|_| Ok(())).await.unwrap();
                let reading = h.pressure();
                assert_eq!(reading.pressure, Pressure::Normal, "{reading:?}");
                assert_eq!(h.checkpoints(), ran, "a small write asks for no checkpoint");
                saman::spawn_blocking("urdr-test", move |_b| store.shutdown())
                    .await
                    .unwrap();
            })
        })
        .unwrap();
    }

    /// Frames that wait for a checkpoint past the limit raise `checkpoint-behind`. The commit that brings them asks for a cut
    /// of the log too, which would copy them back at once, so the sync thread stands still until the reading is seen.
    #[test]
    fn pending_frames_past_the_limit_raise_checkpoint_behind() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let limits = Limits {
                wal_warn: 1 << 20,
                wal_clear: 1 << 19,
                wal_hard: 2 << 20,
                ..Limits::DEFAULT
            };
            let (release, released) = std::sync::mpsc::channel::<()>();
            let released = std::sync::Mutex::new(released);
            let before: Before = Arc::new(move |_at| {
                // a dropped sender lets it go for good, also when the test fails
                if saman::entry(|b| saman::recv(b, &saman::lock(&released))).is_err() {
                    tracing::debug!("the test's hold has no token");
                }
            });
            let (store, h) = Store::spawn_tuned(b, spec(dir.path()), limits, Some(before)).unwrap();
            let h = h.on_owner();
            saman::block_on_current(async move {
                // 3 MiB: past the hard limit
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
                drop(release);
                saman::spawn_blocking("urdr-test", move |_b| store.shutdown())
                    .await
                    .unwrap();
            })
        })
        .unwrap();
    }
}

#[cfg(test)]
mod disk_tests {
    //! test-pattern: pure (a gauge, a watch and the owner's upkeep state; no store thread, no disk): what a store's events
    //! make of its own state and of its disk's.
    use super::*;
    use crate::pressure::Pressure;

    /// A store alone on its disk: what its gauge feeds, and the watches of its disk and of its own state.
    fn alone() -> (Out, crate::pressure::Watch, crate::pressure::Watch) {
        let member = Disks::default().join_device(3, "code/ab.db").unwrap();
        let disk = member.watch();
        let (tx_own, rx_own) = watch::channel(Reading::UNSEEN);
        let out = Out {
            member,
            watch: tx_own,
            name: "code/ab.db".into(),
            bus: Arc::default(),
            held: crate::readers::Log::new("code/ab.db".into()),
        };
        (out, disk, rx_own)
    }

    /// A commit's bytes come from the frames that it left in the log: 24 MiB in 700 ms is a disk that is well, and the
    /// next commit, as long and with one page, is slow.
    #[test]
    fn a_commits_bytes_are_the_frames_that_it_wrote() {
        let (out, disk, _own) = alone();
        let limits = Limits {
            wal_warn: u64::MAX,
            wal_hard: u64::MAX,
            ..Limits::DEFAULT
        };
        let log = Arc::new(AtomicU64::new(0));
        let mut keeper =
            crate::keeper::Keeper::new(Gauge::new(limits), out, 4096, Arc::clone(&log), None);
        let took = Some(Duration::from_millis(700));
        log.store(6144, Ordering::Relaxed);
        keeper.committed(took);
        assert_eq!(disk.borrow().pressure, Pressure::Normal);
        log.store(6145, Ordering::Relaxed);
        keeper.committed(took);
        assert!(matches!(disk.borrow().pressure, Pressure::Elevated { .. }));
    }

    /// The store's events reach its disk: the rise wakes the disk's waiters at once, and so does the checkpoint's report
    /// that ends the state (no other event comes).
    #[test]
    fn a_stores_events_reach_its_disk_and_the_checkpoints_report_ends_the_state() {
        let (out, mut disk, rx_own) = alone();
        let mut gauge = Gauge::new(Limits::DEFAULT);
        feed(&mut gauge, &out, Event::Wal(80 << 20));
        assert!(
            disk.has_changed().unwrap(),
            "the rise wakes the disk's waiters"
        );
        disk.mark_unchanged();
        feed(&mut gauge, &out, Event::Checkpointed(0));
        assert_eq!(rx_own.borrow().pressure, Pressure::Normal);
        assert!(disk.has_changed().unwrap(), "the fall wakes");
        assert_eq!(disk.borrow().pressure, Pressure::Normal);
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
