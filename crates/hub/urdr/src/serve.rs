//! The store thread's body (store batch 6, step 6a): the one commit loop of every store. It takes the requests by lane
//! (every waiting interactive request before a background one), runs a read on its own, and runs the writes in groups:
//! the first write it takes, then every write already queued behind it in the same lane, up to the store's group limit,
//! in one `BEGIN IMMEDIATE … COMMIT`. It never waits for more writes on a clock. A group in which no write changed the
//! file is rolled back in place of the `COMMIT`, which writes the log also for an empty change. After the commit: the
//! publish hook, the reads after commit, then the answers and the acks. Once for each group it looks whether another file
//! stands at the path, and opens it again.

use crate::keeper::Keeper;
use crate::lease::Lease;
use crate::pressure::Event;
use crate::state::{Input, NotReady, Track};
use crate::sync::Syncer;
use crate::thread::{Readers, WAL_LIMIT, commit, rollback};
use crate::writes::{Done, OnFail, OpenOutcome, Seq, Writes};
use crate::{Connection, Error, Result, StoreSpec, open_store};
use std::collections::{BTreeSet, VecDeque};
use std::os::unix::fs::MetadataExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use stund::Instant;
use tokio::sync::{mpsc, oneshot, watch};

/// What a request runs on the store thread, its type erased: it runs (or is refused), then answers.
pub(crate) trait Asked: Send {
    /// Run on CONN as the write SEQ (0 for a read).
    fn run(&mut self, conn: &mut Connection, seq: Seq) -> Ran;
    /// Answer: its own outcome, or REFUSED (its group failed, or the store does not take it).
    fn end(self: Box<Self>, refused: Option<Error>);
}

/// How a request's closure ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ran {
    /// It answered an error, or it panicked.
    Failed,
    /// It ended well, and says that the file is as it was ([`Turn::unchanged`]).
    Unchanged,
    /// It ended well: the file may have changed.
    Wrote,
}

/// What a request's closure is told, and what it says of itself.
pub(crate) struct Turn {
    /// Its write's number (0 for a read): an owner whose publish hook joins what its writes did with the group's
    /// [`Done`] rows keys it by that number (the graph writer).
    pub(crate) seq: Seq,
    unchanged: bool,
}

impl Turn {
    fn of(seq: Seq) -> Turn {
        Turn {
            seq,
            unchanged: false,
        }
    }

    /// The write leaves the file as it was: it only read, or it rolled its own savepoint back. Only the closure can say so
    /// (SQLite counts no row for a table it makes or a pragma it sets), and one that says nothing counts as a change.
    pub(crate) fn unchanged(&mut self) {
        self.unchanged = true;
    }
}

/// A request's closure.
pub(crate) type Body<R> = Box<dyn FnOnce(&mut Connection, &mut Turn) -> Result<R> + Send>;

/// What a write runs after its group ended: the committed value, or none.
pub(crate) type Then<R> = Box<dyn FnOnce(Option<&R>) + Send>;

/// One request of a caller: its closure, what runs after it, where its answer goes, and the room it holds.
pub(crate) struct Ask<R> {
    pub(crate) f: Option<Body<R>>,
    pub(crate) out: Option<Result<R>>,
    pub(crate) then: Option<Then<R>>,
    pub(crate) reply: Option<oneshot::Sender<Result<R>>>,
    /// A background request's room in its lane: held until it has answered.
    pub(crate) room: Option<tokio::sync::OwnedSemaphorePermit>,
}

impl<R: Send + 'static> Asked for Ask<R> {
    fn run(&mut self, conn: &mut Connection, seq: Seq) -> Ran {
        let Some(f) = self.f.take() else {
            self.out = Some(Err(Error::Panicked));
            return Ran::Failed;
        };
        let mut turn = Turn::of(seq);
        let out =
            catch_unwind(AssertUnwindSafe(|| f(conn, &mut turn))).unwrap_or(Err(Error::Panicked));
        let ran = match &out {
            Err(_) => Ran::Failed,
            Ok(_) if turn.unchanged => Ran::Unchanged,
            Ok(_) => Ran::Wrote,
        };
        self.out = Some(out);
        ran
    }

    fn end(mut self: Box<Self>, refused: Option<Error>) {
        let out = match refused {
            Some(e) => Err(e),
            None => self.out.take().unwrap_or(Err(Error::Closed)),
        };
        if let Some(then) = self.then.take() {
            let value = out.as_ref().ok();
            if catch_unwind(AssertUnwindSafe(|| then(value))).is_err() {
                tracing::warn!("a store closure's follow-up panicked");
            }
        }
        match self.reply.take() {
            Some(reply) => {
                saman::delivered(reply.send(out), "urdr store reply");
            }
            // a post or a write handed over with no answer: a failure is only logged
            None => {
                if let Err(e) = out {
                    tracing::debug!(error = %e, "urdr: a write with no answer was not written");
                }
            }
        }
        drop(self.room.take());
    }
}

