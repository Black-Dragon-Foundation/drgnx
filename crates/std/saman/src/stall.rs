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
