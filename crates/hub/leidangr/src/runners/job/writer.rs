//! The one writer of `jobs.db` (hub supervisor design, "S3b-2 stage 2"). The queue's owner thread decides from memory and
//! stages each turn's rows in one [`Batch`]; the writer thread `jobs-writer` owns the writing connection, commits the
//! batches (a group of up to [`GROUP`] in one transaction, `synchronous = FULL`), publishes the change of each on the bus,
//! and then acknowledges the last batch it committed: it stores the number in [`Shared::acked`] and wakes the owner. Any
//! failure aborts the whole group: nothing of it is acknowledged or published, the writer ends and says why
//! ([`Shared::failure`]); the owner ends with it.
//!
//! A [`Sink::Inline`] commits each batch on the caller's thread at once, for the tests of the store itself.
//!
//! The writer is an entity with one owner, the store, and one state type ([`WriterState`]); a writer thread holds its
//! file's lease ([`Lease`]) until its connection is closed, so a second writer of one file cannot open beside it.

#[cfg(any(test, feature = "test-support"))]
use super::publish::Changes;
use super::publish::STORE;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};

/// How often a bounded wait for the writer looks at the clock again (a wait on a channel has no clock of its own).
const LOOK: std::time::Duration = std::time::Duration::from_millis(5);

/// What a bounded wait on a channel came to.
pub(super) enum Waited<T> {
    /// The answer.
    Got(T),
    /// The sender ended with no answer.
    Gone,
    /// The bound passed first.
    Late,
}