/// What a request is.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Kind {
    /// A read on the owner's connection, outside any transaction.
    Read,
    /// A write: it runs in a group.
    Write(Seq),
    /// A read after the group that holds this write committed.
    After(Seq),
}

/// A request on the thread's channel or in its queues.
pub(crate) struct Req {
    /// Where it was asked from (the call's place).
    pub(crate) at: &'static std::panic::Location<'static>,
    pub(crate) kind: Kind,
    pub(crate) ask: Box<dyn Asked>,
    /// When the handle sent it: the time since is the age of a background request, the pressure's evidence.
    pub(crate) queued: stund::Pace,
    /// A measurement the request hands its thread (a test's).
    pub(crate) report: Option<Event>,
}

/// Whose request it is (see [`crate::Lane`]).
pub(crate) use crate::thread::Lane;

/// A message to the store thread.
pub(crate) enum Job {
    Run(Lane, Req),
    /// A checkpoint ended (the sync thread's report). It also wakes the thread: background work can wait for it.
    Checkpointed(crate::sync::Ran),
    /// A `TRUNCATE` checkpoint, asked of the sync thread; it answers whether the log was cut to nothing.
    Truncate(oneshot::Sender<Result<bool>>),
    Stop,
}

/// The requests the thread has taken from its channel and not run: one queue for each lane.
#[derive(Default)]
pub(crate) struct Waiting {
    interactive: VecDeque<Req>,
    background: VecDeque<Req>,
    /// The stop was taken: nothing more is read, what waits runs, then the thread ends.
    pub(crate) stopping: bool,
    /// The newest report of a checkpoint, until the thread has counted it.
    checkpointed: Option<(u64, u64)>,
    /// The `TRUNCATE` checkpoints asked and not yet handed to the sync thread.
    truncates: Vec<oneshot::Sender<Result<bool>>>,
}

impl Waiting {
    pub(crate) fn take(&mut self, job: Job) {
        match job {
            Job::Checkpointed(Some(frames)) => self.checkpointed = Some(frames),
            Job::Checkpointed(None) => {}
            Job::Run(Lane::Interactive, req) => self.interactive.push_back(req),
            Job::Run(Lane::Background, req) => self.background.push_back(req),
            Job::Truncate(reply) => self.truncates.push(reply),
            Job::Stop => self.stopping = true,
        }
    }

    fn is_empty(&self) -> bool {
        self.interactive.is_empty() && self.background.is_empty()
    }
}

/// `(dev, inode)` of the file at PATH; none when it is not there.
pub(crate) fn file_id(b: &saman::Blocking, path: &std::path::Path) -> Option<(u64, u64)> {
    eitri::fs::metadata(b, path)
        .ok()
        .map(|m| (m.dev(), m.ino()))
}

/// The rows the running write touches, filled by the connection's update hook (only for a store with a publish hook).
pub(crate) type Touched = Arc<Mutex<Vec<(String, i64)>>>;

/// The owner connection of a writable store made ready: the sync thread checkpoints (`wal_autocheckpoint` 0), the log's
/// bound, the WAL hook that counts the frames (LOG), the update hook that names the touched rows (TOUCHED). Answers the
/// bytes of a page.
pub(crate) fn prepare(
    conn: &mut Connection,
    log: &Arc<AtomicU64>,
    touched: Option<&Touched>,
) -> Result<u64> {
    // the WAL is checkpointed by the sync thread, never inside a commit and never by this thread (`WAL_SOFT`)
    conn.pragma_update(None, "wal_autocheckpoint", 0)?;
    conn.pragma_update(None, "journal_size_limit", WAL_LIMIT)?;
    // the hook comes after the pragma: `wal_autocheckpoint` registers a hook of its own and this one replaces it
    let held = log.clone();
    conn.wal_hook(Some(move |_wal: &mut rusqlite::hooks::Wal, frames| {
        held.store(u64::try_from(frames).unwrap_or(0), Ordering::Relaxed);
        Ok(())
    }))?;
    if let Some(touched) = touched {
        let rows = touched.clone();
        conn.update_hook(Some(
            move |_: rusqlite::hooks::Action, _: &str, table: &str, rowid: i64| {
                saman::lock(&rows).push((table.to_string(), rowid));
            },
        ))?;
    }
    let size: i64 = conn.query_row("pragma page_size", [], |r| r.get(0))?;
    Ok(u64::try_from(size).unwrap_or(4096))
}

