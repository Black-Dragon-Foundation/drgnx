//! [`ThreadEnd`]: the one end pattern of a type that owns an OS thread (docs/develop/standards/concurrency.md, "Owner
//! threads").
//!
//! - **Ask.** The owner gives an `ask` closure (a message to the thread's mailbox, a flag, a closed channel). It only asks:
//!   it never waits.
//! - **The thread's own end signal.** A guard made at the thread's start sets the end when the body returns or unwinds. The
//!   end is a state of the guard, never a poll of `is_finished`. A waiter (an async one, a blocking one with a bound) wakes
//!   when the guard sets it; no pool thread and no extra thread waits.
//! - **Join only after the signal.** The join is then immediate. A thread whose signal does not come is never joined: the
//!   end is [`End::Stuck`], and the thread is left (detached), named by [`crate::live_threads`].
//! - **Drop reports.** A [`ThreadEnd`] dropped before an end is an error line and an ask. It never joins and never waits.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::lock;
use crate::tree::End;

/// What the thread's guard and every waiter share: the end state, one place.
struct Shared {
    /// Whether the thread's body has returned or unwound: set only by the guard.
    ended: Mutex<bool>,
    /// Wakes a blocking waiter ([`ThreadEnd::end`]).
    wake: Condvar,
    /// Wakes an async waiter ([`ThreadEnd::wait_ended`]).
    notify: tokio::sync::Notify,
    /// Whether an ask was made before the thread ended: a thread that ended before its ask is `Finished`.
    asked: AtomicBool,
}

impl Shared {
    fn is_ended(&self) -> bool {
        *lock(&self.ended)
    }
}

/// Set at the thread's start; sets the end signal when the body returns or unwinds.
struct Guard(Arc<Shared>);

impl Drop for Guard {
    fn drop(&mut self) {
        *lock(&self.0.ended) = true;
        self.0.wake.notify_all();
        self.0.notify.notify_waiters();
    }
}

type Ask = Arc<dyn Fn() + Send + Sync>;

/// What the forced end of a process needs of a thread's owner: ask it, and wait for its end signal with a bound. Cheap to
/// clone; it holds no handle, so it cannot join.
#[derive(Clone)]
pub struct Stopper {
    ask: Ask,
    shared: Arc<Shared>,
}

impl Stopper {
    /// Ask the thread to end (it does not wait).
    pub fn ask(&self) {
        self.shared.asked.store(true, Ordering::SeqCst);
        (self.ask)();
    }

    /// Whether the thread's body has ended.
    pub fn ended(&self) -> bool {
        self.shared.is_ended()
    }

    /// Wait for the thread's end signal at most BOUND (real time); it asks nothing and joins nothing. Whether the thread
    /// has ended: at once for one that ended before the wait, also with a BOUND of zero. The signal's lock is held only to
    /// set or read the flag, never by the thread's body, so a stuck thread cannot hold this wait past BOUND.
    pub fn wait_ended(&self, _b: &crate::Blocking, bound: Duration) -> bool {
        let (ended, _) = self
            .shared
            .wake
            .wait_timeout_while(lock(&self.shared.ended), bound, |ended| !*ended)
            .unwrap_or_else(|p| p.into_inner());
        *ended
    }
}

/// An OS thread and the way it ends.
pub struct ThreadEnd {
    name: String,
    stopper: Stopper,
    handle: Option<JoinHandle<()>>,
    /// What [`ThreadEnd::end`] gave when the thread was gone: a second call gives the same.
    ended: Option<End>,
}

impl ThreadEnd {
    /// BODY on a new thread NAME ([`crate::spawn_thread`]); ASK asks it to end.
    pub fn start(
        name: &str,
        ask: impl Fn() + Send + Sync + 'static,
        body: impl FnOnce(&crate::Blocking) + Send + 'static,
    ) -> villa::Result<ThreadEnd> {
        let shared = Arc::new(Shared {
            ended: Mutex::new(false),
            wake: Condvar::new(),
            notify: tokio::sync::Notify::new(),
            asked: AtomicBool::new(false),
        });
        let guard = Guard(shared.clone());
        let handle = crate::spawn_thread(name, move |b| {
            let _end = guard;
            body(b);
        })?;
        Ok(ThreadEnd {
            name: name.to_string(),
            stopper: Stopper {
                ask: Arc::new(ask),
                shared,
            },
            handle: Some(handle),
            ended: None,
        })
    }

