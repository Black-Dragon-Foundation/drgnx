//! An owner thread's mailbox (docs/develop/standards/concurrency.md, "Owner threads"): one thread owns a piece of
//! state, and everything else sends it messages. The pattern is the urdr writer's: a mailbox bounded by permits, a
//! `oneshot` reply for each request, and a thread that takes its messages in batches.
//!
//! - [`Mailbox::ask`] takes a permit, sends, and awaits the reply; on the owner thread itself it is an error (also in
//!   release builds), never a wait for itself.
//! - [`Mailbox::send`] takes a permit and sends with no reply (back-pressure for a flood).
//! - [`Mailbox::tell`] takes no permit: for sync code (`Drop`) and for messages that must never wait.
//! - [`Inbox::batch`] is one blocking take, then only what is already queued (`try_recv`): no timed wait, so a test
//!   can fill the mailbox first and the batch is deterministic.
//! - Each message carries the [`crate::wait`] hook's guard from its send: the batch hands them back in [`Batch::holds`],
//!   and the owner drops them when the work the batch causes is done, so a test clock's barrier waits for all of it.
//! - [`OwnerReport`] is what `debug stacks` reads, from atomics.
//! - [`ThreadEnd`] is the one end pattern of a thread's owner: ask, the thread's own end signal, a bounded wait, a join.

mod thread_end;

pub use thread_end::{Stopper, ThreadEnd};

use std::any::Any;
use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot};

thread_local! {
    static OWNER: Cell<bool> = const { Cell::new(false) };
}

/// Whether this thread is an owner thread (it has taken a [`Inbox::batch`]).
pub fn on_owner_thread() -> bool {
    OWNER.with(Cell::get)
}

/// What the owner thread does now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Waiting for a message.
    Idle,
    /// Handling the messages of a batch.
    Message,
    /// Running the tick of a batch.
    Tick,
}

impl Phase {
    fn of(code: u8) -> Phase {
        match code {
            1 => Phase::Message,
            2 => Phase::Tick,
            _ => Phase::Idle,
        }
    }
}

/// A wait hook's guard ([`crate::wait`]), held until the work a message causes is done.
pub type Hold = Box<dyn Any + Send>;

/// The clock's reading in milliseconds, on the clock this thread reads (`stund`'s: real in a release build, the test's
/// virtual one when a test installs it): the report's times and ages follow it, so a test moves them by advancing it.
fn clock_ms() -> u64 {
    u64::try_from(
        stund::Instant::now()
            .saturating_duration_since(stund::Instant::ORIGIN)
            .as_millis(),
    )
    .unwrap_or(u64::MAX)
}

struct Env<M> {
    msg: M,
    permit: Option<OwnedSemaphorePermit>,
    hold: Option<Hold>,
    at_ms: u64,
}

/// The beat's operations: the phases of [`Phase`], by their code.
const PHASE_LABELS: &[&str] = &["idle", "message", "tick"];

/// How long an owner thread may stand still inside a phase before its beat reads as stalled.
const BEAT_BUDGET: std::time::Duration = std::time::Duration::from_secs(2);

/// What `debug stacks` reads of an owner thread, from atomics (no lock, so it answers while the thread is busy). It
/// holds the thread's [`crate::beat::Beat`] too, which the hub's control thread reads: each phase the owner enters is a
/// write of the beat.
pub struct OwnerReport {
    phase: AtomicU8,
    since_ms: AtomicU64,
    depth: AtomicUsize,
    oldest_wait_ms: AtomicU64,
    last_batch_ms: AtomicU64,
    batches: AtomicU64,
    /// When each message in the mailbox now was sent, oldest first: the head's wait is read from it.
    queued_at: std::sync::Mutex<std::collections::VecDeque<u64>>,
    /// The work the owner handed on and that is not done yet (a store writer's batches): how many, and since when the
    /// oldest waits (0: none waits).
    behind_depth: AtomicU64,
    behind_since_ms: AtomicU64,
    beat: Arc<crate::beat::Beat>,
}

impl Default for OwnerReport {
    fn default() -> Self {
        OwnerReport::new("owner")
    }
}

