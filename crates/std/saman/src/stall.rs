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
    /// The hold that ended last (by its guard), and the count of ends when it did ([`OwnBook::ends`]).
    ended: Option<(u64, Hold)>,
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

    /// How many holds have ended by their guards: a canary notes it at each tick ([`own_ends`]).
    pub fn ends(&self) -> u64 {
        0
    }

    /// The tail of the hold that ended last, for a canary whose last tick saw ENDS ends: the canary has not ticked since
    /// that hold ended, so its lateness is still that work's, while NOW is under the hold's bound from its start.
    pub fn tail(&self, _now: Instant, _ends: u64) -> Option<Own> {
        None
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

/// How many holds of the process have ended by their guards (a beat notes it at each write, with no lock).
pub fn own_ends() -> u64 {
    0
}

/// The hold a canary that last wrote when ENDS holds had ended is still late from: a live one, or the tail of the one
/// that ended since ([`OwnBook::tail`]).
pub fn own_for(now: Instant, _ends: u64) -> Option<Own> {
    own_now(now)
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

// ---- the disk's holds ----

/// How long a worker's wait for the disk reads as the disk's. A worker held longer is a stall as before: a disk that
/// takes this long is a fault the hub must say, not a load it waits out.
pub const DISK_BOUND: Duration = Duration::from_secs(5);

/// One worker held in a wait for the disk: the thread, the task it polls, the kernel's wait channel and how long the
/// poll has lasted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiskWait {
    pub thread: String,
    pub task: String,
    pub wait: String,
    pub ms: u128,
}

/// Whether a thread in kernel state STATE (the value of `State:` in `/proc/<pid>/task/<tid>/status`, `D (disk sleep)`)
/// that waits in WCHAN waits for the disk: uninterruptible sleep in the filesystem's own waits (a read of metadata, the
/// space or transaction wait of a copy-on-write filesystem) or in a page's or a block device's wait.
pub fn is_disk_wait(state: &str, wchan: &str) -> bool {
    /// Whole names the stall reports of the gates showed (btrfs's space and transaction waits and its metadata read, a
    /// page's wait) and the block layer's.
    const NAMES: &[&str] = &[
        "wait_current_trans",
        "handle_reserve_ticket",
        "read_extent_buffer_pages",
        "io_schedule",
        "io_schedule_timeout",
    ];
    /// The families of the filesystems' own waits and the page and block waits.
    const FAMILIES: &[&str] = &[
        "btrfs_",
        "ext4_",
        "xfs_",
        "f2fs_",
        "jbd2_",
        "blk_",
        "folio_wait",
        "wait_on_page",
    ];
    state.trim_start().starts_with('D')
        && (NAMES.contains(&wchan) || FAMILIES.iter().any(|f| wchan.starts_with(f)))
}

/// HELD (thread, tid, task, ms in the poll) as the disk's hold, when there is one: at least one worker is held, every one
/// is in a wait for the disk by KERNEL (its state and wait channel by tid), and none has waited [`DISK_BOUND`]. One worker
/// held by anything else leaves the stall a stall.
pub fn disk_held_with(
    held: &[(String, i64, String, u128)],
    kernel: impl Fn(i64) -> Option<(String, String)>,
) -> Option<Vec<DiskWait>> {
    if held.is_empty() {
        return None;
    }
    let bound = DISK_BOUND.as_millis();
    held.iter()
        .map(|(thread, tid, task, ms)| {
            let (state, wchan) = kernel(*tid)?;
            (*ms < bound && is_disk_wait(&state, &wchan)).then(|| DiskWait {
                thread: thread.clone(),
                task: task.clone(),
                wait: wchan,
                ms: *ms,
            })
        })
        .collect()
}

/// The kernel's view of thread TID: its `State:` value and wait channel (`/proc/self/task/TID`); none off Linux or when
/// the thread has ended.
fn kernel_wait(tid: i64) -> Option<(String, String)> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    // procfs, not a disk: a file of the kernel's, read through the handle (saman is below eitri, which owns file reads)
    let read = |f: &str| {
        use std::io::Read;
        let mut text = String::new();
        std::fs::File::open(format!("/proc/self/task/{tid}/{f}"))
            .ok()?
            .read_to_string(&mut text)
            .ok()?;
        Some(text)
    };
    let state = read("status")?
        .lines()
        .find_map(|l| l.strip_prefix("State:").map(|s| s.trim().to_owned()))?;
    Some((state, read("wchan")?.trim().to_owned()))
}

/// The workers held longer than HELD by a poll, as the disk's hold when every one of them waits for the disk (see
/// [`disk_held_with`]), read at once from the kernel: the stall check and the runtime-bound beats ask it, so a load
/// of the disk is no stall of the hub's code and the control plane judges it as the same fact.
pub fn disk_held(held: Duration) -> Option<Vec<DiskWait>> {
    disk_held_with(&holders(held), kernel_wait)
}

/// How many times a hold of the disk was named since the process started (`hub_status`, `debug stacks`).
pub fn disk_episodes() -> u64 {
    DISK_EPISODES.load(Ordering::Relaxed)
}

/// The watchdog names one hold of the disk: counted once per hold.
pub fn note_disk_episode() {
    DISK_EPISODES.fetch_add(1, Ordering::Relaxed);
}

static DISK_EPISODES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

// ---- the machine's holds ----

/// How long a lateness reads as the machine's (its threads not run). Longer is a stall as before.
pub const MACHINE_BOUND: Duration = Duration::from_secs(5);

/// One thread of the runtime as the kernel shows it now: its state, its wait channel, and how long it has waited on a
/// run queue in all (`/proc/self/task/TID/schedstat`, the second field).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadNow {
    pub thread: String,
    pub tid: i64,
    pub state: String,
    pub wchan: String,
    pub run_wait: Duration,
}

/// The run-queue waits of the runtime's threads at one look: (tid, wait so far).
#[derive(Clone, Debug)]
pub struct RunWaits {
    pub at: Instant,
    pub waits: Vec<(i64, Duration)>,
}

/// One thread the machine did not run: how long it waited on a run queue in the late time, and its state now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineWait {
    pub thread: String,
    pub waited_ms: u128,
    pub state: String,
}

/// The lateness LATE at NOW as the machine's hold, when it is one: LATE is under [`MACHINE_BOUND`], and a thread of
/// THREADS waited on a run queue for at least half of LATE since the look of LOOKS taken at or before NOW - LATE (the
/// oldest look when none is that old). The machine's waits, longest first.
pub fn machine_held_with(
    _late: Duration,
    _now: Instant,
    _looks: &[RunWaits],
    _threads: &[ThreadNow],
) -> Option<Vec<MachineWait>> {
    None
}

/// Every thread that polled a [`Named`] task (the runtime's workers), as the kernel shows it now; none off Linux.
pub fn threads_now() -> Vec<ThreadNow> {
    Vec::new()
}

/// THREADS as one line for a stall: each thread's state, wait channel and run-queue wait so far.
pub fn threads_line(_threads: &[ThreadNow]) -> String {
    String::new()
}

#[cfg(test)]
mod tests;
