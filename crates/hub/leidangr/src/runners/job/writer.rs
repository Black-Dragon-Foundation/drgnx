//! The commit path of `jobs.db` (store batch 6c). The queue's owner thread decides from memory and stages each turn's rows
//! in one [`Batch`]; the batch goes to the file's urdr store ([`urdr::Store`]) as one write with no answer
//! ([`urdr::Handle::enqueue`]), and the store thread commits it in a group of up to [`GROUP`] writes in one transaction
//! (`OnFail::EndStore`, `Commit::Durable`). After each commit the store's publish hook puts the change of each committed
//! batch on the bus; then the store's acks move and its wake ([`urdr::Writes::on_acks`]) wakes the owner. A failed group
//! ends the store: nothing of it is acknowledged or published, the store's state says why, and the owner ends with it.
//!
//! A [`Sink::Inline`] commits each batch on the caller's thread at once, for the tests of the store itself.
//!
//! The urdr store holds the file's lease (`<file>.writer`) until its connection is closed, so a second writer of one file
//! cannot open beside it; its state ([`urdr::StoreState`]) is the commit path's one state.

#[cfg(any(test, feature = "test-support"))]
use super::publish::Changes;
use super::publish::STORE;
use std::path::Path;
#[cfg(any(test, feature = "test-support"))]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};

/// How often a bounded wait for the writer looks at the clock again (a wait on a channel has no clock of its own).
const LOOK: std::time::Duration = std::time::Duration::from_millis(5);

/// What a bounded wait on a channel came to.
pub(super) enum Waited<T> {
    /// The answer.
    Got(T),
    /// The sender ended with no answer.
    Gone,
    /// The bound passed first, on the clock that DEADLINE names.
    Late(Deadline),
}

/// Which deadline of a bounded wait ended it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Deadline {
    /// The clock the thread reads (the hub's, or a test's virtual one): the bound as a protocol or the hub sets it.
    Virtual,
    /// The system's clock: an answer that never came (a lost answer), also while a virtual clock stands still.
    Real,
}

