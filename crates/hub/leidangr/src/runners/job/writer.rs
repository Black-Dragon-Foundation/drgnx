//! The one writer of `jobs.db` (hub supervisor design, "S3b-2 stage 2"). The queue's owner thread decides from memory and
//! stages each turn's rows in one [`Batch`]; the writer thread `jobs-writer` owns the writing connection, commits the
//! batches (a group of up to [`GROUP`] in one transaction, `synchronous = FULL`), publishes the change of each on the bus,
//! and then acknowledges the last batch it committed: it stores the number in [`Shared::acked`] and wakes the owner. Any
//! failure aborts the whole group: nothing of it is acknowledged or published, the writer ends and says why
//! ([`Shared::failure`]); the owner ends with it.
//!
//! A [`Sink::Inline`] commits each batch on the caller's thread at once, for the tests of the store itself.

#[cfg(any(test, feature = "test-support"))]
use super::publish::Changes;
use super::publish::STORE;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};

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
#[derive(Default)]
pub struct Shared {
    /// The last batch the writer committed and published.
    pub acked: AtomicU64,
    failure: Mutex<Option<String>>,
    wake: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// The checks that ended in a commit and are not told yet: the writer fills it in the transaction that ends them, the
    /// owner takes them after the ack ([`Shared::take_ended`]).
    ended: Mutex<Vec<runstav::methods::runners::CheckEnded>>,
}