/// SQLite's busy timeout on an owner connection that an opening rule opens.
const RULE_BUSY: std::time::Duration = std::time::Duration::from_secs(5);

/// The owner connection of a writable store, and what the owner's opening rule decided (none: the spec's schema opened
/// it, through `urdr::schema`). With a rule, a missing file is made 0600 first (or refused:
/// [`StoreSpec::must_exist`]), the connection takes WAL and the busy timeout, then the rule runs on it; a rule that panics fails for good.
pub(crate) fn open_owner(
    b: &saman::Blocking,
    spec: &StoreSpec,
    open: Option<&crate::writes::OpenRule>,
) -> Result<(Connection, Option<OpenOutcome>)> {
    let Some(rule) = open else {
        return Ok((open_store(b, spec)?, None));
    };
    if !spec.must_exist {
        // a taken name is fine: the file exists already
        eitri::create_new(b, &spec.path, 0o600)
            .map_err(|e| Error::Io(std::io::Error::other(e.to_string())))?;
    } else if crate::schema::holds_nothing(b, &spec.path)? {
        return Err(Error::Refused(format!(
            "{} is missing or empty: this store must be there, so it is not made again",
            spec.path.display()
        )));
    }
    let flags =
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let mut conn = Connection::open_with_flags(&spec.path, flags)?;
    conn.busy_timeout(RULE_BUSY)?;
    conn.pragma_update(None, "journal_mode", "wal")?;
    crate::open::keys_on(&conn)?;
    let out =
        catch_unwind(AssertUnwindSafe(|| rule(b, &mut conn, &spec.path))).unwrap_or_else(|p| {
            let text = p
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| p.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "a panic without a message".into());
            OpenOutcome::Failed(format!("the opening rule panicked: {text}"))
        });
    Ok((conn, Some(out)))
}

/// The state's input for what an open decided.
pub(crate) fn input_of(out: Option<&OpenOutcome>) -> Input {
    match out {
        None | Some(OpenOutcome::Ready { .. }) => Input::Opened(Ok(())),
        Some(OpenOutcome::NotReady(text)) => Input::Opened(Err(NotReady::Refused(text.clone()))),
        Some(OpenOutcome::Failed(text)) => Input::OpenFailed(text.clone()),
    }
}

/// Starts the store's sync thread on a path (again after a re-open).
pub(crate) type MakeSyncer = Box<dyn Fn(&std::path::Path) -> Result<Syncer> + Send>;

/// The error each write of a group gets when the group was not committed: nothing of it was written, a retry may succeed.
fn group_failed(text: &str, busy: bool) -> Error {
    Error::Group {
        text: text.to_string(),
        busy,
    }
}

