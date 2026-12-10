//! The task names a stall watchdog reads: which task each runtime thread is polling now, and since when.
//!
//! The watchdog (`eykt::stall`) is a thread that asks this registry what holds a worker. The registry is here, with the
//! rest of the concurrency standard's process-wide state: one slot per thread that polled a [`Named`] task, written only
//! by that thread's polls ([`Named`]'s `poll`), read by the watchdog ([`holders`]) and by [`polling`].

use std::borrow::Cow;
use std::cell::RefCell;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll};
use std::time::Duration;

use stund::real::Instant;

static ON: AtomicBool = AtomicBool::new(false);

/// What one thread is polling now: the task's name and since when.
#[derive(Default)]
struct Slot {
    now: Mutex<Option<(Cow<'static, str>, Instant)>>,
    thread: String,
    tid: i64,
}

fn slots() -> &'static Mutex<Vec<Arc<Slot>>> {
    static SLOTS: OnceLock<Mutex<Vec<Arc<Slot>>>> = OnceLock::new();
    SLOTS.get_or_init(Mutex::default)
}

thread_local! {
    static MINE: RefCell<Option<Arc<Slot>>> = const { RefCell::new(None) };
}

/// The kernel's id of this thread: `/proc/thread-self` links to `<pid>/task/<tid>`.
#[cfg(target_os = "linux")]
fn tid() -> i64 {
    std::fs::read_link("/proc/thread-self")
        .ok()
        .and_then(|p| p.file_name()?.to_str()?.parse().ok())
        .unwrap_or(0)
}

#[cfg(not(target_os = "linux"))]
fn tid() -> i64 {
    0
}

/// This thread's slot, registered at its first poll.
fn mine() -> Arc<Slot> {
    MINE.with(|m| {
        m.borrow_mut()
            .get_or_insert_with(|| {
                let slot = Arc::new(Slot {
                    now: Mutex::new(None),
                    thread: std::thread::current().name().unwrap_or("?").to_owned(),
                    tid: tid(),
                });
                crate::lock(slots()).push(slot.clone());
                slot
            })
            .clone()
    })
}

/// The named task this thread is polling now, if any (none on a blocking thread, or with the watchdog off).
pub fn polling() -> Option<Cow<'static, str>> {
    MINE.with(|m| {
        m.borrow()
            .as_ref()
            .and_then(|s| crate::lock(&s.now).as_ref().map(|(name, _)| name.clone()))
    })
}

/// Whether tasks are named for the watchdog (set once, before the first task is spawned).
pub fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// Name tasks from now on (before any is spawned).
pub fn enable() {
    ON.store(true, Ordering::Relaxed);
}

/// F, whose every poll is recorded under NAME in its thread's slot.
pub struct Named<F> {
    name: Cow<'static, str>,
    fut: Pin<Box<F>>,
}

impl<F> Named<F> {
    pub fn new(name: Cow<'static, str>, fut: F) -> Named<F> {
        Named {
            name,
            fut: Box::pin(fut),
        }
    }
}

impl<F: Future> Future for Named<F> {
    type Output = F::Output;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        let slot = mine();
        let outer = crate::lock(&slot.now).replace((self.name.clone(), stund::real::instant()));
        let r = self.fut.as_mut().poll(cx);
        // a task polled inside another's poll (block_in_place, a nested block_on) gives the outer one back
        *crate::lock(&slot.now) = outer;
        r
    }
}

// ---- the hub's own work on the runtime ----

/// One hold of the runtime by the hub's own expensive work (a task dump): what it is and how long it has lasted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Own {
    pub cause: &'static str,
    pub age: Duration,
}

/// One live hold.
struct Hold {
    id: u64,
    cause: &'static str,
    since: Instant,
    bound: Duration,
}

/// The holds of the process: the one fact "the hub's own work holds the runtime now", and how often each cause held it.
/// Every reader asks at read time; nothing is copied (state rule). A hold ends with its guard, and by itself at its bound,
/// so a hold that never ends is no excuse for ever.
#[derive(Default)]
pub struct OwnBook {
    holds: Vec<Hold>,
    next: u64,
    counts: Vec<(&'static str, u64)>,
}

impl OwnBook {
    /// A hold for CAUSE from NOW that excuses for BOUND at most: its id.
    pub fn enter(&mut self, cause: &'static str, bound: Duration, now: Instant) -> u64 {
        let id = self.next;
        self.next += 1;
        self.holds.push(Hold {
            id,
            cause,
            since: now,
            bound,
        });
        match self.counts.iter_mut().find(|(c, _)| *c == cause) {
            Some((_, n)) => *n += 1,
            None => self.counts.push((cause, 1)),
        }
        id
    }

    /// The hold ID ends.
    pub fn leave(&mut self, id: u64) {
        self.holds.retain(|h| h.id != id);
    }

    /// The oldest hold still under its bound at NOW, if any.
    pub fn now(&self, now: Instant) -> Option<Own> {
        self.holds
            .iter()
            .filter(|h| now.saturating_duration_since(h.since) < h.bound)
            .min_by_key(|h| h.since)
            .map(|h| Own {
                cause: h.cause,
                age: now.saturating_duration_since(h.since),
            })
    }

    /// How many holds each cause made since the process started, in the order the causes were first seen.
    pub fn counts(&self) -> &[(&'static str, u64)] {
        &self.counts
    }
}

fn book() -> &'static Mutex<OwnBook> {
    static BOOK: OnceLock<Mutex<OwnBook>> = OnceLock::new();
    BOOK.get_or_init(Mutex::default)
}

/// The guard of one hold: the hold ends when it is dropped (by a panic too).
#[must_use = "the hold ends when the guard is dropped"]
pub struct OwnWork(u64);

impl Drop for OwnWork {
    fn drop(&mut self) {
        crate::lock(book()).leave(self.0);
    }
}

/// The hub starts its own expensive work on the runtime (CAUSE: a task dump): the stall check reads the late canaries it
/// makes as this work, not as a stall, for BOUND at most. Hold the guard for as long as the work runs.
pub fn own(cause: &'static str, bound: Duration) -> OwnWork {
    let now = stund::real::instant();
    OwnWork(crate::lock(book()).enter(cause, bound, now))
}

/// The oldest hold under its bound at NOW: what the stall check and the runtime-bound beats read.
pub fn own_now(now: Instant) -> Option<Own> {
    crate::lock(book()).now(now)
}

/// How many holds each cause made since the process started (`hub_status`, `debug stacks`).
pub fn own_counts() -> Vec<(&'static str, u64)> {
    crate::lock(book()).counts().to_vec()
}

/// What each thread polls now, held longer than HELD: (thread, tid, task, ms in the poll).
pub fn holders(held: Duration) -> Vec<(String, i64, String, u128)> {
    let now = stund::real::instant();
    crate::lock(slots())
        .iter()
        .filter_map(|s| {
            let n = crate::lock(&s.now);
            let (name, since) = n.as_ref()?;
            let ms = now.saturating_duration_since(*since);
            (ms >= held).then(|| (s.thread.clone(), s.tid, name.to_string(), ms.as_millis()))
        })
        .collect()
}

#[cfg(test)]
mod tests;