/// [`OwnerReport`] as it was read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReportNow {
    pub phase: Phase,
    /// When the phase began (the clock's reading, ms).
    pub since_ms: u64,
    /// How long the phase has lasted now, ms.
    pub age_ms: u64,
    /// The messages in the mailbox now.
    pub depth: usize,
    /// How long the first message of the last batch waited, ms.
    pub oldest_wait_ms: u64,
    /// How long the message at the head of the mailbox has waited now, ms (0: the mailbox is empty): a stuck owner shows
    /// how long its next message waits.
    pub head_wait_ms: u64,
    /// How long the last batch took, ms.
    pub last_batch_ms: u64,
    /// How many batches the thread has taken.
    pub batches: u64,
    /// The work the owner handed on and that is not done yet (the job store's batches that wait for its writer).
    pub behind_depth: u64,
    /// How long the oldest of that work has waited, ms (0: none waits).
    pub behind_age_ms: u64,
}

impl OwnerReport {
    /// A report whose beat is called NAME (`Service`: the queue's owner thread is what the hub's jobs wait on; its stall is `degraded`, never a held ping).
    pub fn new(name: &'static str) -> OwnerReport {
        OwnerReport {
            phase: AtomicU8::new(0),
            since_ms: AtomicU64::new(0),
            depth: AtomicUsize::new(0),
            oldest_wait_ms: AtomicU64::new(0),
            last_batch_ms: AtomicU64::new(0),
            batches: AtomicU64::new(0),
            queued_at: std::sync::Mutex::default(),
            behind_depth: AtomicU64::new(0),
            behind_since_ms: AtomicU64::new(0),
            beat: crate::beat::Beat::new(
                name,
                PHASE_LABELS,
                BEAT_BUDGET,
                crate::beat::Health::Service,
            ),
        }
    }

    /// The owner handed on DEPTH pieces of work that are not done yet, the oldest since OLDEST_MS (the clock's reading;
    /// none when nothing waits).
    pub fn behind(&self, depth: u64, oldest_ms: Option<u64>) {
        self.behind_depth.store(depth, Ordering::Relaxed);
        self.behind_since_ms
            .store(oldest_ms.map_or(0, |m| m.max(1)), Ordering::Relaxed);
    }

    /// The owner thread's beat: the control thread reads it, and [`Inbox`] holds its guard.
    pub fn beat(&self) -> &Arc<crate::beat::Beat> {
        &self.beat
    }

    /// The thread is in phase P from now.
    pub fn set_phase(&self, p: Phase) {
        self.phase.store(p as u8, Ordering::Relaxed);
        self.since_ms.store(clock_ms(), Ordering::Relaxed);
        match p {
            Phase::Idle => self.beat.idle(),
            Phase::Message => self.beat.busy(1),
            Phase::Tick => self.beat.busy(2),
        }
    }

    /// The last batch took MS.
    pub fn batch_took(&self, ms: u64) {
        self.last_batch_ms.store(ms, Ordering::Relaxed);
    }

    pub fn now(&self) -> ReportNow {
        let since_ms = self.since_ms.load(Ordering::Relaxed);
        let now = clock_ms();
        let head = crate::lock(&self.queued_at).front().copied();
        let behind_since = self.behind_since_ms.load(Ordering::Relaxed);
        ReportNow {
            phase: Phase::of(self.phase.load(Ordering::Relaxed)),
            since_ms,
            age_ms: now.saturating_sub(since_ms),
            depth: self.depth.load(Ordering::Relaxed),
            oldest_wait_ms: self.oldest_wait_ms.load(Ordering::Relaxed),
            head_wait_ms: head.map_or(0, |at| now.saturating_sub(at)),
            last_batch_ms: self.last_batch_ms.load(Ordering::Relaxed),
            batches: self.batches.load(Ordering::Relaxed),
            behind_depth: self.behind_depth.load(Ordering::Relaxed),
            behind_age_ms: if behind_since == 0 {
                0
            } else {
                now.saturating_sub(behind_since)
            },
        }
    }
}

/// The sending side of an owner thread's mailbox.
pub struct Mailbox<M> {
    tx: mpsc::UnboundedSender<Env<M>>,
    permits: Arc<Semaphore>,
    report: Arc<OwnerReport>,
}

impl<M> Clone for Mailbox<M> {
    fn clone(&self) -> Self {
        Mailbox {
            tx: self.tx.clone(),
            permits: self.permits.clone(),
            report: self.report.clone(),
        }
    }
}

/// What one [`Inbox::batch`] took.
pub struct Batch<M> {
    /// The messages, in the order they were sent.
    pub msgs: Vec<M>,
    /// The wait hook's guards of those messages: drop them when the batch's follow-on work is done.
    pub holds: Vec<Hold>,
}