/// Whether a SQLite error is the database saying it is busy or locked.
fn busy(e: &rusqlite::Error) -> bool {
    matches!(
        e,
        rusqlite::Error::SqliteFailure(f, _)
            if matches!(f.code, rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
    )
}

/// The store thread's own state: only the thread touches it.
pub(crate) struct Serve {
    pub(crate) spec: StoreSpec,
    pub(crate) writes: Writes,
    pub(crate) writable: bool,
    pub(crate) conn: Connection,
    /// `(dev, inode)` of the file opened.
    pub(crate) id: Option<(u64, u64)>,
    /// The frames in the log after the last commit (the WAL hook's).
    pub(crate) log: Arc<AtomicU64>,
    pub(crate) touched: Option<Touched>,
    pub(crate) readers: Option<Readers>,
    pub(crate) make_syncer: Option<MakeSyncer>,
    pub(crate) track: Track,
    pub(crate) acks: watch::Sender<Seq>,
    /// What the thread runs now (the handles' [`crate::Handle::running`]).
    pub(crate) running: crate::thread::Running,
    /// The record of the reads that run on the stores of the same disks: a request counts as one.
    pub(crate) reads: crate::running::Reads,
    /// The version of the file (the handles' [`crate::Handle::version`]): this thread is its one writer.
    pub(crate) version: Arc<AtomicU64>,
    /// This open of the store ([`crate::Version`]).
    pub(crate) open: u64,
    /// Who the thread tells of each change of the file ([`crate::Handle::on_commit`]).
    pub(crate) commits: Commits,
    /// The file's lease: dropped after the connection closes.
    pub(crate) lease: Option<Lease>,
    /// Every write up to it has its final answer.
    floor: Seq,
    /// The answered writes above the floor.
    done: BTreeSet<Seq>,
    /// Reads after commit whose write is not answered yet.
    parked: Vec<(Seq, Req)>,
}

/// Who the store's thread tells of each change of the file.
pub(crate) type Commits = Arc<Mutex<Vec<Arc<dyn Fn(crate::Version) + Send + Sync>>>>;

/// What [`Serve::new`] takes.
pub(crate) struct Parts {
    pub(crate) spec: StoreSpec,
    pub(crate) writes: Writes,
    pub(crate) writable: bool,
    pub(crate) conn: Connection,
    pub(crate) id: Option<(u64, u64)>,
    pub(crate) log: Arc<AtomicU64>,
    pub(crate) touched: Option<Touched>,
    pub(crate) readers: Option<Readers>,
    pub(crate) make_syncer: Option<MakeSyncer>,
    pub(crate) track: Track,
    pub(crate) acks: watch::Sender<Seq>,
    pub(crate) running: crate::thread::Running,
    pub(crate) reads: crate::running::Reads,
    pub(crate) version: Arc<AtomicU64>,
    pub(crate) open: u64,
    pub(crate) commits: Commits,
    pub(crate) lease: Option<Lease>,
}

impl Serve {
    pub(crate) fn new(p: Parts) -> Serve {
        Serve {
            spec: p.spec,
            writes: p.writes,
            writable: p.writable,
            conn: p.conn,
            id: p.id,
            log: p.log,
            touched: p.touched,
            readers: p.readers,
            make_syncer: p.make_syncer,
            track: p.track,
            acks: p.acks,
            running: p.running,
            reads: p.reads,
            version: p.version,
            open: p.open,
            commits: p.commits,
            lease: p.lease,
            floor: 0,
            done: BTreeSet::new(),
            parked: Vec::new(),
        }
    }

    /// The loop: requests by lane until the stop, then every connection of the file closes, the lease last.
    pub(crate) fn run(
        mut self,
        b: &saman::Blocking,
        mut rx: mpsc::Receiver<Job>,
        mut keeper: Keeper,
        beat: &saman::beat::Beat,
    ) {
        let mut waiting = Waiting::default();
        loop {
            // what has come is taken in, so that the next request is chosen by lane
            while !waiting.stopping {
                match rx.try_recv() {
                    Ok(job) => waiting.take(job),
                    Err(mpsc::error::TryRecvError::Empty) => break,
                    Err(mpsc::error::TryRecvError::Disconnected) => waiting.stopping = true,
                }
            }
            // a checkpoint ran: what it copied back is no longer pending, and the gauge hears it
            if let Some((in_log, copied)) = waiting.checkpointed.take() {
                keeper.checkpointed(in_log, copied);
            }
            for reply in waiting.truncates.drain(..) {
                match self.refusal() {
                    // a store that takes no writes has no log of its own to cut
                    Some(e) => {
                        saman::delivered(reply.send(Err(e)), "urdr truncate reply");
                    }
                    None => keeper.truncate(reply),
                }
            }
            let next = match waiting.interactive.pop_front() {
                Some(req) => Some((Lane::Interactive, req)),
                // asked of the sync thread, which flushes on a connection of its own: nothing here waits
                None if keeper.ask_if_due() => continue,
                // the log is at its limit: the report of its cut wakes the thread. At a stop all that waits is written
                None if keeper.is_cutting() && !waiting.stopping => None,
                None => {
                    let depth = waiting.background.len();
                    let req = waiting.background.pop_front();
                    if let Some(req) = &req {
                        // what a background request waited, and how many wait with it: the pressure's evidence
                        let age = req.queued.since(Instant::now());
                        keeper.feed(Event::QueueAge(age));
                        keeper.feed(Event::Depth(depth));
                    }
                    req.map(|r| (Lane::Background, r))
                }
            };
            let Some((lane, req)) = next else {
                if waiting.stopping {
                    break;
                }
                match rx.blocking_recv() {
                    Some(job) => waiting.take(job),
                    None => waiting.stopping = true,
                }
                continue;
            };
            // a request of the owner holds the file too, a read as well as a write
            let _runs = self.reads.begin();
            match req.kind {
                Kind::Read => self.read(req, &mut keeper, beat),
                Kind::After(seq) if seq > self.floor => match self.refusal() {
                    // the store ended with that write, or before it: it never commits, and no group drains the parked
                    // reads again. The read ends here, unrun
                    Some(ended @ Error::Ended(_)) => req.ask.end(Some(ended)),
                    _ => self.parked.push((seq, req)),
                },
                Kind::After(_) => self.read(req, &mut keeper, beat),
                Kind::Write(seq) => {
                    // the group: this write, then every write already queued behind it in its lane
                    let mut group = vec![(seq, req)];
                    let queue = match lane {
                        Lane::Interactive => &mut waiting.interactive,
                        Lane::Background => &mut waiting.background,
                    };
                    while group.len() < self.writes.group.max(1)
                        && let Some(Req {
                            kind: Kind::Write(_),
                            ..
                        }) = queue.front()
                    {
                        let Some(r) = queue.pop_front() else { break };
                        let Kind::Write(s) = r.kind else { break };
                        group.push((s, r));
                    }
                    self.group(b, group, &mut keeper, beat);
                }
            }
        }
        debug_assert!(waiting.is_empty());
        // a read after commit whose write never came (its handle was dropped unsent) is answered as closed
        for (_, req) in self.parked.drain(..) {
            req.ask.end(Some(Error::Closed));
        }
        // the owner of an `EndStore` store may open the file again after this end: a file that was moved or replaced since the
        // last write is said here, not left for that open to find out
        if self.writes.on_fail == OnFail::EndStore
            && self.id.is_some()
            && let Some(why) = self.changed(b)
        {
            self.track
                .transition(Input::EndedByFile(self.moved_text(&why)));
        }
        // an end stays an end
        self.track.transition(Input::Closed);
        // every connection of the file closes before the thread's end signal: the readers' and the sync thread's too
        if let Some(r) = self.readers.take() {
            r.end(b);
        }
        keeper.end(b);
        let Serve { conn, lease, .. } = self;
        drop(conn);
        // the lease is free only once the connection is closed
        drop(lease);
    }

    /// A read on the owner's connection, outside any transaction.
    fn read(&mut self, mut req: Req, keeper: &mut Keeper, beat: &saman::beat::Beat) {
        *saman::lock(&self.running) = Some((req.at, Instant::now()));
        beat.busy(0);
        req.ask.run(&mut self.conn, 0);
        beat.idle();
        *saman::lock(&self.running) = None;
        req.ask.end(None);
        if let Some(event) = req.report {
            keeper.feed(event);
        }
    }

    /// Whether another file, or none, stands at the path now.
    fn changed(&self, b: &saman::Blocking) -> Option<NotReady> {
        match file_id(b, &self.spec.path) {
            None => Some(NotReady::Missing("the file is gone".into())),
            Some(id) if Some(id) != self.id => Some(NotReady::Replaced),
            Some(_) => None,
        }
    }

    /// What happened to the file at the path, for the end of a store in `EndStore`.
    fn moved_text(&self, why: &NotReady) -> String {
        format!(
            "{} was {} while it was open",
            self.spec.path.display(),
            match why {
                NotReady::Replaced => "replaced by another file",
                _ => "moved away or deleted",
            }
        )
    }

    /// The file at the path is opened again (WHY: another file, or none, stands there; none: the owner's rule said "not
    /// ready" and runs again, or the file could not be opened before): the owner connection, the read lane and the sync
    /// thread move to it, and the state is what the open decided. The connections of a replaced or missing file close
    /// first; an open that fails leaves the state `NotReady`, and the next group tries again.
    fn reopen(&mut self, b: &saman::Blocking, keeper: &mut Keeper, why: Option<NotReady>) {
        if let Some(why) = why {
            self.track.transition(Input::FileChanged(why));
            // every connection of the old file closes before another file opens at the path (SQLite: a file renamed
            // under open connections is undefined). An old connection's last close does not touch the new file's log:
            // SQLite skips the close's checkpoint and the delete of `-wal`/`-shm` when the file has moved (pager.c,
            // `databaseIsUnmoved`; test `a_new_file_keeps_its_log_when_the_old_connections_close`). Until the open, the
            // owner holds a stand-in that serves nothing (the state refuses every group: the next one opens again).
            match crate::open::stand_in() {
                Ok(stand_in) => self.conn = stand_in,
                Err(e) => tracing::warn!("urdr: no stand-in connection: {e}"),
            }
            if let Some(r) = &mut self.readers {
                r.stop(b);
            }
            keeper.let_go(b);
        }
        // a store that started with no file takes the file's lease now, before its first open
        if self.writable && self.lease.is_none() {
            match Lease::take(b, &self.spec.path) {
                Ok(l) => self.lease = Some(l),
                Err(e) => {
                    tracing::warn!(path = %self.spec.path.display(), "urdr: the store's lease is not taken: {e}");
                    return self.still_missing(e.to_string());
                }
            }
        }
        let made =
            open_owner(b, &self.spec, self.writes.open.as_ref()).and_then(|(mut conn, out)| {
                let page = prepare(&mut conn, &self.log, self.touched.as_ref())?;
                Ok((conn, page, out))
            });
        let (conn, page, out) = match made {
            Ok(x) => x,
            Err(e) => {
                tracing::warn!(path = %self.spec.path.display(), "urdr: the store's file cannot be opened again: {e}");
                return self.still_missing(e.to_string());
            }
        };
        self.conn = conn;
        self.id = file_id(b, &self.spec.path);
        // another file is another version of what the readers find
        self.count_change();
        if let Some(r) = &mut self.readers
            && let Err(e) = r.restart(b, &self.spec.path)
        {
            tracing::warn!("urdr: the read lane cannot open the new file: {e}");
        }
        let syncer = self.make_syncer.as_ref().map(|m| m(&self.spec.path));
        let syncer = match syncer {
            Some(Ok(s)) => Some(s),
            Some(Err(e)) => {
                tracing::warn!("urdr: the sync thread cannot open the new file: {e}");
                None
            }
            None => None,
        };
        keeper.reopened(b, page, syncer);
        self.track.transition(input_of(out.as_ref()));
    }

    /// A store whose file is still missing after an open that failed keeps that state with the newest reason (WHY: the
    /// lease's or the open's error), through the one transition; any other state stays as it is.
    fn still_missing(&self, why: String) {
        if let crate::StoreState::NotReady(NotReady::Missing(_)) = self.track.now() {
            self.track
                .transition(Input::Opened(Err(NotReady::Missing(why))));
        }
    }

    /// The file changed: the version goes up, and then each who asked for it is told; a panic there is only logged.
    fn count_change(&self) {
        let commits = self.version.fetch_add(1, Ordering::SeqCst) + 1;
        let now = crate::Version::of(self.open, commits);
        // told with the list free: one that is told may add another
        let told = saman::lock(&self.commits).clone();
        for f in told {
            if catch_unwind(AssertUnwindSafe(|| f(now))).is_err() {
                tracing::warn!("a store's commit hook panicked");
            }
        }
    }

    /// Why the store takes no write now, by its state: it ended (what ended it), or its owner's rule said "not ready"
    /// (the rule's text); none when it takes writes.
    fn refusal(&self) -> Option<Error> {
        match self.track.now() {
            crate::StoreState::Ended(end) => Some(Error::Ended(match end {
                crate::state::End::Failed(t) | crate::state::End::FileChanged(t) => t,
                other => format!("{other:?}"),
            })),
            crate::StoreState::NotReady(NotReady::Refused(text)) => Some(Error::NotReady(text)),
            crate::StoreState::NotReady(NotReady::Missing(why)) => Some(Error::NotReady(format!(
                "{}: cannot open: {why}",
                self.spec.path.display()
            ))),
            crate::StoreState::NotReady(NotReady::Replaced) => Some(Error::NotReady(format!(
                "{} was replaced and cannot be opened yet",
                self.spec.path.display()
            ))),
            _ => None,
        }
    }

    /// Every request of GROUP answered with what MAKE gives: none of it ran.
    fn refuse(group: Vec<(Seq, Req)>, make: impl Fn() -> Error) {
        for (_, req) in group {
            req.ask.end(Some(make()));
        }
    }

    /// The writes of GROUP are answered: the floor moves, the reads after commit it covers run, then the answers.
    fn answer(
        &mut self,
        answered: Vec<(Seq, Req, Option<Error>)>,
        keeper: &mut Keeper,
        beat: &saman::beat::Beat,
    ) {
        for (seq, _, _) in &answered {
            self.done.insert(*seq);
        }
        while self.done.remove(&(self.floor + 1)) {
            self.floor += 1;
        }
        let floor = self.floor;
        let (ready, parked): (Vec<_>, Vec<_>) =
            self.parked.drain(..).partition(|(s, _)| *s <= floor);
        self.parked = parked;
        for (_, req) in ready {
            self.read(req, keeper, beat);
        }
        for (_, req, refused) in answered {
            req.ask.end(refused);
        }
        let moved = self.acks.send_if_modified(|a| {
            let moved = *a != floor;
            *a = floor;
            moved
        });
        if moved {
            self.wake_owner();
        }
    }

    /// The owner's wake ([`Writes::on_acks`]), after the acks moved or the store ended; a panic in it is only logged.
    fn wake_owner(&self) {
        if let Some(wake) = &self.writes.on_acks
            && catch_unwind(AssertUnwindSafe(wake.as_ref())).is_err()
        {
            tracing::warn!("a store's owner wake panicked");
        }
    }

    /// One group: `BEGIN IMMEDIATE`, each write (in its own savepoint for `Isolate`), `COMMIT` (`ROLLBACK` when no write
    /// changed the file), then the publish hook, the reads after commit and the answers.
    fn group(
        &mut self,
        b: &saman::Blocking,
        group: Vec<(Seq, Req)>,
        keeper: &mut Keeper,
        beat: &saman::beat::Beat,
    ) {
        if !self.writable {
            return Serve::refuse(group, || Error::ReadOnly);
        }
        // the owner's rule said "not ready", or the file could not be made yet, or the open of a replaced file failed: the
        // open runs again for this group
        if let crate::StoreState::NotReady(
            NotReady::Refused(_) | NotReady::Missing(_) | NotReady::Replaced,
        ) = self.track.now()
        {
            self.reopen(b, keeper, None);
        }
        if let Some(e) = self.refusal() {
            let text = e.to_string();
            return Serve::refuse(group, || match &e {
                Error::Ended(t) => Error::Ended(t.clone()),
                _ => Error::NotReady(text.clone()),
            });
        }
        if let Some(why) = self.changed(b) {
            if self.writes.on_fail == OnFail::EndStore {
                // the owner of such a store counts on the acks, and the file that is there now does not hold what it wrote:
                // the store ends, makes no file and opens none. Its connections stay on the old file until the close
                let what = self.moved_text(&why);
                return self.end_store(group, Input::EndedByFile(what.clone()), &what);
            }
            // the group that sees another file is refused: its writes were meant for the file that was there. The new file
            // is opened first (owner, read lane, sync thread), then the refusal is answered: a caller's next read or
            // write, sent after the answer, finds only the new file's connections
            self.reopen(b, keeper, Some(why));
            return Serve::refuse(group, || Error::Replaced);
        }
        let at = group.first().map(|(_, r)| r.at);
        if let Some(at) = at {
            *saman::lock(&self.running) = Some((at, Instant::now()));
        }
        beat.busy(0);
        let ended = self.commit_group(group, beat);
        beat.idle();
        *saman::lock(&self.running) = None;
        match ended {
            Grouped::Committed { answered, took } => {
                // a group that was rolled back flushed nothing and left no frame in the log: no evidence for the pressure
                if let Some(took) = took {
                    // before any write of the group is answered: who has an answer reads a version that counts its write
                    self.count_change();
                    keeper.committed(Some(took));
                }
                self.answer(answered, keeper, beat);
            }
            Grouped::Failed { answered } => self.answer(answered, keeper, beat),
            Grouped::Ended { group, what } => {
                self.end_store(group, Input::Grouped(Some(what.clone())), &what);
            }
        }
    }

    /// The store ends by INPUT, in `EndStore`: no write of GROUP is answered as written, WHAT says why.
    fn end_store(&mut self, group: Vec<(Seq, Req)>, input: Input, what: &str) {
        self.track.transition(input);
        Serve::refuse(group, || Error::Ended(what.to_string()));
        // reads after commit that wait for a write of a store that ended get no write
        for (_, req) in self.parked.drain(..) {
            req.ask.end(Some(Error::Ended(what.to_string())));
        }
        // the owner learns the end as it learns an ack: it reads the state when woken
        self.wake_owner();
    }

    /// The transaction of one group.
    fn commit_group(&mut self, group: Vec<(Seq, Req)>, beat: &saman::beat::Beat) -> Grouped {
        let on_fail = self.writes.on_fail;
        let fail = |group: Vec<(Seq, Req)>, text: String, busy: bool| match on_fail {
            OnFail::Isolate => Grouped::Failed {
                answered: group
                    .into_iter()
                    .map(|(s, r)| (s, r, Some(group_failed(&text, busy))))
                    .collect(),
            },
            OnFail::EndStore => Grouped::Ended { group, what: text },
        };
        if let Err(e) = self.conn.execute_batch("BEGIN IMMEDIATE") {
            return fail(group, e.to_string(), busy(&e));
        }
        let mut ran: Vec<(Seq, Req, bool)> = Vec::with_capacity(group.len());
        let mut done: Vec<Done> = Vec::new();
        // whether a write of the group may have changed the file: only then is there something to commit
        let mut wrote = false;
        let mut rest = group.into_iter();
        while let Some((seq, mut req)) = rest.next() {
            if let Some(t) = &self.touched {
                saman::lock(t).clear();
            }
            let ran_as = match on_fail {
                OnFail::Isolate => {
                    let sp = self.conn.execute_batch("SAVEPOINT urdr_write");
                    let ran_as = match sp {
                        Ok(()) => req.ask.run(&mut self.conn, seq),
                        Err(_) => Ran::Failed,
                    };
                    if ran_as == Ran::Failed
                        && !self.conn.is_autocommit()
                        && let Err(e) = self.conn.execute_batch("ROLLBACK TO urdr_write")
                    {
                        tracing::debug!(error = %e, "urdr: a write's savepoint did not roll back");
                    }
                    if !self.conn.is_autocommit()
                        && let Err(e) = self.conn.execute_batch("RELEASE urdr_write")
                    {
                        tracing::debug!(error = %e, "urdr: a write's savepoint was not released");
                    }
                    ran_as
                }
                OnFail::EndStore => req.ask.run(&mut self.conn, seq),
            };
            let ok = ran_as != Ran::Failed;
            wrote |= ran_as == Ran::Wrote;
            if self.conn.is_autocommit() {
                // SQLite rolled the whole transaction back (a full disk, an I/O error): nothing of the group stays
                ran.push((seq, req, ok));
                let all: Vec<(Seq, Req)> = ran
                    .into_iter()
                    .map(|(s, r, _)| (s, r))
                    .chain(rest)
                    .collect();
                return fail(all, "SQLite rolled the group back".into(), false);
            }
            if !ok && on_fail == OnFail::EndStore {
                rollback(&self.conn);
                let all: Vec<(Seq, Req)> = ran
                    .into_iter()
                    .map(|(s, r, _)| (s, r))
                    .chain(std::iter::once((seq, req)))
                    .chain(rest)
                    .collect();
                return Grouped::Ended {
                    group: all,
                    what: format!("a write of the group failed ({})", seq),
                };
            }
            if ok {
                let rows = self
                    .touched
                    .as_ref()
                    .map(|t| std::mem::take(&mut *saman::lock(t)))
                    .unwrap_or_default();
                done.push(Done { seq, rows });
            }
            ran.push((seq, req, ok));
        }
        let took = if wrote {
            #[cfg(any(test, feature = "test-hooks"))]
            if let Some(h) = &self.writes.before_commit {
                h(ran.len());
            }
            let began = stund::real::instant();
            if let Err(e) = commit(&self.conn, beat) {
                // a failed COMMIT can leave the transaction open (a deferred constraint, BUSY): end it
                if !self.conn.is_autocommit() {
                    rollback(&self.conn);
                }
                let group = ran.into_iter().map(|(s, r, _)| (s, r)).collect();
                return fail(group, e.to_string(), busy(&e));
            }
            Some(began.elapsed())
        } else {
            // no write changed the file. A COMMIT here still writes the log (a page that a rolled-back savepoint touched
            // stays dirty: two frames, 8 KB), and that write wakes who watches the file's folder
            rollback(&self.conn);
            None
        };
        if let Some(publish) = &self.writes.publish
            && !done.is_empty()
            && catch_unwind(AssertUnwindSafe(|| publish(&self.conn, &done, took))).is_err()
        {
            tracing::warn!("a store's publish hook panicked");
        }
        Grouped::Committed {
            answered: ran.into_iter().map(|(s, r, _)| (s, r, None)).collect(),
            took,
        }
    }
}

/// How a group's transaction ended.
enum Grouped {
    /// Ended well: every write answers its own outcome. TOOK is the time of the `COMMIT`; none: no write changed the file,
    /// and the group was rolled back.
    Committed {
        answered: Vec<(Seq, Req, Option<Error>)>,
        took: Option<std::time::Duration>,
    },
    /// Not committed, in `Isolate`: every write answers the group's failure.
    Failed {
        answered: Vec<(Seq, Req, Option<Error>)>,
    },
    /// Not committed, in `EndStore`: the store ends, and no write of the group is answered as written.
    Ended {
        group: Vec<(Seq, Req)>,
        what: String,
    },
}