    /// The thread's name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Ask the thread to end (it does not wait). May be called again.
    pub fn ask(&self) {
        self.stopper.ask();
    }

    /// Whether the thread's body has ended: the guard's state.
    pub fn ended(&self) -> bool {
        self.stopper.ended()
    }

    /// A [`Stopper`] of this thread, for the forced end.
    pub fn stopper(&self) -> Stopper {
        self.stopper.clone()
    }

    /// Wait, on a task, until the thread's body has ended. Takes no thread of any pool.
    pub async fn wait_ended(&self) {
        let shared = &self.stopper.shared;
        let notified = shared.notify.notified();
        tokio::pin!(notified);
        // registered before the look, so an end between the look and the wait wakes this wait
        notified.as_mut().enable();
        if shared.is_ended() {
            return;
        }
        notified.await;
    }

    /// The thread has ended: join it (immediate) and say how it ended.
    pub fn collect(&mut self) -> End {
        if let Some(end) = &self.ended {
            return end.clone();
        }
        let Some(handle) = self.handle.take() else {
            return End::Finished;
        };
        let end = match handle.join() {
            Err(_) => End::Panicked,
            Ok(()) if self.stopper.shared.asked.load(Ordering::SeqCst) => End::Stopped,
            Ok(()) => End::Finished,
        };
        self.ended = Some(end.clone());
        end
    }

    /// Ask the thread to end and let it go: the holder says that nothing waits for it (a test's helper thread that ends
    /// by itself, and that the process's end also ends). It is no drop without an end: nothing is reported, and nothing is
    /// joined. For a thread whose end matters, [`ThreadEnd::end`].
    pub fn detach(mut self) {
        self.ask();
        self.handle = None;
    }

    /// Wait for the thread's end signal with no bound and no ask, then join: for a thread that ends by itself (a listener
    /// that ends when every traced task is gone). It blocks: never on a runtime's thread.
    pub fn wait_blocking(&mut self) -> End {
        if let Some(end) = &self.ended {
            return end.clone();
        }
        let shared = &self.stopper.shared;
        drop(
            shared
                .wake
                .wait_while(lock(&shared.ended), |ended| !*ended)
                .unwrap_or_else(|p| p.into_inner()),
        );
        self.collect()
    }

    /// Ask the thread and wait for its end signal with no bound, then join: for an owner that holds queued writes and a
    /// file's lease, which is waited for as long as it takes (the stop tree's `Kind::Store`). It blocks: never on a
    /// runtime's thread.
    pub fn end_unbounded(&mut self) -> End {
        if let Some(end) = &self.ended {
            return end.clone();
        }
        self.ask();
        let shared = &self.stopper.shared;
        drop(
            shared
                .wake
                .wait_while(lock(&shared.ended), |ended| !*ended)
                .unwrap_or_else(|p| p.into_inner()),
        );
        self.collect()
    }

    /// Ask the thread and wait for its end signal at most BOUND (real time), then join. It blocks: never on a runtime's
    /// thread. A thread that does not end within BOUND is [`End::Stuck`] and is left; no join waits for it. A second call
    /// after an end gives the same end.
    pub fn end(&mut self, bound: Duration) -> End {
        if let Some(end) = &self.ended {
            return end.clone();
        }
        self.ask();
        let shared = &self.stopper.shared;
        let (ended, _) = shared
            .wake
            .wait_timeout_while(lock(&shared.ended), bound, |ended| !*ended)
            .unwrap_or_else(|p| p.into_inner());
        let gone = *ended;
        drop(ended);
        if gone {
            return self.collect();
        }
        tracing::error!(thread = %self.name, ?bound, "a thread did not end: it is left, not joined");
        // left on purpose: the report of the drop is this line
        self.handle = None;
        End::Stuck {
            after: bound,
            call: format!("thread {}", self.name),
        }
    }
}

impl Drop for ThreadEnd {
    fn drop(&mut self) {
        if self.ended.is_some() || self.handle.is_none() {
            return;
        }
        if self.stopper.ended() {
            // the body ended on its own: nothing runs; the handle is dropped (a finished thread has nothing to join for)
            return;
        }
        tracing::error!(
            thread = %self.name,
            "a thread's owner was dropped without its end: the thread is asked to end and not joined"
        );
        self.ask();
    }
}