/// The owner thread's side of the mailbox.
pub struct Inbox<M> {
    rx: mpsc::UnboundedReceiver<Env<M>>,
    report: Arc<OwnerReport>,
    /// Dropped with the inbox, which the owner thread holds: a panic that ends the thread reads as `Dead`.
    _guard: crate::beat::DeadOnPanic,
}

fn closed() -> villa::Error {
    villa::Error::cancelled("The owner thread has ended.")
}

impl<M: Send + 'static> Mailbox<M> {
    /// A mailbox with CAP permits: that many messages that took a permit may wait at once. NAME is its owner thread's
    /// beat.
    pub fn new(name: &'static str, cap: usize) -> (Mailbox<M>, Inbox<M>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let report = Arc::new(OwnerReport::new(name));
        (
            Mailbox {
                tx,
                permits: Arc::new(Semaphore::new(cap)),
                report: report.clone(),
            },
            Inbox {
                rx,
                _guard: report.beat.guard(),
                report,
            },
        )
    }

    /// The report the owner thread writes.
    pub fn report(&self) -> &Arc<OwnerReport> {
        &self.report
    }

    fn put(&self, msg: M, permit: Option<OwnedSemaphorePermit>, hold: Option<Hold>) -> bool {
        self.report.depth.fetch_add(1, Ordering::Relaxed);
        let at_ms = clock_ms();
        // the send and its time go in under one lock: the times stay in the mailbox's order
        let mut queued = crate::lock(&self.report.queued_at);
        let sent = self.tx.send(Env {
            msg,
            permit,
            hold,
            at_ms,
        });
        if sent.is_err() {
            self.report.depth.fetch_sub(1, Ordering::Relaxed);
        } else {
            queued.push_back(at_ms);
        }
        sent.is_ok()
    }

    async fn permit(&self) -> villa::Result<OwnedSemaphorePermit> {
        if on_owner_thread() {
            return Err(villa::Error::invalid(
                "An owner thread asked its own mailbox.",
            ));
        }
        self.permits
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| closed())
    }

    /// The message MAKE builds from a reply sender, sent after a permit, and its reply. An error when the owner
    /// thread ended before it answered, and at once when called on the owner thread.
    pub async fn ask<R: Send + 'static>(
        &self,
        make: impl FnOnce(oneshot::Sender<R>) -> M + Send,
    ) -> villa::Result<R> {
        let _waiting = crate::wait::begin();
        let permit = self.permit().await?;
        let (reply, answer) = oneshot::channel();
        if !self.put(make(reply), Some(permit), crate::wait::begin()) {
            return Err(closed());
        }
        answer.await.map_err(|_| closed())
    }

    /// M, sent after a permit, with no reply: a flood of these slows its sender, never the owner.
    pub async fn send(&self, m: M) -> villa::Result<()> {
        let _waiting = crate::wait::begin();
        let permit = self.permit().await?;
        if self.put(m, Some(permit), crate::wait::begin()) {
            Ok(())
        } else {
            Err(closed())
        }
    }

    /// M, sent with no permit and no wait: for sync code and for messages that must not wait. A tell after the owner
    /// thread ended is dropped, with a debug line.
    pub fn tell(&self, m: M) {
        if !self.put(m, None, crate::wait::begin()) {
            tracing::debug!("a message to an ended owner thread was dropped");
        }
    }

    /// [`Mailbox::ask`] for a thread with no runtime, which blocks: MAKE's message goes with no permit (a blocked thread
    /// cannot wait for one), and its reply is waited for at most BOUND on the clock this thread reads (`stund`'s: a
    /// test's virtual one moves it), and at most BOUND of real time: under a virtual clock that stands still, a lost
    /// answer still ends the wait in real seconds. The thread parks until the reply comes (its sender wakes it) or the
    /// earlier deadline passes (the virtual clock's timer wakes it, else the park ends at the real deadline): no look at
    /// a fixed interval. A `timeout` error once BOUND has passed (its text says "a lost answer" when the real deadline
    /// ended it under a virtual clock), `Cancelled` when the owner thread ended first, and an error at once on the
    /// owner thread.
    pub fn ask_within<R: Send + 'static>(
        &self,
        make: impl FnOnce(oneshot::Sender<R>) -> M,
        bound: std::time::Duration,
    ) -> villa::Result<R> {
        use std::future::Future;
        use std::task::{Context, Poll, Wake, Waker};
        struct Unpark(std::thread::Thread);
        impl Wake for Unpark {
            fn wake(self: Arc<Self>) {
                self.0.unpark();
            }
        }
        if on_owner_thread() {
            return Err(villa::Error::invalid(
                "An owner thread asked its own mailbox.",
            ));
        }
        let _waiting = crate::wait::begin();
        let (reply, answer) = oneshot::channel();
        // the deadline is from the send: a virtual clock's timer, made before the message goes, else a real instant
        let mut late = stund::current_provider().map(|p| p.sleep(bound));
        let until = stund::real::Instant::now() + bound;
        if !self.put(make(reply), None, crate::wait::begin()) {
            return Err(closed());
        }
        let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
        let mut cx = Context::from_waker(&waker);
        // polled by hand: unconstrained, so tokio's cooperative budget never reads a reply that is there as Pending
        let mut answer = std::pin::pin!(tokio::task::unconstrained(answer));
        let timeout = || {
            Err(villa::Error::timeout(format!(
                "The owner thread did not answer within {bound:?}."
            )))
        };
        // the real deadline ends the wait too, under a virtual clock that stands still: the answer was lost, and the
        // error says so, so it never reads as the bound of the clock the thread reads
        let lost = || {
            Err(villa::Error::timeout(format!(
                "The owner thread did not answer within {bound:?} of real time: a lost answer (the clock this thread \
                 reads had not reached its deadline)."
            )))
        };
        loop {
            match answer.as_mut().poll(&mut cx) {
                Poll::Ready(Ok(v)) => return Ok(v),
                Poll::Ready(Err(_)) => return Err(closed()),
                Poll::Pending => {}
            }
            let left = until.saturating_duration_since(stund::real::Instant::now());
            match late.as_mut() {
                Some(s) => {
                    if s.as_mut().poll(&mut cx).is_ready() {
                        return timeout();
                    }
                    if left.is_zero() {
                        return lost();
                    }
                    // timer: deadline — a lost answer gives no event; one park to the real deadline, woken earlier by
                    // the reply or the virtual timer
                    std::thread::park_timeout(left);
                }
                None => {
                    if left.is_zero() {
                        return timeout();
                    }
                    std::thread::park_timeout(left);
                }
            }
            #[cfg(test)]
            ASK_WAKES.with(|w| w.set(w.get() + 1));
        }
    }
}

