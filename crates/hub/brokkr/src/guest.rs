//! Where guest code runs: a tokio runtime of the host's own (`brokkr-guest` threads), never the caller's workers.
//!
//! A guest in a tight loop never yields to its executor until its epoch deadline traps, so a guest on the hub's two
//! workers would hold one of them for its whole deadline. Every call is admitted by two semaphores (the plugin's,
//! then the global one), each waited for up to the call's deadline, and then runs on the guest runtime; the caller
//! only awaits its result. The epoch ticker is a thread that bumps the engine's epoch every [`EPOCH_TICK`] while a call runs, and sleeps otherwise.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use stund::Instant;

use crate::host::CallError;
use crate::limits::{CALLER_GRACE, EPOCH_TICK, Limits};

/// The guest runtime, the semaphores and the epoch ticker.
pub(crate) struct Guest {
    epoch: Arc<Epoch>,
    rt: Option<saman::Executor>,
    global: Arc<Semaphore>,
    guest_calls: usize,
    per_plugin: Mutex<HashMap<String, Arc<Semaphore>>>,
    calls_per_plugin: usize,
}

/// The two permits a running call holds; dropped when the guest's task ends, not when its caller stops waiting.
pub(crate) struct Permits {
    _plugin: OwnedSemaphorePermit,
    _global: OwnedSemaphorePermit,
    _running: Running,
}

/// The epoch ticker: a thread that bumps the engine's epoch every [`EPOCH_TICK`] while a guest call runs, and is parked
/// while none does (`drgnx/AGENTS.md`, "Events, not timers"). A running guest has no other deadline source: wasmtime
/// traps it at an epoch count, so the tick is its deadline clock, and it exists only for the time of a call. Its one
/// writer is [`Running`] (a call starts: wake; a call ends: wake), so an idle host has no wake at all.
pub(crate) struct Epoch {
    shared: Arc<Shared>,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    ticks: AtomicU64,
}

struct State {
    running: usize,
    closed: bool,
}

/// A call that runs: the ticker ticks while one exists.
pub(crate) struct Running(Arc<Shared>);

impl Epoch {
    pub(crate) fn new(engine: &wasmtime::Engine) -> std::io::Result<Arc<Epoch>> {
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                running: 0,
                closed: false,
            }),
            changed: Condvar::new(),
            ticks: AtomicU64::new(0),
        });
        let (weak, told) = (engine.weak(), shared.clone());
        // the ticker keeps real time whatever clock a test installs: a guest's epoch deadline is a real one
        saman::spawn_thread("brokkr-epoch", move |_b| told.run(&weak))
            .map_err(std::io::Error::other)?;
        Ok(Arc::new(Epoch { shared }))
    }

    /// A call starts: the ticker ticks until the returned guard is dropped.
    pub(crate) fn enter(self: &Arc<Epoch>) -> Running {
        saman::lock(&self.shared.state).running += 1;
        self.shared.changed.notify_all();
        Running(self.shared.clone())
    }

    #[cfg(test)]
    pub(crate) fn ticks(&self) -> u64 {
        self.shared.ticks.load(Ordering::Relaxed)
    }
}

impl Shared {
    /// Parked while no call runs; ticks while one does; ends once the host is closed and no call runs, or the engine is
    /// gone (so a guest still running after its host was dropped is still stopped at its deadline).
    fn run(&self, weak: &wasmtime::EngineWeak) {
        let mut st = saman::lock(&self.state);
        loop {
            while st.running == 0 {
                if st.closed {
                    return;
                }
                st = self.changed.wait(st).unwrap_or_else(|e| e.into_inner());
            }
            let Some(engine) = weak.upgrade() else {
                return;
            };
            engine.increment_epoch();
            self.ticks.fetch_add(1, Ordering::Relaxed);
            drop(engine);
            // timer: deadline — the guest's epoch deadline is counted in ticks; a call's end wakes this sooner
            st = self
                .changed
                .wait_timeout_while(st, EPOCH_TICK, |s| s.running > 0)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        saman::lock(&self.0.state).running -= 1;
        self.0.changed.notify_all();
    }
}

impl Drop for Epoch {
    fn drop(&mut self) {
        saman::lock(&self.shared.state).closed = true;
        self.shared.changed.notify_all();
    }
}

impl Guest {
    pub(crate) fn new(limits: &Limits, engine: &wasmtime::Engine) -> std::io::Result<Guest> {
        let rt = saman::Executor::tuned(limits.guest_calls, |b| {
            b.thread_name("brokkr-guest");
        })
        .map_err(std::io::Error::other)?;
        let epoch = Epoch::new(engine)?;
        Ok(Guest {
            epoch,
            rt: Some(rt),
            global: Arc::new(Semaphore::new(limits.guest_calls)),
            guest_calls: limits.guest_calls,
            per_plugin: Mutex::new(HashMap::new()),
            calls_per_plugin: limits.calls_per_plugin,
        })
    }

    /// How many guest calls hold the global permit now.
    pub(crate) fn running(&self) -> usize {
        self.guest_calls - self.global.available_permits()
    }

    fn plugin_semaphore(&self, plugin: &str) -> Arc<Semaphore> {
        let mut map = saman::lock(&self.per_plugin);
        map.entry(plugin.to_string())
            .or_insert_with(|| Arc::new(Semaphore::new(self.calls_per_plugin)))
            .clone()
    }

    /// Takes the plugin's permit, then a global one, both by `until`; `Busy` when either is not free by then. The
    /// plugin's comes first, so a plugin's queued calls never hold global permits that other plugins could use.
    pub(crate) async fn admit(&self, plugin: &str, until: Instant) -> Result<Permits, CallError> {
        let one = self.plugin_semaphore(plugin);
        let plugin = stund::timeout(
            until.saturating_duration_since(Instant::now()),
            one.acquire_owned(),
        )
        .await
        .map_err(|_| CallError::Busy)?
        .map_err(|_| CallError::Busy)?;
        let global = stund::timeout(
            until.saturating_duration_since(Instant::now()),
            self.global.clone().acquire_owned(),
        )
        .await
        .map_err(|_| CallError::Busy)?
        .map_err(|_| CallError::Busy)?;
        Ok(Permits {
            _plugin: plugin,
            _global: global,
            _running: self.epoch.enter(),
        })
    }

    /// Runs `work` on the guest runtime with its permits, and waits for its result up to `left` plus
    /// [`CALLER_GRACE`]: past that the caller answers `Timeout` at once, while the guest is still stopped by its epoch
    /// deadline on its own thread.
    pub(crate) async fn run<T, F>(
        &self,
        permits: Permits,
        left: Duration,
        work: F,
    ) -> Result<T, CallError>
    where
        T: Send + 'static,
        F: Future<Output = Result<T, CallError>> + Send + 'static,
    {
        let Some(rt) = self.rt.as_ref() else {
            return Err(CallError::Refused(
                "the plugin host is shutting down".into(),
            ));
        };
        let task = rt.spawn("guest-call", async move {
            let _permits = permits;
            match stund::timeout(left, work).await {
                Ok(r) => r,
                Err(_) => Err(CallError::Timeout),
            }
        });
        match stund::timeout(left + CALLER_GRACE, task).await {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => Err(CallError::Trap(format!("the guest's task ended: {e}"))),
            Err(_) => Err(CallError::Timeout),
        }
    }
}

#[cfg(test)]
mod tests;

impl Drop for Guest {
    fn drop(&mut self) {
        // never blocks: a guest still spinning ends at its epoch deadline on its own thread
        if let Some(rt) = self.rt.take() {
            rt.shutdown_background();
        }
    }
}