impl Shared {
    /// A check ended in the transaction the writer runs now.
    pub fn push_ended(&self, e: runstav::methods::runners::CheckEnded) {
        saman::lock(&self.ended).push(e);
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

/// The thread that owns the writing connection.
pub struct Writer {
    tx: mpsc::Sender<Wmsg>,
    thread: Option<std::thread::JoinHandle<()>>,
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
}

impl Writer {
    /// The writer thread over C.
    pub fn start(c: urdr::Connection) -> villa::Result<Writer> {
        let (tx, rx) = mpsc::channel();
        let shared = Arc::new(Shared::default());
        let s = shared.clone();
        let clock = saman::owner::inherit_clock();
        let thread = saman::spawn_thread("jobs-writer", move || {
            clock();
            run(c, rx, s)
        })?;
        Ok(Writer {
            tx,
            thread: Some(thread),
            shared,
        })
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
    pub fn pause(&self) -> Pause {
        let (hold, wait) = mpsc::channel();
        let (reached, here) = mpsc::channel();
        saman::delivered(
            self.tx.send(Wmsg::Pause(wait, reached)),
            "the writer's pause",
        );
        if here
            .recv_timeout(std::time::Duration::from_secs(30))
            .is_err()
        {
            tracing::debug!("runners: the job store's writer did not reach its pause");
        }
        Pause(Some(hold))
    }

    /// The writer ends after every batch sent before this call, and the thread is joined; false when it did not end within
    /// BOUND (the thread is left to end by itself).
    pub fn close(&mut self, bound: std::time::Duration) -> bool {
        let Some(thread) = self.thread.take() else {
            return true;
        };
        let (done, wait) = mpsc::channel();
        let sent = self.tx.send(Wmsg::Close(done)).is_ok();
        if sent && wait.recv_timeout(bound).is_err() {
            return false;
        }
        if thread.join().is_err() {
            tracing::error!("runners: the job store's writer thread ended in a panic");
        }
        true
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        // the channel closes with this sender: the thread commits what it holds and ends
        drop(self.thread.take());
    }
}

/// The writer's loop.
fn run(c: urdr::Connection, rx: mpsc::Receiver<Wmsg>, shared: Arc<Shared>) {
    let mut bus: Option<straumr::Bus> = None;
    let mut next = rx.recv().ok();
    while let Some(m) = next.take() {
        match m {
            Wmsg::Bus(b) => bus = Some(b),
            Wmsg::Post(p) => p(&c),
            Wmsg::Pause(wait, reached) => {
                saman::delivered(reached.send(()), "the writer's pause reached");
                // held until the guard is dropped (the sender ends: `recv` fails, which is the release)
                if wait.recv().is_ok() {
                    tracing::debug!("runners: the job store's writer was told to go on");
                }
            }
            Wmsg::Close(done) => {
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
                if let Err(e) = commit(&c, group) {
                    tracing::error!("runners: the job store's writer stops: {e}");
                    shared.fail_with(e);
                    return;
                }
                transition(&c, bus.as_ref(), versions);
                // the reads that waited for this commit see it
                for p in posts {
                    p(&c);
                }
                shared.acked.store(last, Ordering::Release);
                shared.wake();
            }
        }
        if next.is_none() {
            next = rx.recv().ok();
        }
    }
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
) {
    let Some(bus) = bus else {
        return;
    };
    let instance = urdr::version::instance(c).unwrap_or_default();
    for (version, ids) in versions {
        bus.publish(straumr::Change::new(
            straumr::StoreId::from(STORE),
            instance.clone(),
            version,
            None,
            straumr::Delta::Jobs {
                ids: ids.into_iter().collect(),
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
                transition(c, changes.bus(), versions);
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

    /// The thread's connection ends after every batch sent before (bounded); false when it did not (the inline sink has
    /// nothing to wait for).
    pub(super) fn close(&mut self, bound: std::time::Duration) -> bool {
        match self {
            Sink::Thread(w) => w.close(bound),
            #[cfg(any(test, feature = "test-support"))]
            Sink::Inline { .. } => true,
        }
    }

    /// A pause of the thread, or of nothing (inline).
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn pause(&self) -> Pause {
        match self {
            Sink::Thread(w) => w.pause(),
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
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open_writer(&dir.path().join("jobs.db")).unwrap();
        let c = ctx(100);
        s.enter(job("xa", &[]), None, &c).unwrap();
        s.enter(job("xb", &[]), None, &c).unwrap();
        s.seal();
        s.flush();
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
        s.flush();
        assert_eq!(s.version(), before + 1, "the file holds the same version");
    }

    // [D] pure (finding 7): a duplicate command names the batch of the original, so its answer can wait for that ack.
    #[test]
    fn a_duplicate_names_the_batch_of_the_original() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open_writer(&dir.path().join("jobs.db")).unwrap();
        let c = ctx(100);
        s.enter(job("xa", &[]), None, &c).unwrap();
        s.seal();
        s.flush();
        let hold = s.pause_writer();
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
        s.flush();
        assert_eq!(s.acked(), s.seq());
    }

    // [D] pure (finding 8): one bad batch in a group: nothing of the group is acknowledged or kept, the writer ends and says
    // why, and the file holds what it held before the group.
    #[test]
    fn a_bad_batch_in_the_middle_of_a_group_acks_none_of_it() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("jobs.db");
        let mut s = Store::open_writer(&file).unwrap();
        let c = ctx(100);
        let hold = s.pause_writer();
        s.enter(job("xa", &[]), None, &c).unwrap();
        s.seal();
        s.fail_next_batch();
        s.enter(job("xb", &[]), None, &c).unwrap();
        s.seal();
        s.enter(job("xc", &[]), None, &c).unwrap();
        s.seal();
        assert_eq!(s.seq(), 3, "three batches wait");
        hold.release();
        s.flush();
        assert_eq!(s.acked(), 0, "none of the group is acknowledged");
        assert!(s.failure().is_some(), "the writer says why it ended");
        drop(s);
        let read = Store::open(&file).unwrap();
        assert!(read.jobs().is_empty(), "none of the group is in the file");
    }

    // [D] pure (finding 12): every derived field is read again from the file at the next start: the jobs with their revs,
    // the version, the outcomes kept for duplicates; the epoch is one more.
    #[test]
    fn every_derived_field_is_rebuilt_from_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("jobs.db");
        let mut s = Store::open_writer(&file).unwrap();
        let c = ctx(100);
        s.enter(job("xa", &[]), None, &c).unwrap();
        s.enter(job("xb", &["xa"]), None, &c).unwrap();
        s.seal();
        s.apply_as(&cmd("t", "1"), "xa", None, placed_event(), &c)
            .unwrap();
        s.seal();
        s.flush();
        let (jobs, version, rev, epoch) = (s.jobs(), s.version(), s.rev("xa"), s.epoch());
        drop(s);
        let mut again = Store::open_writer(&file).unwrap();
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
        again.flush();
    }
}
