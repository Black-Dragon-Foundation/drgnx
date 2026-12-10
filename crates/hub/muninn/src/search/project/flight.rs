//! One run for a burst of asks (the cache rule, `AGENTS.md` "State: one owner, one writer": every ask is served by a run
//! that began after it, and the work does not grow with the number of asks).
//!
//! The tree's check has the rule already (`Inner::start`: a check asked for while one runs runs once more after it). The
//! base gate's listing has it here: an ask takes the number of the next run that has not begun reading; the first ask with
//! nothing running makes that run; the others wait for it. While a run reads, new asks wait for the one after it. So a
//! burst of any size costs at most two runs, and each answer is of a run that began after its ask.

use std::future::Future;
use std::sync::Mutex;
use tokio::sync::watch;

/// What the asks share.
struct State {
    /// Runs begun (reading).
    started: u64,
    /// The last run that ended.
    done: u64,
    /// A run has been taken by an ask (it may not have begun reading yet).
    running: bool,
    /// The last run that failed.
    failed: Option<u64>,
    /// Asks made, for the test hook.
    #[cfg(feature = "test-hooks")]
    asks: u64,
    /// Runs made, for the test hook.
    #[cfg(feature = "test-hooks")]
    runs: u64,
}

/// The runs of one thing, by the asks that need it.
pub(super) struct Flight {
    state: Mutex<State>,
    /// Moves at every change of the state: asks wait on it.
    changed: watch::Sender<u64>,
    /// Test-hooks: the next run waits until this many asks have come.
    #[cfg(feature = "test-hooks")]
    hold: std::sync::atomic::AtomicU64,
}

/// What an ask got.
pub(super) enum Served<T, E> {
    /// This ask made the run: its result.
    Ran(Result<T, E>),
    /// A run another ask made, which began after this one asked: whether it failed.
    Shared { failed: bool },
}

/// The run an ask took ends it, even when the ask is dropped before it ends: the next ask makes the run.
struct Taken<'a>(&'a Flight);

impl Drop for Taken<'_> {
    fn drop(&mut self) {
        {
            let mut s = saman::lock(&self.0.state);
            s.running = false;
        }
        self.0.changed.send_modify(|n| *n += 1);
    }
}

impl Flight {
    pub(super) fn new() -> Flight {
        Flight {
            state: Mutex::new(State {
                started: 0,
                done: 0,
                running: false,
                failed: None,
                #[cfg(feature = "test-hooks")]
                asks: 0,
                #[cfg(feature = "test-hooks")]
                runs: 0,
            }),
            changed: watch::channel(0).0,
            #[cfg(feature = "test-hooks")]
            hold: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// Test-hooks: the next run waits until ASKS asks (in all) have come.
    #[cfg(feature = "test-hooks")]
    pub(super) fn hold_until(&self, asks: u64) {
        let have = saman::lock(&self.state).asks;
        self.hold
            .store(have + asks, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test-hooks: runs made.
    #[cfg(feature = "test-hooks")]
    pub(super) fn runs(&self) -> u64 {
        saman::lock(&self.state).runs
    }

    /// One ask: the run of RUN if this ask makes it, else the wait for the run that began after the ask.
    pub(super) async fn ask<T, E, F: Future<Output = Result<T, E>>>(
        &self,
        run: impl FnOnce() -> F,
    ) -> Served<T, E> {
        // the number of the first run that has not begun reading: it began after this ask
        let need = {
            let s = saman::lock(&self.state);
            s.started + 1
        };
        #[cfg(feature = "test-hooks")]
        {
            saman::lock(&self.state).asks += 1;
        }
        self.changed.send_modify(|n| *n += 1);
        let mut run = Some(run);
        loop {
            let mut rx = self.changed.subscribe();
            let lead = {
                let mut s = saman::lock(&self.state);
                if s.done >= need {
                    return Served::Shared {
                        failed: s.failed.is_some_and(|f| f >= need),
                    };
                }
                if s.running {
                    false
                } else {
                    s.running = true;
                    true
                }
            };
            if !lead {
                // an error here is the sender dropped: the project ended
                if rx.changed().await.is_err() {
                    return Served::Shared { failed: true };
                }
                continue;
            }
            let _taken = Taken(self);
            #[cfg(feature = "test-hooks")]
            self.held().await;
            let n = {
                let mut s = saman::lock(&self.state);
                s.started += 1;
                s.started
            };
            #[cfg(feature = "test-hooks")]
            {
                saman::lock(&self.state).runs += 1;
            }
            let Some(run) = run.take() else {
                return Served::Shared { failed: true };
            };
            let out = run().await;
            {
                let mut s = saman::lock(&self.state);
                s.done = n;
                if out.is_err() {
                    s.failed = Some(n);
                }
            }
            return Served::Ran(out);
        }
    }

    /// Test-hooks: waits until the asks the hook wants have come.
    #[cfg(feature = "test-hooks")]
    async fn held(&self) {
        let want = self.hold.load(std::sync::atomic::Ordering::SeqCst);
        loop {
            let mut rx = self.changed.subscribe();
            if saman::lock(&self.state).asks >= want {
                return;
            }
            if rx.changed().await.is_err() {
                return;
            }
        }
    }
}