#[cfg(test)]
thread_local! {
    /// How many times [`Mailbox::ask_within`] woke on this thread (a test counts them, never a clock).
    static ASK_WAKES: Cell<u32> = const { Cell::new(0) };
}

impl<M> Inbox<M> {
    /// The next batch: one blocking take, then at most MAX - 1 more, only those already queued (no timed wait). None
    /// once every [`Mailbox`] is gone and the mailbox is empty. The thread that calls it is the owner thread.
    pub fn batch(&mut self, max: usize) -> Option<Batch<M>> {
        OWNER.with(|o| o.set(true));
        self.report.set_phase(Phase::Idle);
        let first = self.rx.blocking_recv()?;
        self.report
            .oldest_wait_ms
            .store(clock_ms().saturating_sub(first.at_ms), Ordering::Relaxed);
        self.report.batches.fetch_add(1, Ordering::Relaxed);
        self.report.set_phase(Phase::Message);
        let mut batch = Batch {
            msgs: vec![],
            holds: vec![],
        };
        self.take(first, &mut batch);
        while batch.msgs.len() < max.max(1) {
            match self.rx.try_recv() {
                Ok(env) => self.take(env, &mut batch),
                Err(_) => break,
            }
        }
        Some(batch)
    }

    fn take(&self, env: Env<M>, batch: &mut Batch<M>) {
        self.report.depth.fetch_sub(1, Ordering::Relaxed);
        crate::lock(&self.report.queued_at).pop_front();
        let Env {
            msg, permit, hold, ..
        } = env;
        // the message left the mailbox: its permit is free again
        drop(permit);
        batch.msgs.push(msg);
        batch.holds.extend(hold);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    enum M {
        Plain(u32),
        Ask(oneshot::Sender<u32>),
    }

    // a batch is one blocking take, then only what is already queued: no timed wait for company
    #[test]
    fn batch_takes_only_what_is_queued() {
        let (mb, mut inbox) = Mailbox::<M>::new("t", 8);
        for n in 1..=3 {
            mb.tell(M::Plain(n));
        }
        let owner = crate::spawn_thread("t-owner", move |_| {
            let ids = |b: Batch<M>| -> Vec<u32> {
                b.msgs
                    .into_iter()
                    .filter_map(|m| if let M::Plain(n) = m { Some(n) } else { None })
                    .collect()
            };
            let first = ids(inbox.batch(2).expect("a batch"));
            let rest = ids(inbox.batch(256).expect("a batch"));
            (first, rest)
        })
        .expect("a thread");
        let (first, rest) = owner.join().expect("the owner ran");
        assert_eq!(first, vec![1, 2], "at most max messages");
        assert_eq!(
            rest,
            vec![3],
            "what was queued, with no wait for more to come"
        );
    }

    // the mailbox is bounded by permits: an ask waits while every permit is held by a message the owner has not taken
    #[test]
    fn a_full_mailbox_makes_ask_wait() {
        crate::block_on_current(async move {
            let (mb, mut inbox) = Mailbox::<M>::new("t", 1);
            assert!(mb.send(M::Plain(1)).await.is_ok());
            let waiting = crate::spawn("t-ask", {
                let mb = mb.clone();
                async move { mb.ask(M::Ask).await }
            });
            tokio::task::yield_now().await;
            tokio::task::yield_now().await;
            assert!(!waiting.is_finished(), "the ask took no permit to wait for");
            let owner = crate::spawn_thread("t-owner", move |_| {
                let first = inbox.batch(1).expect("a batch").msgs.len();
                for m in inbox.batch(1).expect("a batch").msgs {
                    if let M::Ask(reply) = m {
                        assert!(reply.send(7).is_ok());
                    }
                }
                first
            })
            .expect("a thread");
            let first = crate::spawn_blocking("t-join", move |_| owner.join().expect("ran"))
                .await
                .expect("joined");
            assert_eq!(first, 1);
            assert_eq!(waiting.await.expect("the ask task").ok(), Some(7));
        })
    }

    // a tell takes no permit: with every permit held it is still queued, and the owner takes it with the rest (the job
    // store's ack, `Msg::Acked`, is a tell, so a full mailbox never loses it)
    #[test]
    fn a_tell_is_queued_when_every_permit_is_held() {
        crate::block_on_current(async move {
            let (mb, mut inbox) = Mailbox::<M>::new("t", 1);
            assert!(mb.send(M::Plain(1)).await.is_ok());
            mb.tell(M::Plain(2));
            let owner = crate::spawn_thread("t-owner", move |_b| {
                inbox.batch(8).expect("a batch").msgs.len()
            })
            .expect("a thread");
            let took = crate::spawn_blocking("t-join", move |_b| owner.join().expect("ran"))
                .await
                .expect("joined");
            assert_eq!(took, 2, "the tell came with the held message");
        })
    }

    // the report's ages follow the clock the thread reads: a test moves a phase's age by advancing its virtual clock
    #[test]
    fn the_report_ages_with_the_clock_it_reads() {
        let clock = stund::Manual::default();
        let _on = clock.on_this_thread();
        let report = OwnerReport::default();
        report.set_phase(Phase::Tick);
        assert_eq!(report.now().age_ms, 0, "a phase that just began");
        clock.advance(std::time::Duration::from_secs(3));
        let now = report.now();
        assert_eq!((now.phase, now.age_ms), (Phase::Tick, 3000));
    }

    // the report names how long the head of the mailbox waits now, and what the owner handed on that is not done: both
    // age with the clock the reader reads
    #[test]
    fn the_report_ages_the_head_of_the_mailbox_and_the_work_behind() {
        let clock = stund::Manual::default();
        let _on = clock.on_this_thread();
        let (mb, _inbox) = Mailbox::<M>::new("t", 4);
        assert_eq!(mb.report().now().head_wait_ms, 0, "an empty mailbox");
        mb.tell(M::Plain(1));
        clock.advance(std::time::Duration::from_millis(1500));
        mb.tell(M::Plain(2));
        mb.report().behind(3, Some(clock_ms()));
        clock.advance(std::time::Duration::from_millis(500));
        let now = mb.report().now();
        assert_eq!(now.head_wait_ms, 2000, "the first message's wait");
        assert_eq!((now.behind_depth, now.behind_age_ms), (3, 500));
        mb.report().behind(0, None);
        assert_eq!(mb.report().now().behind_age_ms, 0, "nothing waits");
    }

    // a blocking ask from a thread with no runtime gets the owner's reply; an owner that holds the reply past the bound
    // on the asker's clock gives it a `timeout` error, with no tokio timer
    #[test]
    fn a_blocking_ask_ends_at_its_bound_on_the_clock_it_reads() {
        let clock = stund::Manual::default();
        let _on = clock.on_this_thread();
        let (mb, mut inbox) = Mailbox::<M>::new("t", 4);
        let mover = clock.clone();
        let owner = crate::spawn_thread("t-owner", move |_b| {
            let mut held = vec![];
            for n in 0..2 {
                for m in inbox.batch(8).expect("a batch").msgs {
                    if let M::Ask(reply) = m {
                        if n == 0 {
                            assert!(reply.send(41).is_ok());
                        } else {
                            // the second ask is held, and its asker's clock passes the bound
                            held.push(reply);
                            mover.advance(std::time::Duration::from_secs(31));
                        }
                    }
                }
            }
            // the held reply goes back with the thread's result: it is never dropped before the asker's bound
            held
        })
        .expect("a thread");
        let bound = std::time::Duration::from_secs(30);
        assert_eq!(mb.ask_within(M::Ask, bound).ok(), Some(41));
        let late = mb.ask_within(M::Ask, bound).expect_err("past its bound");
        assert_eq!(late.kind(), villa::Kind::Timeout, "{late}");
        assert_eq!(owner.join().expect("the owner ran").len(), 1);
    }

    // [D] pure (the c46 gate's 300 s hang) a blocking ask whose answer is lost ends at the real deadline too, also when the
    // asker's clock is a `stund::Manual` that never moves: the error says it was the real one (a lost answer, not a
    // protocol's time)
    #[test]
    fn a_lost_answer_ends_at_the_real_deadline_under_a_virtual_clock() {
        let clock = stund::Manual::default();
        let _on = clock.on_this_thread();
        let (mb, mut inbox) = Mailbox::<M>::new("t", 4);
        // the owner keeps every reply until its mailbox ends: none is ever sent
        let _owner = crate::spawn_thread("t-owner", move |_b| {
            let mut held = vec![];
            while let Some(b) = inbox.batch(8) {
                held.extend(b.msgs);
            }
            held.len()
        })
        .expect("a thread");
        let (tx, rx) = std::sync::mpsc::channel();
        let _asker = crate::spawn_thread("t-asker", move |_b| {
            let got = mb.ask_within(M::Ask, std::time::Duration::from_millis(200));
            crate::delivered(tx.send(got.map_err(|e| e.to_string())), "the ask's end");
        })
        .expect("a thread");
        let got = rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the ask ended within real seconds");
        let e = got.expect_err("no answer came");
        assert!(e.contains("lost answer"), "{e}");
    }

    // a blocking ask that the owner answers at once returns on the reply itself: at most one wake (the reply's), never a
    // look at an interval; counted in wakes, never on a clock. The asker's clock is a `stund::Manual` that never moves,
    // so its deadline never passes: an `Ok` is the reply's end of the wait (a wait for the deadline would hang here)
    #[test]
    fn a_blocking_ask_answered_at_once_wakes_once_at_most() {
        let clock = stund::Manual::default();
        let _on = clock.on_this_thread();
        let (mb, mut inbox) = Mailbox::<M>::new("t", 4);
        let owner = crate::spawn_thread("t-owner", move |_b| {
            for m in inbox.batch(8).expect("a batch").msgs {
                if let M::Ask(reply) = m {
                    assert!(reply.send(41).is_ok());
                }
            }
        })
        .expect("a thread");
        ASK_WAKES.with(|w| w.set(0));
        let got = mb.ask_within(M::Ask, std::time::Duration::from_secs(30));
        assert_eq!(got.ok(), Some(41));
        let wakes = ASK_WAKES.with(Cell::get);
        assert!(wakes <= 1, "woken {wakes} times for one reply");
        assert!(owner.join().is_ok());
    }

    // an ask gets the owner's reply
    #[test]
    fn an_ask_gets_its_reply() {
        crate::block_on_current(async move {
            let (mb, mut inbox) = Mailbox::<M>::new("t", 4);
            let owner = crate::spawn_thread("t-owner", move |_| {
                for m in inbox.batch(8).expect("a batch").msgs {
                    if let M::Ask(reply) = m {
                        assert!(reply.send(41).is_ok());
                    }
                }
            })
            .expect("a thread");
            let got = mb.ask(M::Ask).await;
            assert_eq!(got.ok(), Some(41));
            assert!(
                crate::spawn_blocking("t-join", move |_| owner.join().is_ok())
                    .await
                    .expect("joined")
            );
        })
    }
}
