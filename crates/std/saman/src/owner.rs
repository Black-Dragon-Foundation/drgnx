//! An owner thread's mailbox (docs/develop/standards/concurrency.md, "Owner threads"): one thread owns a piece of state,
//! and everything else sends it messages. STUB: the red run's wrong values; the real code follows.

use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot};

/// What the owner thread does now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Idle,
    Message,
    Tick,
}

/// A wait hook's guard ([`crate::wait`]), held until the work a message causes is done.
pub type Hold = Box<dyn Any + Send>;

struct Env<M> {
    msg: M,
    _permit: Option<OwnedSemaphorePermit>,
    _hold: Option<Hold>,
}

/// What `debug stacks` reads of an owner thread, from atomics.
#[derive(Default)]
pub struct OwnerReport {
    phase: AtomicU8,
    since_ms: AtomicU64,
    depth: AtomicUsize,
    batches: AtomicU64,
}

/// [`OwnerReport`] as it was read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReportNow {
    pub phase: Phase,
    pub since_ms: u64,
    pub depth: usize,
    pub batches: u64,
}

impl OwnerReport {
    pub fn set_phase(&self, p: Phase) {
        self.phase.store(p as u8, Ordering::Relaxed);
    }

    pub fn now(&self) -> ReportNow {
        ReportNow {
            phase: Phase::Idle,
            since_ms: self.since_ms.load(Ordering::Relaxed),
            depth: self.depth.load(Ordering::Relaxed),
            batches: self.batches.load(Ordering::Relaxed),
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
    pub msgs: Vec<M>,
    pub holds: Vec<Hold>,
}

/// The owner thread's side of the mailbox.
pub struct Inbox<M> {
    rx: mpsc::UnboundedReceiver<Env<M>>,
    report: Arc<OwnerReport>,
}

impl<M: Send + 'static> Mailbox<M> {
    /// A mailbox with CAP permits, for the owner thread NAME.
    pub fn new(_name: &str, cap: usize) -> (Mailbox<M>, Inbox<M>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let report = Arc::new(OwnerReport::default());
        (
            Mailbox {
                tx,
                permits: Arc::new(Semaphore::new(cap)),
                report: report.clone(),
            },
            Inbox { rx, report },
        )
    }

    /// The report the owner thread writes.
    pub fn report(&self) -> &Arc<OwnerReport> {
        &self.report
    }

    /// A message built from a reply sender, and its reply.
    pub async fn ask<R>(&self, _make: impl FnOnce(oneshot::Sender<R>) -> M) -> villa::Result<R> {
        Err(villa::Error::cancelled("stub"))
    }

    /// M, after a permit.
    pub async fn send(&self, _m: M) -> villa::Result<()> {
        Ok(())
    }

    /// M, with no permit.
    pub fn tell(&self, _m: M) {}
}

impl<M> Inbox<M> {
    /// The next batch.
    pub fn batch(&mut self, _max: usize) -> Option<Batch<M>> {
        if let Ok(e) = self.rx.try_recv() {
            drop(e.msg);
        }
        self.report.set_phase(Phase::Idle);
        Some(Batch {
            msgs: vec![],
            holds: vec![],
        })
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
        let owner = crate::spawn_thread("t-owner", move || {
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
            let owner = crate::spawn_thread("t-owner", move || {
                let first = inbox.batch(1).expect("a batch").msgs.len();
                for m in inbox.batch(1).expect("a batch").msgs {
                    if let M::Ask(reply) = m {
                        assert!(reply.send(7).is_ok());
                    }
                }
                first
            })
            .expect("a thread");
            let first = crate::spawn_blocking("t-join", move || owner.join().expect("ran"))
                .await
                .expect("joined");
            assert_eq!(first, 1);
            assert_eq!(waiting.await.expect("the ask task").ok(), Some(7));
        })
    }

    // an ask gets the owner's reply
    #[test]
    fn an_ask_gets_its_reply() {
        crate::block_on_current(async move {
            let (mb, mut inbox) = Mailbox::<M>::new("t", 4);
            let owner = crate::spawn_thread("t-owner", move || {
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
                crate::spawn_blocking("t-join", move || owner.join().is_ok())
                    .await
                    .expect("joined")
            );
        })
    }
}