/// What RX gives within BOUND on the hub's clock (stund's: the hub's own, or a test's `stund::Manual`, which this thread
/// may have inherited), and within BOUND of real time: [`Waited::Late`] names the deadline that ended it.
pub(super) fn recv_until<T>(
    b: &saman::Blocking,
    rx: &mpsc::Receiver<T>,
    bound: std::time::Duration,
) -> Waited<T> {
    let until = crate::clock::now() + bound;
    // and on the system's clock: a lost answer ends the wait also while a virtual clock stands still
    let real_until = crate::clock::real_now() + bound;
    loop {
        match saman::recv_timeout(b, rx, LOOK) {
            Ok(v) => return Waited::Got(v),
            Err(mpsc::RecvTimeoutError::Disconnected) => return Waited::Gone,
            Err(mpsc::RecvTimeoutError::Timeout) if crate::clock::now() >= until => {
                return Waited::Late(Deadline::Virtual);
            }
            Err(mpsc::RecvTimeoutError::Timeout) if crate::clock::real_now() >= real_until => {
                tracing::debug!(
                    "runners: a wait for the job store's writer ended at its real deadline: a lost answer"
                );
                return Waited::Late(Deadline::Real);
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
        Waited::Gone => None,
        Waited::Late(deadline) => {
            tracing::debug!(
                ?deadline,
                "runners: a bounded wait on the job store ended at its deadline"
            );
            None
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

/// A batch's row ops and its reads, held until the store's write body takes them (or a full queue gives them back).
type BatchBody = (Vec<RowOp>, Vec<Post>);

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

/// What the store thread and the owner share: the facts a commit hands to the owner after its ack, and the owner's wake.
/// None of it is a state of the store (that is [`urdr::StoreState`]) or of a job (that is the job store's).
#[derive(Default)]
pub struct Shared {
    /// The owner's wake, and the flushes that wait for the next ack ([`Shared::wake`]).
    wake: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    waiters: Mutex<Vec<mpsc::Sender<()>>>,
    /// The checks that ended in a commit and are not told yet: the store thread fills it in the transaction that ends
    /// them, the owner takes them after the ack ([`Shared::take_ended`]).
    ended: Mutex<Vec<runstav::methods::runners::CheckEnded>>,
    /// The jobs whose tree a commit found not to compile, with the stage that said so (`check::early_stops`): the store
    /// thread fills it in the transaction of that end, the owner stops them after the ack ([`Shared::take_stops`]). Lost
    /// with the process: a restart lets them go on, and they end red by themselves.
    stops: Mutex<Vec<(String, super::phase::By)>>,
    /// The checks (by id) that a commit opened or whose stage jobs ended: filled in the transaction, and the publish hook
    /// names them on the bus ([`transition`]).
    touched: Mutex<std::collections::BTreeSet<String>>,
    /// The changes of the batches of the running group that wrote jobs (version, ids), in order: each batch's write adds
    /// its own in the transaction, and the publish hook takes them after the commit.
    staged: Mutex<Vec<(u64, Vec<String>)>>,
    /// The reads of the running group's batches ([`Post`]), in order: each batch's write adds its own, and the publish hook
    /// runs them after the commit, before the ack.
    reads: Mutex<Vec<Post>>,
    /// The bus the commits publish on, once the hub gives one.
    bus: Mutex<Option<straumr::Bus>>,
}

impl Shared {
    /// A check ended in the transaction the writer runs now.
    pub fn push_ended(&self, e: runstav::methods::runners::CheckEnded) {
        saman::lock(&self.ended).push(e);
    }

    /// Job ID is to stop, because of BY, as the transaction the writer runs now found.
    pub fn push_stop(&self, id: String, by: super::phase::By) {
        saman::lock(&self.stops).push((id, by));
    }

    /// The jobs that the commits so far want stopped, once.
    pub fn take_stops(&self) -> Vec<(String, super::phase::By)> {
        std::mem::take(&mut *saman::lock(&self.stops))
    }

    pub fn has_stops(&self) -> bool {
        !saman::lock(&self.stops).is_empty()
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

    /// Whether a commit ended a check that the owner has not taken.
    pub fn has_ended(&self) -> bool {
        !saman::lock(&self.ended).is_empty()
    }

    /// The store's acks moved or the store ended: the owner is woken, and every flush that waits looks again.
    pub(super) fn wake(&self) {
        let f = saman::lock(&self.wake).clone();
        if let Some(f) = f {
            f();
        }
        for w in saman::lock(&self.waiters).drain(..) {
            // a flush that stopped waiting dropped its receiver: nothing to tell
            saman::delivered(w.send(()), "a flush's wake");
        }
    }

    /// A receiver that hears the next [`Shared::wake`] (a flush's wait).
    pub(super) fn next_wake(&self) -> mpsc::Receiver<()> {
        let (tx, rx) = mpsc::channel();
        saman::lock(&self.waiters).push(tx);
        rx
    }

    /// What runs on each ack and on a failure: it wakes the owner.
    pub fn on_ack(&self, f: Arc<dyn Fn() + Send + Sync>) {
        *saman::lock(&self.wake) = Some(f);
    }
}

/// The file's urdr store, which commits the batches: its thread owns the writing connection and the file's lease.
pub struct Writer {
    store: urdr::Store,
    handle: urdr::Handle,
    acks: urdr::writes::Acks,
    /// The number of the store's first write (the start's read and its epoch): batch N is the store's write `base + N`,
    /// as only the owner hands writes to this store.
    base: urdr::Seq,
    /// The hub's disks, which the store is on (and the next store of the file after a restart).
    disks: urdr::disk::Disks,
    pub shared: Arc<Shared>,
    /// A test's crash ([`Pause::crash`]): the store thread panics before its next commit.
    #[cfg(any(test, feature = "test-support"))]
    crash: Arc<AtomicBool>,
}

/// What a send of a batch came to.
pub(super) enum Sent {
    /// The batch, with its reads, is the store's.
    Taken,
    /// The channel is full: the batch, whole, back to the owner's open batch (it goes with the next seal).
    Full(Batch),
    /// The store has ended: its state says why.
    Ended,
}

/// The error of an urdr store as the job store gives it: a writer of the file that has not ended is a conflict.
pub(super) fn of_store(e: urdr::Error) -> villa::Error {
    match e {
        urdr::Error::Leased { .. } => villa::Error::new(villa::Kind::Conflict, e.to_string()),
        other => super::store::db(other),
    }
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

    /// The process ends here, for the store thread: it ends with no commit of what it was sent while held (a test's crash
    /// between the queue and the ack): it panics before its next commit.
    #[cfg(test)]
    pub fn crash(mut self) {
        if let Some(hold) = self.0.take() {
            saman::delivered(hold.send(()), "the writer's crash");
        }
    }
}

/// What the store's first write found in the file: its state (with the epoch of this start written) and the outbox's
/// effects.
pub(super) struct Started {
    pub mem: super::load::Loaded,
    pub epoch: u64,
    pub found: urdr::outbox::Start,
}

impl Writer {
    /// The urdr store of the `jobs.db` at PATH on DISKS (the hub's), and what its first write found: the file's state, read
    /// and its epoch written in one transaction on the store thread. Refused (`Conflict`) while another writer of the file
    /// lives (the store's lease), and when the file MUST_EXIST and does not.
    pub(super) fn start(
        b: &saman::Blocking,
        path: &Path,
        must_exist: bool,
        disks: &urdr::disk::Disks,
    ) -> villa::Result<(Writer, Started)> {
        let shared = Arc::new(Shared::default());
        let s = shared.clone();
        let publish: urdr::writes::Publish = Arc::new(move |c, _done, _took| {
            // the changes of the group's batches, staged by their writes in the transaction that just committed
            let versions = std::mem::take(&mut *saman::lock(&s.staged));
            let bus = saman::lock(&s.bus).clone();
            transition(c, bus.as_ref(), versions, &s);
            // the reads that waited for these batches see them; they run before the ack wakes the owner
            let reads = std::mem::take(&mut *saman::lock(&s.reads));
            for p in reads {
                p(c);
            }
        });
        let w = shared.clone();
        #[cfg_attr(not(any(test, feature = "test-support")), expect(unused_mut))]
        let mut writes = urdr::Writes {
            on_fail: urdr::OnFail::EndStore,
            group: GROUP,
            publish: Some(publish),
            on_acks: Some(Arc::new(move || w.wake())),
            ..Default::default()
        };
        #[cfg(any(test, feature = "test-support"))]
        let crash = Arc::new(AtomicBool::new(false));
        #[cfg(any(test, feature = "test-support"))]
        {
            let crashed = crash.clone();
            writes.before_commit = Some(Arc::new(move |_| {
                assert!(
                    !crashed.load(Ordering::SeqCst),
                    "a test's crash: the store thread ends before this commit"
                );
            }));
        }
        let spec = urdr::StoreSpec {
            path: path.to_path_buf(),
            mode: urdr::Mode::ReadWrite { file_mode: 0o600 },
            must_exist,
            schema: Some(&crate::jobs_db::SCHEMA),
        };
        let (store, handle) =
            urdr::Store::spawn_writes(b, spec, disks, saman::beat::Health::Service, writes)
                .map_err(of_store)?;
        // the start: the file's state read and the epoch written, in the store's first write; its answer after the commit
        let slot: Arc<Mutex<Option<villa::Result<Started>>>> = Arc::default();
        let put = slot.clone();
        let base = handle
            .enqueue(move |c| {
                // the outbox first, then the file's state: the order of the open before the store thread
                let started = urdr::outbox::on_start(c, STORE)
                    .map_err(super::store::db)
                    .and_then(|found| {
                        let (mem, epoch) = super::store::Store::start_from(c)?;
                        Ok(Started { mem, epoch, found })
                    });
                let refused = started
                    .as_ref()
                    .err()
                    .map(|e| urdr::Error::Refused(e.message().to_string()));
                *saman::lock(&put) = Some(started);
                refused.map_or(Ok(()), Err)
            })
            .map_err(of_store)?;
        let (tx, rx) = mpsc::channel();
        let take = slot.clone();
        handle
            .after_commit_post(base, move |_| {
                saman::delivered(tx.send(saman::lock(&take).take()), "the job store's start");
            })
            .map_err(of_store)?;
        // a failed start ends the store (`EndStore`): its read is dropped unrun, and the state says why
        let started = match saman::recv(b, &rx) {
            Ok(Some(started)) => started,
            Ok(None) | Err(_) => match saman::lock(&slot).take() {
                Some(Err(e)) => Err(e),
                _ => Err(villa::Error::unavailable(format!(
                    "{}: the job store did not start: {:?}",
                    path.display(),
                    store.state()
                ))),
            },
        };
        let started = match started {
            Ok(s) => s,
            // the store has no owner yet: its thread is ended here, with the lease of the file
            Err(e) => {
                store.close(super::store::CLOSE_BOUND);
                return Err(e);
            }
        };
        let acks = handle.acks();
        Ok((
            Writer {
                store,
                handle,
                acks,
                base,
                disks: disks.clone(),
                shared,
                #[cfg(any(test, feature = "test-support"))]
                crash,
            },
            started,
        ))
    }

    /// The hub's disks the store is on.
    pub(super) fn disks(&self) -> &urdr::disk::Disks {
        &self.disks
    }

    /// The store's state now: the commit path's one state.
    pub fn state(&self) -> urdr::StoreState {
        self.store.state()
    }

    /// The last batch the store committed and published.
    pub fn acked(&self) -> u64 {
        self.acks.borrow().saturating_sub(self.base)
    }

    /// How many requests wait in the store's queue (its bound is [`urdr::QUEUE`]).
    pub fn queued(&self) -> usize {
        self.handle.queued()
    }

    /// Batch B (numbered by the owner) handed to the store as one write, with its reads: the write stages them, and the
    /// publish hook runs them after the group's commit and before its ack (as the reads of the old writer ran), so what
    /// they send is there when the owner hears the ack. Never a wait: a full queue gives the batch back whole.
    pub(super) fn send(&self, b: Batch) -> Sent {
        let Batch {
            seq,
            version,
            ids,
            ops,
            posts,
        } = b;
        let parts: Arc<Mutex<Option<BatchBody>>> = Arc::new(Mutex::new(Some((ops, posts))));
        let body = parts.clone();
        let shared = self.shared.clone();
        let staged = version.map(|v| (v, ids.clone()));
        let sent = self.handle.enqueue(move |c| {
            let (ops, posts) = saman::lock(&body).take().unwrap_or_default();
            for op in ops {
                op(c).map_err(|e| {
                    tracing::error!("runners: the job store's batch {seq} fails: {e}");
                    urdr::Error::Refused(format!("batch {seq}: {e}"))
                })?;
            }
            if let Some(change) = staged {
                saman::lock(&shared.staged).push(change);
            }
            saman::lock(&shared.reads).extend(posts);
            Ok(())
        });
        let at = match sent {
            Ok(at) => at,
            Err(urdr::Error::Full) => {
                let (ops, posts) = saman::lock(&parts).take().unwrap_or_default();
                return Sent::Full(Batch {
                    seq,
                    version,
                    ids,
                    ops,
                    posts,
                });
            }
            Err(e) => {
                tracing::error!("runners: the job store takes no batch: {e}");
                return Sent::Ended;
            }
        };
        if at != self.base + seq {
            tracing::error!(
                "runners: the job store's batch {seq} is its write {at}, not {}: another writer hands writes to it",
                self.base + seq
            );
        }
        Sent::Taken
    }

    /// Every commit from now on is published on BUS.
    pub fn bus(&self, bus: straumr::Bus) {
        *saman::lock(&self.shared.bus) = Some(bus);
    }

    /// The handle whose [`urdr::Handle::read`] reads the file on the store's reader threads.
    pub(super) fn reader(&self) -> urdr::Handle {
        self.handle.clone()
    }

    /// P runs on the store thread after the commit of batch SEQ (and every one before it). A full queue refuses it. Only
    /// a test's pause and read use it.
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn post(&self, seq: u64, p: Post) -> villa::Result<()> {
        self.handle
            .after_commit_post(self.base + seq, p)
            .map_err(of_store)
    }

    /// The store thread takes no batch until the returned guard is dropped. This returns when the thread is held: every
    /// batch up to SEQ is committed and acknowledged by then (a test's look at a slow disk; the wait is bounded).
    #[cfg(any(test, feature = "test-support"))]
    pub fn pause(&self, b: &saman::Blocking, seq: u64) -> Pause {
        let (hold, wait) = mpsc::channel::<()>();
        let (reached, here) = mpsc::channel();
        let crash = self.crash.clone();
        let posted = self.post(
            seq,
            Box::new(move |_| {
                saman::delivered(reached.send(()), "the store's pause reached");
                // held until the guard is dropped (the sender ends: the wait fails, which is the release); a message on it
                // is a test's crash ([`Pause::crash`]): the next commit does not happen
                if let Ok(Ok(())) = saman::entry(|b| saman::recv(b, &wait)) {
                    tracing::debug!("runners: the job store ends at a test's crash");
                    crash.store(true, Ordering::SeqCst);
                }
            }),
        );
        if let Err(e) = posted {
            tracing::debug!("runners: the job store's pause was not taken: {e}");
            return Pause::none();
        }
        if recv_within(b, &here, super::store::CLOSE_BOUND).is_none() {
            tracing::debug!("runners: the job store did not reach its pause");
        }
        Pause(Some(hold))
    }

    /// The store is told to end after every batch sent before this call, and waited for at most BOUND on the hub's clock
    /// and at most BOUND of real time (a virtual clock that stands still does not hold the close open): `Ended` (its
    /// thread joined, with its own end) or `Stuck` (alive past the bound, in the call it runs).
    pub fn close(&self, b: &saman::Blocking, bound: std::time::Duration) -> urdr::StoreState {
        let stopper = self.store.stopper();
        stopper.ask();
        let until = crate::clock::now() + bound;
        let real_until = crate::clock::real_now() + bound;
        // no event says on the hub's clock that the thread has ended: the end is looked at every LOOK until the bound (a
        // protocol deadline: the hub's stop gives it). Nothing is ever sent here; the sender lives so that each wait is LOOK.
        let (_none, look) = mpsc::channel::<()>();
        while !stopper.ended()
            && crate::clock::now() < until
            && crate::clock::real_now() < real_until
        {
            match saman::recv_timeout(b, &look, LOOK) {
                Ok(()) | Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        // ended: the join gives the thread's own end at once; else `Stuck`, and the forced end's join follows
        self.store.close(std::time::Duration::ZERO)
    }

    /// A store whose close was `Stuck`, waited for with no bound: `Ended`. Only the forced end's wait calls it (the
    /// process ends first when the thread does not).
    pub fn join(&self) -> urdr::StoreState {
        self.store.join()
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        // a drop never waits on a stuck thread: the owner's `close` is the one end, and a stuck thread keeps its file's
        // lease until it ends
        if let urdr::StoreState::Stuck { since_ms, call } = self.store.state() {
            tracing::error!(
                "runners: the job store is dropped stuck in {call} since {since_ms} ms: its file stays leased until it ends"
            );
        }
    }
}

/// GROUP's batches in one transaction: all or none (the inline sink's commit).
#[cfg(any(test, feature = "test-support"))]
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
    /// The file's urdr store.
    Thread(Writer),
    /// The caller's thread, at once (the tests of the store itself): every batch is committed when it is sent.
    #[cfg(any(test, feature = "test-support"))]
    Inline {
        c: urdr::Connection,
        changes: Changes,
        shared: Arc<Shared>,
        /// The last batch committed, and why a commit failed (then no batch commits any more).
        acked: u64,
        failed: Option<String>,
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

    /// B handed over ([`Writer::send`]). Inline, the batch is committed before this returns.
    pub(super) fn send(&mut self, b: Batch) -> Sent {
        match self {
            Sink::Thread(w) => w.send(b),
            #[cfg(any(test, feature = "test-support"))]
            Sink::Inline {
                c,
                changes,
                shared,
                acked,
                failed,
            } => {
                if failed.is_some() {
                    return Sent::Ended;
                }
                let mut b = b;
                let (seq, versions) = (
                    b.seq,
                    b.version.map(|v| (v, b.ids.clone())).into_iter().collect(),
                );
                let posts = std::mem::take(&mut b.posts);
                if let Err(e) = commit(c, vec![b]) {
                    tracing::error!("runners: the job store's inline commit fails: {e}");
                    *failed = Some(e);
                    return Sent::Ended;
                }
                transition(c, changes.bus(), versions, shared);
                for p in posts {
                    p(c);
                }
                *acked = seq;
                Sent::Taken
            }
        }
    }

    /// P runs over the connection after batch SEQ and every one before it (at once, inline). Only a test's read uses it.
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn post(&self, seq: u64, p: Post) -> villa::Result<()> {
        match self {
            Sink::Thread(w) => w.post(seq, p),
            #[cfg(any(test, feature = "test-support"))]
            Sink::Inline { c, .. } => {
                p(c);
                Ok(())
            }
        }
    }

    /// The store's readers; none for an inline sink, which has its one connection.
    pub(super) fn reader(&self) -> Option<urdr::Handle> {
        match self {
            Sink::Thread(w) => Some(w.reader()),
            #[cfg(any(test, feature = "test-support"))]
            Sink::Inline { .. } => None,
        }
    }

    /// The last batch committed.
    pub(super) fn acked(&self) -> u64 {
        match self {
            Sink::Thread(w) => w.acked(),
            #[cfg(any(test, feature = "test-support"))]
            Sink::Inline { acked, .. } => *acked,
        }
    }

    /// How many requests wait in the store's queue (none inline).
    pub(super) fn queued(&self) -> usize {
        match self {
            Sink::Thread(w) => w.queued(),
            #[cfg(any(test, feature = "test-support"))]
            Sink::Inline { .. } => 0,
        }
    }

    /// Why no batch commits any more: a failed group, a file that was moved or replaced (with what the user can do), or a
    /// store thread that panicked.
    pub(super) fn failure(&self) -> Option<String> {
        match self {
            Sink::Thread(w) => match w.state() {
                urdr::StoreState::Ended(urdr::state::End::Failed(why)) => Some(why),
                urdr::StoreState::Ended(urdr::state::End::FileChanged(what)) => Some(format!(
                    "{what}, so nothing more is written. If you moved it: put the moved file back there, then `drgnx stop` and `drgnx ensure`. If it is lost: `drgnx stop`, `drgnx store restore jobs.db FILE` with your last backup, then `drgnx ensure`"
                )),
                urdr::StoreState::Ended(urdr::state::End::Panicked) => {
                    Some("the job store's thread panicked".into())
                }
                _ => None,
            },
            #[cfg(any(test, feature = "test-support"))]
            Sink::Inline { failed, .. } => failed.clone(),
        }
    }

    /// [`Writer::close`] (the inline sink has no thread: it is `Ended` at once).
    pub(super) fn close(
        &self,
        b: &saman::Blocking,
        bound: std::time::Duration,
    ) -> urdr::StoreState {
        match self {
            Sink::Thread(w) => w.close(b, bound),
            #[cfg(any(test, feature = "test-support"))]
            Sink::Inline { .. } => urdr::StoreState::Ended(urdr::state::End::Closed),
        }
    }

    /// [`Writer::join`].
    pub(super) fn join(&self) -> urdr::StoreState {
        match self {
            Sink::Thread(w) => w.join(),
            #[cfg(any(test, feature = "test-support"))]
            Sink::Inline { .. } => urdr::StoreState::Ended(urdr::state::End::Closed),
        }
    }

    /// [`Writer::state`] (the inline sink is always ready).
    pub(super) fn state(&self) -> urdr::StoreState {
        match self {
            Sink::Thread(w) => w.state(),
            #[cfg(any(test, feature = "test-support"))]
            Sink::Inline { .. } => urdr::StoreState::Ready,
        }
    }

    /// The hub's disks of the store (none inline).
    pub(super) fn disks(&self) -> Option<&urdr::disk::Disks> {
        match self {
            Sink::Thread(w) => Some(w.disks()),
            #[cfg(any(test, feature = "test-support"))]
            Sink::Inline { .. } => None,
        }
    }

    /// A pause of the store thread after batch SEQ, or of nothing (inline).
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn pause(&self, b: &saman::Blocking, seq: u64) -> Pause {
        match self {
            Sink::Thread(w) => w.pause(b, seq),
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

    // [D] pure (the c46 gate's 300 s hang) a bounded wait whose answer is lost ends at the real deadline too, also when the
    // thread's clock is a `stund::Manual` that never moves, and it says it was the real one
    #[test]
    fn a_lost_answer_ends_at_the_real_deadline_under_a_virtual_clock() {
        saman::entry(|b2| {
            let clock = stund::Manual::default();
            let _on = clock.on_this_thread();
            let (keep, rx) = std::sync::mpsc::channel::<()>();
            let (tx, done) = std::sync::mpsc::channel();
            let _waiter = saman::spawn_thread("t-wait", move |b| {
                let w = super::recv_until(b, &rx, std::time::Duration::from_millis(200));
                let which = match w {
                    super::Waited::Late(d) => Some(d),
                    _ => None,
                };
                saman::delivered(tx.send(which), "the wait's end");
            })
            .unwrap();
            let which = saman::recv_timeout(b2, &done, std::time::Duration::from_secs(10))
                .expect("the wait ended within real seconds");
            assert_eq!(which, Some(super::Deadline::Real));
            drop(keep);
        })
        .unwrap();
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
            s.flush(b2, forseti::sizing::StoreBounds::default().ask_bound());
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
            s.flush(b2, forseti::sizing::StoreBounds::default().ask_bound());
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
            s.flush(b, forseti::sizing::StoreBounds::default().ask_bound());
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
            s.flush(b, forseti::sizing::StoreBounds::default().ask_bound());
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
            s.flush(b, forseti::sizing::StoreBounds::default().ask_bound());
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
            s.flush(b, forseti::sizing::StoreBounds::default().ask_bound());
            let (jobs, version, rev, epoch) = (s.jobs(), s.version(), s.rev("xa"), s.epoch());
            // a drop does not wait for the writer: the file is free again after the close
            assert!(matches!(
                s.close(b, super::super::store::CLOSE_BOUND),
                urdr::StoreState::Ended(_)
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
            again.flush(b, forseti::sizing::StoreBounds::default().ask_bound());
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
            use super::super::store::{Behind, WRITER_ACK_BOUND};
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
            let bounds = forseti::sizing::StoreBounds::default();
            assert!(
                !b.holds_starts(false, &bounds),
                "not yet past the age bound"
            );
            clock.advance(std::time::Duration::from_secs(bounds.age_max_s));
            assert!(
                s.behind().holds_starts(false, &bounds),
                "past the age bound"
            );
            hold.release();
            s.flush(b2, forseti::sizing::StoreBounds::default().ask_bound());
            assert_eq!(s.behind(), Behind::default(), "the ack ends it");
        })
        .unwrap();
    }

    // [D] pure (R12 of the control-loops inventory): the hold follows `jobs.sizing.store`: past its depth or its age the
    // owner holds new starts, and a held owner starts again only once both are at half or less (the hysteresis)
    #[test]
    fn the_hold_follows_the_store_bounds_and_lets_go_at_half() {
        use super::super::store::Behind;
        let s = forseti::sizing::StoreBounds {
            depth_max: 4,
            age_max_s: 10,
            ask_bound_s: 1,
        };
        let at = |depth: u64, age_ms: u64| Behind {
            depth,
            age_ms,
            queued: 0,
        };
        assert!(!at(4, 0).holds_starts(false, &s), "at the depth bound");
        assert!(at(5, 0).holds_starts(false, &s), "past the depth bound");
        assert!(
            at(3, 0).holds_starts(true, &s),
            "held: above half it stays held"
        );
        assert!(!at(2, 0).holds_starts(true, &s), "held: at half it lets go");
        assert!(at(0, 10_001).holds_starts(false, &s), "past the age bound");
        assert!(
            at(0, 6_000).holds_starts(true, &s),
            "held: above half the age"
        );
        assert!(
            !at(0, 5_000).holds_starts(true, &s),
            "held: at half the age"
        );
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
                if first_hold.is_none()
                    && s.behind()
                        .holds_starts(false, &forseti::sizing::StoreBounds::default())
                {
                    first_hold = Some(i);
                }
                assert_eq!(s.failure(), None, "a full channel ends nothing ({i})");
            }
            assert!(
                first_hold.is_some_and(|i| i < 200),
                "starts are held before the channel is full: {first_hold:?}"
            );
            hold.release();
            s.flush(b, forseti::sizing::StoreBounds::default().ask_bound());
            assert_eq!(s.acked(), s.seq(), "every batch is acknowledged");
            let last = s.later(|c| {
                c.query_row("select value from meta where key = 'n'", [], |r| {
                    r.get::<_, String>(0)
                })
                .ok()
            });
            s.flush(b, forseti::sizing::StoreBounds::default().ask_bound());
            let mut last = last;
            assert_eq!(
                last.try_recv().ok().flatten().as_deref(),
                Some("299"),
                "the last batch is the last on the file"
            );
            assert!(
                !s.behind()
                    .holds_starts(true, &forseti::sizing::StoreBounds::default()),
                "the ack ends the hold"
            );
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
            s.flush(b, forseti::sizing::StoreBounds::default().ask_bound());
            assert!(!s.batch_open(), "the next seal sent it");
            assert_eq!(s.acked(), s.seq(), "every batch is acknowledged");
            let mut last = s.later(|c| {
                c.query_row("select value from meta where key = 'n'", [], |r| {
                    r.get::<_, String>(0)
                })
                .ok()
            });
            s.flush(b, forseti::sizing::StoreBounds::default().ask_bound());
            assert_eq!(
                last.try_recv().ok().flatten(),
                Some(i.to_string()),
                "the kept batch is on the file"
            );
        })
        .unwrap();
    }

    // [D] pure: a store that has ended takes no batch. What was written into it is never acknowledged, though every batch
    // before it is
    #[test]
    fn a_write_that_an_ended_store_did_not_take_is_never_acknowledged() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let mut s = Store::open_writer(b, &dir.path().join("jobs.db")).unwrap();
            assert_eq!(s.written_in(), s.acked(), "nothing is written");
            s.close(b, super::super::store::CLOSE_BOUND);
            s.write_rows(super::super::store::row_op(|tx| {
                urdr::set_meta(tx, "n", "1").map_err(super::super::store::db)
            }))
            .unwrap();
            s.seal();
            assert!(!s.batch_open(), "the store did not take it");
            assert!(s.written_in() > s.acked());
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

    // [D] pure: a jobs.db that must be there is not made at the first open, and not at an open after its store has ended
    #[test]
    fn a_job_store_that_must_exist_is_not_made_again() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("jobs.db");
            let disks = urdr::disk::Disks::default();
            assert!(Store::open_writer_at(b, &path, true, &disks).is_err());
            assert!(!eitri::fs::present(b, &path), "the first open");
            let mut made = Store::open_writer(b, &path).unwrap();
            assert!(made.close(b, super::super::store::CLOSE_BOUND).is_end());
            drop(made);

            let mut s = Store::open_writer_at(b, &path, true, &disks).unwrap();
            assert!(s.close(b, super::super::store::CLOSE_BOUND).is_end());
            let away = dir.path().join("away.db");
            eitri::rename_file(b, &path, &away).unwrap();
            assert!(s.reopen(b).is_err());
            let ended = s.ended().expect("the store has ended");
            assert!(Store::open_writer_after(b, &path, &ended, &disks).is_err());
            assert!(!eitri::fs::present(b, &path), "an open again");
            eitri::rename_file(b, &away, &path).unwrap();
            s.reopen(b).unwrap();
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
            s.flush(b, forseti::sizing::StoreBounds::default().ask_bound());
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
                matches!(closed, urdr::StoreState::Stuck { .. }),
                "the held writer did not end within the bound: {closed:?}"
            );
            assert!(
                began.elapsed() < std::time::Duration::from_secs(10),
                "the bound is on the hub's clock, not on real time"
            );
            hold.release();
            assert_eq!(
                s.join_writer(),
                urdr::StoreState::Ended(urdr::state::End::Closed)
            );
        })
        .unwrap();
    }

    // [D] pure (red 2 of `hs2-r1`): a store thread that ended at a crash before it read the close is `Ended(Panicked)`
    // (the crash is a panic before the commit), at once: never read as a writer past its bound.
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
                urdr::StoreState::Ended(urdr::state::End::Panicked)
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
            assert!(matches!(state, urdr::StoreState::Stuck { .. }), "{state:?}");
            let second = Store::open_writer(b, &file)
                .err()
                .expect("a second writer is refused");
            assert_eq!(second.kind(), villa::Kind::Conflict, "{second:?}");
            assert!(s.reopen(b).is_err(), "the store's own reopen is refused");
            hold.release();
            assert_eq!(
                s.join_writer(),
                urdr::StoreState::Ended(urdr::state::End::Closed)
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
            s.flush(b, forseti::sizing::StoreBounds::default().ask_bound());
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
            s.flush(b, forseti::sizing::StoreBounds::default().ask_bound());
            s.prune(1000).unwrap();
            s.seal();
            s.flush(b, forseti::sizing::StoreBounds::default().ask_bound());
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
                s.flush(b, forseti::sizing::StoreBounds::default().ask_bound());
                let (live, epoch) = (s.derived(), s.epoch());
                // one writing connection: the old one ends before the file opens again
                let closed = s.close(b, super::super::CLOSE_BOUND);
                (live, epoch, closed)
            })
            .unwrap();
            prop_assert!(
                matches!(closed, urdr::StoreState::Ended(_)),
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