/// What RX gives within BOUND on the hub's clock (stund's: the hub's own, or a test's `stund::Manual`, which this thread
/// may have inherited).
pub(super) fn recv_until<T>(
    b: &saman::Blocking,
    rx: &mpsc::Receiver<T>,
    bound: std::time::Duration,
) -> Waited<T> {
    let until = crate::clock::now() + bound;
    loop {
        match saman::recv_timeout(b, rx, LOOK) {
            Ok(v) => return Waited::Got(v),
            Err(mpsc::RecvTimeoutError::Disconnected) => return Waited::Gone,
            Err(mpsc::RecvTimeoutError::Timeout) if crate::clock::now() >= until => {
                return Waited::Late;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

/// [`recv_until`]'s answer; none when the sender ended or the bound passed.
pub(super) fn recv_within<T>(
    b: &saman::Blocking,
    rx: &mpsc::Receiver<T>,
    bound: std::time::Duration,
) -> Option<T> {
    match recv_until(b, rx, bound) {
        Waited::Got(v) => Some(v),
        Waited::Gone | Waited::Late => None,
    }
}

/// Why the writer thread ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WriterEnd {
    /// It was told to end ([`Writer::close`]), after every batch sent before.
    Closed,
    /// A group did not commit: the error. Nothing of the group is acknowledged.
    Failed(String),
    /// A test's crash between the queue and the ack ([`Pause::crash`]): what it held is not committed.
    Crashed,
    /// Its thread panicked.
    Panicked,
}

/// What the writer thread is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriterCall {
    /// It waits for a message.
    Idle,
    /// It commits a group whose last batch is SEQ.
    Commit { seq: u64 },
    /// It runs a read over its connection.
    Read,
    /// A test holds it ([`Writer::pause`]).
    Held,
}

/// The writer's state, as its owner (the store) sees it. Its one writer is [`Writer`] itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WriterState {
    /// It takes batches.
    Open,
    /// It was told to end after the batches sent before, at SINCE ([`super::store::clock_ms`]).
    Closing { since: u64 },
    /// Its thread has ended and is joined: its connection is closed and its file's lease is free.
    Ended { reason: WriterEnd },
    /// The close's bound passed and its thread is alive in CALL, which began at SINCE: it keeps its connection and its
    /// file's lease until it ends.
    Stuck { since: u64, call: WriterCall },
}

/// A file's lease: the exclusive lock of `<file>.writer`, held by its writer thread from before the open of its
/// connection until that connection is closed (the lock goes with the descriptor, or with the process). While it is held,
/// no other writer of the file opens, in this process or another: the lock is the open file's, not the process's.
pub(super) struct Lease {
    /// Held, never read: the lock lives as long as this descriptor.
    _lock: std::fs::File,
}

impl Lease {
    /// The lease of the file at PATH; refused while another writer holds it.
    pub(super) fn take(b: &saman::Blocking, path: &Path) -> villa::Result<Lease> {
        let abs = std::path::absolute(path).map_err(villa::Error::from)?;
        let mut name = abs.into_os_string();
        name.push(".writer");
        let lock = PathBuf::from(name);
        let f = eitri::open_lock(b, &lock, 0o600)
            .map_err(|e| villa::Error::unavailable(format!("{}: {e}", lock.display())))?;
        match f.try_lock() {
            Ok(()) => Ok(Lease { _lock: f }),
            Err(std::fs::TryLockError::WouldBlock) => Err(villa::Error::new(
                villa::Kind::Conflict,
                format!(
                    "{} has a writer that has not ended: a second one does not open",
                    path.display()
                ),
            )),
            Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
        }
    }
}

/// A write of the queue's own rows, run by the writer in its transaction.
pub type RowOp = Box<dyn FnOnce(&urdr::Connection) -> Result<(), urdr::Error> + Send>;

/// How many batches the writer commits in one transaction.
pub(super) const GROUP: usize = 64;

/// A read the writer makes after the commit of the batch that holds it (so it sees that batch and every one before it): its
/// answer goes where the closure sends it.
pub type Post = Box<dyn FnOnce(&urdr::Connection) + Send>;

/// One owner turn's rows.
#[derive(Default)]
pub struct Batch {
    /// Its number: one more than the batch before it (set when the owner sends it).
    pub seq: u64,
    /// The store's version after it, when it wrote jobs: published on the bus after the commit.
    pub version: Option<u64>,
    /// The jobs it wrote (for the change on the bus).
    pub ids: Vec<String>,
    /// The rows, in order.
    pub ops: Vec<RowOp>,
    /// The reads that wait for this batch's commit ([`Post`]).
    pub posts: Vec<Post>,
}

impl Batch {
    pub(super) fn is_empty(&self) -> bool {
        self.ops.is_empty() && self.version.is_none() && self.posts.is_empty()
    }
}

/// What the writer and the owner share.
pub struct Shared {
    /// The last batch the writer committed and published.
    pub acked: AtomicU64,
    failure: Mutex<Option<String>>,
    wake: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// The checks that ended in a commit and are not told yet: the writer fills it in the transaction that ends them, the
    /// owner takes them after the ack ([`Shared::take_ended`]).
    ended: Mutex<Vec<runstav::methods::runners::CheckEnded>>,
    /// The checks (by id) that a commit opened or whose stage jobs ended: the writer fills it in the transaction, and its
    /// publish point names them on the bus ([`transition`]).
    touched: Mutex<std::collections::BTreeSet<String>>,
    /// What the thread does now, and since when ([`super::store::clock_ms`]): written by the thread only.
    call: Mutex<(WriterCall, u64)>,
    /// Why the thread ended: written by the thread only, as it ends.
    end: Mutex<Option<WriterEnd>>,
}

impl Default for Shared {
    fn default() -> Shared {
        Shared {
            acked: AtomicU64::new(0),
            failure: Mutex::new(None),
            wake: Mutex::new(None),
            ended: Mutex::new(vec![]),
            touched: Mutex::new(Default::default()),
            call: Mutex::new((WriterCall::Idle, 0)),
            end: Mutex::new(None),
        }
    }
}

impl Shared {
    /// What the writer thread does now, and since when.
    pub fn call(&self) -> (WriterCall, u64) {
        *saman::lock(&self.call)
    }

    /// The thread is in CALL from now on.
    fn in_call(&self, call: WriterCall) {
        *saman::lock(&self.call) = (call, super::store::clock_ms());
    }

    /// The thread ends, for WHY.
    fn ends(&self, why: WriterEnd) {
        *saman::lock(&self.end) = Some(why);
    }

    /// A check ended in the transaction the writer runs now.
    pub fn push_ended(&self, e: runstav::methods::runners::CheckEnded) {
        saman::lock(&self.ended).push(e);
    }

    /// Check ID was opened, or a stage job of it ended, in the transaction the writer runs now.
    pub fn touch(&self, id: &str) {
        saman::lock(&self.touched).insert(id.to_string());
    }

    /// The checks touched in the commits so far, once.
    fn take_touched(&self) -> std::collections::BTreeSet<String> {
        std::mem::take(&mut *saman::lock(&self.touched))
    }

    /// The checks that ended in the commits so far, once.
    pub fn take_ended(&self) -> Vec<runstav::methods::runners::CheckEnded> {
        std::mem::take(&mut *saman::lock(&self.ended))
    }

    /// Why the writer ended, when a group failed.
    pub fn failure(&self) -> Option<String> {
        saman::lock(&self.failure).clone()
    }

    /// The writer (or the owner, when it cannot send) says why no batch will be acknowledged any more, and wakes the owner.
    pub fn fail_with(&self, why: String) {
        *saman::lock(&self.failure) = Some(why);
        self.wake();
    }

    /// Whether a commit ended a check that the owner has not taken.
    pub fn has_ended(&self) -> bool {
        !saman::lock(&self.ended).is_empty()
    }

    fn wake(&self) {
        let f = saman::lock(&self.wake).clone();
        if let Some(f) = f {
            f();
        }
    }

    /// What runs on each ack and on a failure: it wakes the owner.
    pub fn on_ack(&self, f: Arc<dyn Fn() + Send + Sync>) {
        *saman::lock(&self.wake) = Some(f);
    }
}

enum Wmsg {
    Batch(Batch),
    Bus(straumr::Bus),
    /// The writer says it is here (every batch before is committed and acknowledged), then blocks until the sender of the
    /// receiver is dropped (the tests hold it).
    Pause(mpsc::Receiver<()>, mpsc::Sender<()>),
    /// The writer ends after the messages before it; it answers when it is done.
    Close(mpsc::Sender<()>),
    /// A read over the connection, after every batch sent before it.
    Post(Post),
}

/// The thread that owns the writing connection, and its state ([`WriterState`], written here only).
pub struct Writer {
    tx: mpsc::Sender<Wmsg>,
    /// Some until the thread is joined ([`WriterState::Ended`]).
    thread: Option<std::thread::JoinHandle<()>>,
    state: WriterState,
    pub shared: Arc<Shared>,
}

/// While it lives, the writer thread takes no batch (a test holds it to look at a store whose writer is slow).
pub struct Pause(Option<mpsc::Sender<()>>);

impl Pause {
    /// A pause that holds nothing.
    pub fn none() -> Pause {
        Pause(None)
    }

    /// The writer takes batches again.
    pub fn release(mut self) {
        self.0.take();
    }

    /// The process ends here, for the writer: it ends with no commit of what it was sent while held (a test's crash between
    /// the queue and the ack).
    #[cfg(test)]
    pub fn crash(mut self) {
        if let Some(hold) = self.0.take() {
            saman::delivered(hold.send(()), "the writer's crash");
        }
    }
}

impl Writer {
    /// The writer thread over C, the connection to the file whose LEASE it holds until C is closed.
    pub(super) fn start(c: urdr::Connection, lease: Lease) -> villa::Result<Writer> {
        let (tx, rx) = mpsc::channel();
        let shared = Arc::new(Shared::default());
        let s = shared.clone();
        let thread = saman::spawn_thread("jobs-writer", move |b| {
            // the connection is closed when `run` returns, and only then is the lease free
            run(b, c, rx, s);
            drop(lease);
        })?;
        Ok(Writer {
            tx,
            thread: Some(thread),
            state: WriterState::Open,
            shared,
        })
    }

    /// Its state now.
    pub fn state(&self) -> &WriterState {
        &self.state
    }

    /// B is the writer's to commit. False when the writer has ended.
    pub fn send(&self, b: Batch) -> bool {
        self.tx.send(Wmsg::Batch(b)).is_ok()
    }

    /// P runs over the connection after every batch sent before it.
    pub fn post(&self, p: Post) {
        // a writer that has ended drops it: the reader gets no answer
        drop(self.tx.send(Wmsg::Post(p)));
    }

    /// Every commit from now on is published on BUS.
    pub fn bus(&self, bus: straumr::Bus) {
        saman::delivered(self.tx.send(Wmsg::Bus(bus)), "the writer's bus");
    }

    /// The writer takes no batch until the returned guard is dropped. This returns when the writer is held: every batch sent
    /// before is committed and acknowledged by then (a test's look at a slow disk; the wait is bounded).
    pub fn pause(&self, b: &saman::Blocking) -> Pause {
        let (hold, wait) = mpsc::channel();
        let (reached, here) = mpsc::channel();
        saman::delivered(
            self.tx.send(Wmsg::Pause(wait, reached)),
            "the writer's pause",
        );
        if recv_within(b, &here, super::store::CLOSE_BOUND).is_none() {
            tracing::debug!("runners: the job store's writer did not reach its pause");
        }
        Pause(Some(hold))
    }

    /// The writer is told to end after every batch sent before this call, and waited for at most BOUND on the hub's
    /// clock: `Ended` (its thread joined, with the reason it recorded) or `Stuck` (alive past the bound, in the call it
    /// is in). A thread that ended without the close's answer (a failure, a crash) is `Ended`: the join returns at once.
    pub fn close(&mut self, b: &saman::Blocking, bound: std::time::Duration) -> WriterState {
        let Some(thread) = self.thread.take() else {
            return self.state.clone();
        };
        if self.state == WriterState::Open {
            self.state = WriterState::Closing {
                since: super::store::clock_ms(),
            };
        }
        let (done, wait) = mpsc::channel();
        let waited = if self.tx.send(Wmsg::Close(done)).is_ok() {
            recv_until(b, &wait, bound)
        } else {
            Waited::Gone
        };
        self.state = match waited {
            Waited::Late => {
                self.thread = Some(thread);
                let (call, since) = self.shared.call();
                WriterState::Stuck { since, call }
            }
            Waited::Got(()) | Waited::Gone => WriterState::Ended {
                reason: self.joined(b, thread),
            },
        };
        self.state.clone()
    }

    /// A writer told to end ([`Writer::close`]) is waited for with no bound: `Ended`. Only the forced end's wait calls it
    /// (the process ends first when the writer does not).
    pub fn join(&mut self, b: &saman::Blocking) -> WriterState {
        if let Some(thread) = self.thread.take() {
            self.state = WriterState::Ended {
                reason: self.joined(b, thread),
            };
        }
        self.state.clone()
    }

    /// THREAD, which has ended or ends now, joined: why it ended.
    fn joined(&self, b: &saman::Blocking, thread: std::thread::JoinHandle<()>) -> WriterEnd {
        match saman::join(b, thread) {
            Ok(()) => saman::lock(&self.shared.end)
                .clone()
                .unwrap_or(WriterEnd::Closed),
            Err(_) => {
                tracing::error!("runners: the job store's writer thread ended in a panic");
                WriterEnd::Panicked
            }
        }
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        // a drop never waits: the owner's `close` is the one end. A stuck thread keeps its connection and its file's lease
        // until it ends; a thread still open ends when `tx` drops with this value (it commits what was sent, then ends).
        match &self.state {
            WriterState::Stuck { since, call } => tracing::error!(
                "runners: the job store's writer is dropped stuck in {call:?} since {since} ms: its file stays leased \
                 until it ends"
            ),
            WriterState::Open | WriterState::Closing { .. } if self.thread.is_some() => {
                tracing::error!(
                    "runners: the job store's writer is dropped without its close: it ends after what it was sent, and \
                     its file stays leased until then"
                );
            }
            _ => {}
        }
    }
}

/// The writer's loop.
fn run(b2: &saman::Blocking, c: urdr::Connection, rx: mpsc::Receiver<Wmsg>, shared: Arc<Shared>) {
    let mut bus: Option<straumr::Bus> = None;
    let mut next = saman::recv(b2, &rx).ok();
    while let Some(m) = next.take() {
        match m {
            Wmsg::Bus(b) => bus = Some(b),
            Wmsg::Post(p) => {
                shared.in_call(WriterCall::Read);
                p(&c);
            }
            Wmsg::Pause(wait, reached) => {
                shared.in_call(WriterCall::Held);
                saman::delivered(reached.send(()), "the writer's pause reached");
                // held until the guard is dropped (the sender ends: `recv` fails, which is the release); a message on it is
                // a test's crash ([`Pause::crash`]): the writer ends with no commit of what waits
                if saman::recv(b2, &wait).is_ok() {
                    tracing::debug!("runners: the job store's writer ends at a test's crash");
                    shared.ends(WriterEnd::Crashed);
                    return;
                }
            }
            Wmsg::Close(done) => {
                shared.ends(WriterEnd::Closed);
                saman::delivered(done.send(()), "the writer's close");
                return;
            }
            Wmsg::Batch(first) => {
                let mut group = vec![first];
                // the batches already queued, up to the group's size; another message ends the group
                while group.len() < GROUP {
                    match rx.try_recv() {
                        Ok(Wmsg::Batch(b)) => group.push(b),
                        Ok(other) => {
                            next = Some(other);
                            break;
                        }
                        Err(_) => break,
                    }
                }
                let last = group.last().map_or(0, |b| b.seq);
                let versions: Vec<(u64, Vec<String>)> = group
                    .iter()
                    .filter_map(|b| b.version.map(|v| (v, b.ids.clone())))
                    .collect();
                let posts: Vec<Post> = group
                    .iter_mut()
                    .flat_map(|b| std::mem::take(&mut b.posts))
                    .collect();
                shared.in_call(WriterCall::Commit { seq: last });
                if let Err(e) = commit(&c, group) {
                    tracing::error!("runners: the job store's writer stops: {e}");
                    shared.ends(WriterEnd::Failed(e.clone()));
                    shared.fail_with(e);
                    return;
                }
                transition(&c, bus.as_ref(), versions, &shared);
                // the reads that waited for this commit see it
                for p in posts {
                    p(&c);
                }
                shared.acked.store(last, Ordering::Release);
                shared.wake();
            }
        }
        shared.in_call(WriterCall::Idle);
        if next.is_none() {
            next = saman::recv(b2, &rx).ok();
        }
    }
    // every sender is gone (the store was dropped): what was sent is committed
    shared.ends(WriterEnd::Closed);
}

/// GROUP's batches in one transaction: all or none.
pub(super) fn commit(c: &urdr::Connection, group: Vec<Batch>) -> Result<(), String> {
    let tx = c
        .unchecked_transaction()
        .map_err(|e| format!("a transaction does not open: {e}"))?;
    for b in group {
        let seq = b.seq;
        for op in b.ops {
            op(&tx).map_err(|e| format!("batch {seq}: {e}"))?;
        }
    }
    tx.commit().map_err(|e| format!("the commit: {e}"))
}

/// The one publish point (the store's `transition` of its commits): the change of each committed batch that wrote jobs,
/// on BUS, in order, after the commit.
pub(super) fn transition(
    c: &urdr::Connection,
    bus: Option<&straumr::Bus>,
    versions: Vec<(u64, Vec<String>)>,
    shared: &Shared,
) {
    let Some(bus) = bus else {
        // nobody listens: the touched checks are not kept for a listener that comes later (it resyncs from the owner)
        shared.take_touched();
        return;
    };
    if versions.is_empty() {
        // no version to name them under: they go with the next change that has one
        return;
    }
    // the checks of the whole group go with its last change: a delta names entities, the reader reads the owner
    let mut checks = shared.take_touched();
    let instance = urdr::version::instance(c).unwrap_or_default();
    let last = versions.len() - 1;
    for (n, (version, ids)) in versions.into_iter().enumerate() {
        bus.publish(straumr::Change::new(
            straumr::StoreId::from(STORE),
            instance.clone(),
            version,
            None,
            straumr::Delta::Jobs {
                ids: ids.into_iter().collect(),
                checks: if n == last {
                    std::mem::take(&mut checks)
                } else {
                    Default::default()
                },
            },
        ));
    }
}

/// Where a store's batches are committed.
pub(super) enum Sink {
    /// The writer thread.
    Thread(Writer),
    /// The caller's thread, at once (the tests of the store itself): every batch is committed when it is sent.
    #[cfg(any(test, feature = "test-support"))]
    Inline {
        c: urdr::Connection,
        changes: Changes,
        shared: Arc<Shared>,
    },
}

impl Sink {
    pub(super) fn shared(&self) -> &Arc<Shared> {
        match self {
            Sink::Thread(w) => &w.shared,
            #[cfg(any(test, feature = "test-support"))]
            Sink::Inline { shared, .. } => shared,
        }
    }

    /// B sent; false when the writer has ended. Inline, the batch is committed before this returns.
    pub(super) fn send(&mut self, b: Batch) -> Result<bool, String> {
        match self {
            Sink::Thread(w) => Ok(w.send(b)),
            #[cfg(any(test, feature = "test-support"))]
            Sink::Inline { c, changes, shared } => {
                let mut b = b;
                let (seq, versions) = (
                    b.seq,
                    b.version.map(|v| (v, b.ids.clone())).into_iter().collect(),
                );
                let posts = std::mem::take(&mut b.posts);
                commit(c, vec![b])?;
                transition(c, changes.bus(), versions, shared);
                for p in posts {
                    p(c);
                }
                shared.acked.store(seq, Ordering::Release);
                Ok(true)
            }
        }
    }

    /// P runs over the connection after every batch sent before it (at once, inline).
    pub(super) fn post(&self, p: Post) {
        match self {
            Sink::Thread(w) => w.post(p),
            #[cfg(any(test, feature = "test-support"))]
            Sink::Inline { c, .. } => p(c),
        }
    }

    /// [`Writer::close`] (the inline sink has no thread: it is `Ended` at once).
    pub(super) fn close(&mut self, b: &saman::Blocking, bound: std::time::Duration) -> WriterState {
        match self {
            Sink::Thread(w) => w.close(b, bound),
            #[cfg(any(test, feature = "test-support"))]
            Sink::Inline { .. } => WriterState::Ended {
                reason: WriterEnd::Closed,
            },
        }
    }

    /// [`Writer::join`].
    pub(super) fn join(&mut self, b: &saman::Blocking) -> WriterState {
        match self {
            Sink::Thread(w) => w.join(b),
            #[cfg(any(test, feature = "test-support"))]
            Sink::Inline { .. } => WriterState::Ended {
                reason: WriterEnd::Closed,
            },
        }
    }

    /// [`Writer::state`] (the inline sink is always open).
    pub(super) fn state(&self) -> WriterState {
        match self {
            Sink::Thread(w) => w.state().clone(),
            #[cfg(any(test, feature = "test-support"))]
            Sink::Inline { .. } => WriterState::Open,
        }
    }

    /// A pause of the thread, or of nothing (inline).
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn pause(&self, b: &saman::Blocking) -> Pause {
        match self {
            Sink::Thread(w) => w.pause(b),
            Sink::Inline { .. } => Pause::none(),
        }
    }

    pub(super) fn bus(&mut self, bus: straumr::Bus) {
        match self {
            Sink::Thread(w) => w.bus(bus),
            #[cfg(any(test, feature = "test-support"))]
            Sink::Inline { changes, .. } => changes.set(bus),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::publish::Cmd;
    use super::super::store::Store;
    use super::super::testkit::{ctx, job, placed};
    use super::super::transition::Event;

    fn cmd<'a>(actor: &'a str, req: &'a str) -> Cmd<'a> {
        Cmd { actor, req }
    }

    fn placed_event() -> Event {
        placed(super::super::phase::Site::Runner("r1".into()), 1, 100)
    }

    // [D] pure (finding 5): one version per batch. Two commands of one turn report the same version, the store's version
    // after the turn is that one, and the next turn takes the next.
    #[test]
    fn one_batch_has_one_version() {
        saman::entry(|b2| {
            let dir = tempfile::tempdir().unwrap();
            let mut s = Store::open_writer(b2, &dir.path().join("jobs.db")).unwrap();
            let c = ctx(100);
            s.enter(job("xa", &[]), None, &c).unwrap();
            s.enter(job("xb", &[]), None, &c).unwrap();
            s.seal();
            s.flush(b2);
            let before = s.version();
            let a = s
                .apply_as(&cmd("t", "1"), "xa", None, placed_event(), &c)
                .unwrap();
            let b = s
                .apply_as(&cmd("t", "2"), "xb", None, placed_event(), &c)
                .unwrap();
            assert_eq!(a.version, b.version, "one turn, one version");
            assert_eq!(a.version, before + 1);
            s.seal();
            s.flush(b2);
            assert_eq!(s.version(), before + 1, "the file holds the same version");
        })
        .unwrap();
    }

    // [D] pure (finding 7): a duplicate command names the batch of the original, so its answer can wait for that ack.
    #[test]
    fn a_duplicate_names_the_batch_of_the_original() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let mut s = Store::open_writer(b, &dir.path().join("jobs.db")).unwrap();
            let c = ctx(100);
            s.enter(job("xa", &[]), None, &c).unwrap();
            s.seal();
            s.flush(b);
            let hold = s.pause_writer(b);
            let first = s
                .apply_as(&cmd("t", "1"), "xa", None, placed_event(), &c)
                .unwrap();
            s.seal();
            let batch = s.outcome_batch(&cmd("t", "1"));
            assert_eq!(batch, Some(s.seq()), "the original's batch is the one sent");
            let again = s
                .apply_as(&cmd("t", "1"), "xa", None, placed_event(), &c)
                .unwrap();
            assert_eq!(again, first, "the first outcome again");
            assert_eq!(
                s.outcome_batch(&cmd("t", "1")),
                batch,
                "still the original's"
            );
            assert!(s.acked() < s.seq(), "the writer is held");
            hold.release();
            s.flush(b);
            assert_eq!(s.acked(), s.seq());
        })
        .unwrap();
    }

    // [D] pure (finding 8): one bad batch in a group: nothing of the group is acknowledged or kept, the writer ends and says
    // why, and the file holds what it held before the group.
    #[test]
    fn a_bad_batch_in_the_middle_of_a_group_acks_none_of_it() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("jobs.db");
            let mut s = Store::open_writer(b, &file).unwrap();
            let c = ctx(100);
            let hold = s.pause_writer(b);
            s.enter(job("xa", &[]), None, &c).unwrap();
            s.seal();
            s.fail_next_batch();
            s.enter(job("xb", &[]), None, &c).unwrap();
            s.seal();
            s.enter(job("xc", &[]), None, &c).unwrap();
            s.seal();
            assert_eq!(s.seq(), 3, "three batches wait");
            hold.release();
            s.flush(b);
            assert_eq!(s.acked(), 0, "none of the group is acknowledged");
            assert!(s.failure().is_some(), "the writer says why it ended");
            drop(s);
            let read = Store::open(b, &file).unwrap();
            assert!(read.jobs().is_empty(), "none of the group is in the file");
        })
        .unwrap();
    }

    // [D] pure (finding 12): every derived field is read again from the file at the next start: the jobs with their revs,
    // the version, the outcomes kept for duplicates; the epoch is one more.
    #[test]
    fn every_derived_field_is_rebuilt_from_the_file() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("jobs.db");
            let mut s = Store::open_writer(b, &file).unwrap();
            let c = ctx(100);
            s.enter(job("xa", &[]), None, &c).unwrap();
            s.enter(job("xb", &["xa"]), None, &c).unwrap();
            s.seal();
            s.apply_as(&cmd("t", "1"), "xa", None, placed_event(), &c)
                .unwrap();
            s.seal();
            s.flush(b);
            let (jobs, version, rev, epoch) = (s.jobs(), s.version(), s.rev("xa"), s.epoch());
            // a drop does not wait for the writer: the file is free again after the close
            assert!(matches!(
                s.close(b, super::super::store::CLOSE_BOUND),
                super::WriterState::Ended { .. }
            ));
            drop(s);
            let mut again = Store::open_writer(b, &file).unwrap();
            assert_eq!(again.jobs(), jobs, "the jobs");
            assert_eq!(again.version(), version, "the version");
            // the shown rev carries the epoch in its high half: the count is the same, the epoch is one more
            let low = |r: Option<u64>| r.map(|r| r & 0xFFFF_FFFF);
            assert_eq!(low(again.rev("xa")), low(rev), "the rev");
            assert!(again.epoch() > epoch, "the epoch is one more");
            assert!(
                again.outcome_batch(&cmd("t", "1")).is_some(),
                "the outcome kept for a duplicate"
            );
            let dup = again
                .apply_as(&cmd("t", "1"), "xa", None, placed_event(), &c)
                .unwrap();
            assert_eq!(
                dup.version, version,
                "a duplicate answers with the first version"
            );
            again.flush(b);
        })
        .unwrap();
    }

    /// A `stund::Manual` as this thread's clock: the writer thread a store opens after it inherits it.
    fn manual() -> (stund::Manual, stund::ThreadClock) {
        let c = stund::Manual::default();
        let on = c.on_this_thread();
        (c, on)
    }

    // [D] pure (M12): how far the writer is behind: the batches sent and not acknowledged, and the age of the oldest on the
    // hub's clock. Past the stall bound it stalls, past the age bound it holds new starts, and the ack ends both.
    #[test]
    fn the_writer_behind_ages_on_the_hub_clock_and_ends_at_the_ack() {
        saman::entry(|b2| {
            use super::super::store::{Behind, WRITER_ACK_BOUND, WRITER_AGE_MAX};
            let (clock, _on) = manual();
            let dir = tempfile::tempdir().unwrap();
            let mut s = Store::open_writer(b2, &dir.path().join("jobs.db")).unwrap();
            let c = ctx(100);
            let hold = s.pause_writer(b2);
            s.enter(job("xa", &[]), None, &c).unwrap();
            s.seal();
            s.enter(job("xb", &[]), None, &c).unwrap();
            s.seal();
            let b = s.behind();
            assert_eq!(
                (b.depth, b.age_ms),
                (2, 0),
                "two batches wait, none for long"
            );
            assert!(!b.stalled());
            clock.advance(WRITER_ACK_BOUND + std::time::Duration::from_millis(500));
            let b = s.behind();
            assert_eq!(b.age_ms, 2500, "the oldest's age on the hub's clock");
            assert!(b.stalled(), "no ack past the stall bound");
            assert!(!b.holds_starts(), "not yet past the age bound");
            clock.advance(WRITER_AGE_MAX);
            assert!(s.behind().holds_starts(), "past the age bound");
            hold.release();
            s.flush(b2);
            assert_eq!(s.behind(), Behind::default(), "the ack ends it");
        })
        .unwrap();
    }

    // [D] pure (store batch 6c): the store's channel is bounded. While the store thread is held, the owner holds new
    // starts (`StoreBehind`) long before the channel is full; a seal that meets a full channel never blocks the owner and
    // never ends the store: its batch waits in the owner's open batch and goes with the next seal. After the hold every
    // batch is committed, in order.
    #[test]
    fn a_full_store_channel_is_store_behind_not_a_blocked_owner() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let mut s = Store::open_writer(b, &dir.path().join("jobs.db")).unwrap();
            let hold = s.pause_writer(b);
            let mut first_hold = None;
            for i in 0..300u32 {
                s.write_rows(super::super::store::row_op(move |tx| {
                    urdr::set_meta(tx, "n", &i.to_string()).map_err(super::super::store::db)
                }))
                .unwrap();
                s.seal();
                if first_hold.is_none() && s.behind().holds_starts() {
                    first_hold = Some(i);
                }
                assert_eq!(s.failure(), None, "a full channel ends nothing ({i})");
            }
            assert!(
                first_hold.is_some_and(|i| i < 200),
                "starts are held before the channel is full: {first_hold:?}"
            );
            hold.release();
            s.flush(b);
            assert_eq!(s.acked(), s.seq(), "every batch is acknowledged");
            let last = s.later(|c| {
                c.query_row("select value from meta where key = 'n'", [], |r| {
                    r.get::<_, String>(0)
                })
                .ok()
            });
            s.flush(b);
            let mut last = last;
            assert_eq!(
                last.try_recv().ok().flatten().as_deref(),
                Some("299"),
                "the last batch is the last on the file"
            );
            assert!(!s.behind().holds_starts(), "the ack ends the hold");
        })
        .unwrap();
    }

    // [D] pure (store batch 6c, the manager's call): a seal that meets a full channel keeps its batch open and takes no
    // number; a second seal while the channel is full keeps it again; once the store thread takes requests again, the
    // next seal sends it, and nothing is lost
    #[test]
    fn a_seal_into_a_full_channel_keeps_its_batch_for_the_next_seal() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let mut s = Store::open_writer(b, &dir.path().join("jobs.db")).unwrap();
            let hold = s.pause_writer(b);
            let mut kept = None;
            for i in 0..400u32 {
                s.write_rows(super::super::store::row_op(move |tx| {
                    urdr::set_meta(tx, "n", &i.to_string()).map_err(super::super::store::db)
                }))
                .unwrap();
                let before = s.seq();
                s.seal();
                if s.batch_open() {
                    assert_eq!(s.seq(), before, "a kept batch takes no number");
                    kept = Some(i);
                    break;
                }
            }
            let i = kept.expect("a seal met the full channel");
            s.seal();
            assert!(s.batch_open(), "the channel is still full: kept again");
            hold.release();
            s.flush(b);
            assert!(!s.batch_open(), "the next seal sent it");
            assert_eq!(s.acked(), s.seq(), "every batch is acknowledged");
            let mut last = s.later(|c| {
                c.query_row("select value from meta where key = 'n'", [], |r| {
                    r.get::<_, String>(0)
                })
                .ok()
            });
            s.flush(b);
            assert_eq!(
                last.try_recv().ok().flatten(),
                Some(i.to_string()),
                "the kept batch is on the file"
            );
        })
        .unwrap();
    }

    // [D] pure (store batch 6c): jobs.db opens on the hub's one `Disks`: an open hold of those disks holds its open
    #[test]
    fn the_job_store_opens_on_the_hubs_disks() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let disks = urdr::disk::Disks::default();
            disks.hold_open(true);
            let (path, d2) = (dir.path().join("jobs.db"), disks.clone());
            let opening = saman::spawn_thread("test-jobs-open", move |b| {
                Store::open_writer_on(b, &path, &d2).map(drop)
            })
            .unwrap();
            skuld::wait_until("the open waits in the hub's disks", 10, || {
                (disks.held_opens() == 1).then_some(())
            });
            disks.hold_open(false);
            saman::join(b, opening).unwrap().unwrap();
        })
        .unwrap();
    }

    // [D] pure (store batch 6c): the job store commits on its urdr store's thread; no thread of its own writes jobs.db
    #[test]
    fn the_job_store_commits_on_the_urdr_store_thread() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let mut s = Store::open_writer(b, &dir.path().join("jobs.db")).unwrap();
            let mut name = s.later(|_| std::thread::current().name().map(str::to_string));
            s.flush(b);
            assert_eq!(
                name.try_recv().ok().flatten().as_deref(),
                Some("urdr:jobs.db")
            );
        })
        .unwrap();
    }

    // [D] pure (M12, test 16): a close with a held writer ends at its bound on the hub's clock, not after real time: a
    // thread moves the test's clock while the close waits.
    #[test]
    fn a_close_with_a_held_writer_ends_at_its_bound_on_the_hub_clock() {
        saman::entry(|b2| {
            let (clock, _on) = manual();
            let dir = tempfile::tempdir().unwrap();
            let mut s = Store::open_writer(b2, &dir.path().join("jobs.db")).unwrap();
            let hold = s.pause_writer(b2);
            s.enter(job("xa", &[]), None, &ctx(100)).unwrap();
            s.seal();
            let (stop, stopped) = std::sync::mpsc::channel::<()>();
            let mover = saman::spawn_thread("clock-mover", move |b| {
                while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
                    saman::recv_timeout(b, &stopped, std::time::Duration::from_millis(5))
                {
                    clock.advance(std::time::Duration::from_secs(1));
                }
            })
            .unwrap();
            let began = stund::real::instant();
            let closed = s.close(b2, super::super::store::CLOSE_BOUND);
            drop(stop);
            saman::join(b2, mover).unwrap();
            assert!(
                matches!(
                    closed,
                    super::WriterState::Stuck {
                        call: super::WriterCall::Held,
                        ..
                    }
                ),
                "the held writer did not end within the bound: {closed:?}"
            );
            assert!(
                began.elapsed() < std::time::Duration::from_secs(10),
                "the bound is on the hub's clock, not on real time"
            );
            hold.release();
            assert_eq!(
                s.join_writer(b2),
                super::WriterState::Ended {
                    reason: super::WriterEnd::Closed
                }
            );
        })
        .unwrap();
    }

    // [D] pure (red 2 of `hs2-r1`): a writer that ended at a crash before it read the close (its answer's sender went with
    // it) is `Ended` with the crash as its reason, at once: never read as a writer past its bound.
    #[test]
    fn a_writer_that_ended_at_a_crash_closes_as_ended() {
        saman::entry(|b| {
            let (_clock, _on) = manual();
            let dir = tempfile::tempdir().unwrap();
            let mut s = Store::open_writer(b, &dir.path().join("jobs.db")).unwrap();
            let hold = s.pause_writer(b);
            s.enter(job("xa", &[]), None, &ctx(100)).unwrap();
            s.seal();
            hold.crash();
            // the clock stands still: only an answer or the thread's end ends this wait
            assert_eq!(
                s.close(b, super::super::store::CLOSE_BOUND),
                super::WriterState::Ended {
                    reason: super::WriterEnd::Crashed
                }
            );
            assert!(
                Store::open_writer(b, &dir.path().join("jobs.db")).is_ok(),
                "its file is free"
            );
        })
        .unwrap();
    }

    // [D] pure: one writer per file, by type. A stuck writer keeps its file's lease: neither a second store nor the
    // store's own reopen opens a writer beside it; once it ended, both open.
    #[test]
    fn a_stuck_writer_keeps_its_file_and_no_second_writer_opens() {
        saman::entry(|b| {
            let (_clock, _on) = manual();
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("jobs.db");
            let mut s = Store::open_writer(b, &file).unwrap();
            let hold = s.pause_writer(b);
            s.enter(job("xa", &[]), None, &ctx(100)).unwrap();
            s.seal();
            let state = s.close(b, std::time::Duration::ZERO);
            assert!(
                matches!(
                    state,
                    super::WriterState::Stuck {
                        call: super::WriterCall::Held,
                        ..
                    }
                ),
                "{state:?}"
            );
            let second = Store::open_writer(b, &file)
                .err()
                .expect("a second writer is refused");
            assert_eq!(second.kind(), villa::Kind::Conflict, "{second:?}");
            assert!(s.reopen(b).is_err(), "the store's own reopen is refused");
            hold.release();
            assert_eq!(
                s.join_writer(b),
                super::WriterState::Ended {
                    reason: super::WriterEnd::Closed
                }
            );
            s.reopen(b).expect("the reopen after the end");
            assert!(s.get("xa").is_some(), "the held batch was committed");
        })
        .unwrap();
    }

    // [D] pure: the prune drops the outcomes kept for duplicates that are old and on the file; one whose batch waits for
    // the writer stays, old or not, so its duplicate still waits for that ack.
    #[test]
    fn the_prune_keeps_the_outcomes_whose_batch_waits() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let mut s = Store::open_writer(b, &dir.path().join("jobs.db")).unwrap();
            s.enter(job("xa", &[]), None, &ctx(100)).unwrap();
            s.enter(job("xb", &[]), None, &ctx(100)).unwrap();
            s.apply_as(&cmd("t", "old"), "xa", None, placed_event(), &ctx(100))
                .unwrap();
            s.seal();
            s.flush(b);
            let hold = s.pause_writer(b);
            s.apply_as(&cmd("t", "held"), "xb", None, placed_event(), &ctx(100))
                .unwrap();
            s.seal();
            s.prune(1000).unwrap();
            s.seal();
            assert_eq!(
                s.outcome_batch(&cmd("t", "old")),
                None,
                "old and on the file"
            );
            assert!(
                s.outcome_batch(&cmd("t", "held")).is_some(),
                "its batch waits: kept"
            );
            hold.release();
            s.flush(b);
            s.prune(1000).unwrap();
            s.seal();
            s.flush(b);
            assert_eq!(
                s.outcome_batch(&cmd("t", "held")),
                None,
                "acknowledged now: pruned"
            );
        })
        .unwrap();
    }

    use proptest::prelude::*;

    /// One step of test 19's run: enter job I (needing the one before it), or place, stop or end it as command N.
    #[derive(Clone, Debug)]
    enum Step {
        Enter(usize),
        Place(usize, u8),
        Stop(usize, u8),
        End(usize, u8),
        Seal,
    }

    fn step() -> impl Strategy<Value = Step> {
        prop_oneof![
            (0usize..4).prop_map(Step::Enter),
            (0usize..4, 0u8..3).prop_map(|(i, n)| Step::Place(i, n)),
            (0usize..4, 0u8..3).prop_map(|(i, n)| Step::Stop(i, n)),
            (0usize..4, 0u8..3).prop_map(|(i, n)| Step::End(i, n)),
            Just(Step::Seal),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 24, ..ProptestConfig::default() })]

        // [D] property (temp jobs.db per case; test 19 of the stage 2 design, finding 12): after a random run, a store
        // opened on the file derives what the live one holds: the version, each job's rev, the held jobs' index and the
        // outcomes kept for duplicates; its epoch is one more.
        #[test]
        fn every_derived_field_is_rebuilt_from_the_file_after_any_run(
            steps in proptest::collection::vec(step(), 1..30),
        ) {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("jobs.db");
            let mut s = saman::entry(|b| Store::open_writer(b, &file)).unwrap().unwrap();
            let c = ctx(100);
            let ids = ["xa", "xb", "xc", "xd"];
            for st in &steps {
                let tried = match st {
                    Step::Enter(i) => {
                        let needs: Vec<&str> = if *i > 0 { vec![ids[i - 1]] } else { vec![] };
                        s.get(ids[*i]).is_none() && s.enter(job(ids[*i], &needs), None, &c).is_ok()
                    }
                    Step::Place(i, n) => s
                        .apply_as(&cmd("p", &n.to_string()), ids[*i], None, placed_event(), &c)
                        .is_ok(),
                    Step::Stop(i, n) => {
                        let stop = super::super::phase::Stop { by: "you".into(), at: 100 };
                        s.apply_as(&cmd("s", &n.to_string()), ids[*i], None, Event::Stop(stop), &c)
                            .is_ok()
                    }
                    Step::End(i, n) => s
                        .apply_as(
                            &cmd("e", &n.to_string()),
                            ids[*i],
                            None,
                            Event::verdict(forseti::Verdict::Pass),
                            &c,
                        )
                        .is_ok(),
                    Step::Seal => {
                        s.seal();
                        true
                    }
                };
                if !tried {
                    // refused: the live store holds what it held before, as the file does
                    continue;
                }
            }
            s.seal();
            let (live, epoch, closed) = saman::entry(|b| {
                s.flush(b);
                let (live, epoch) = (s.derived(), s.epoch());
                // one writing connection: the old one ends before the file opens again
                let closed = s.close(b, super::super::CLOSE_BOUND);
                (live, epoch, closed)
            })
            .unwrap();
            prop_assert!(
                matches!(closed, super::super::WriterState::Ended { .. }),
                "the writer ends: {:?}",
                closed
            );
            drop(s);
            let again = saman::entry(|b| Store::open_writer(b, &file)).unwrap().unwrap();
            prop_assert_eq!(again.derived(), live);
            prop_assert!(again.epoch() > epoch, "the epoch is one more");
        }
    }
}
