//! The task names a stall watchdog reads: which task each runtime thread is polling now, and since when.
//!
//! The watchdog (`eykt::stall`) is a thread that asks this registry what holds a worker. The registry is here, with the
//! rest of the concurrency standard's process-wide state: one slot per thread that polled a [`Named`] task, written only
//! by that thread's polls ([`Named`]'s `poll`), read by the watchdog ([`holders`]) and by [`polling`]. The slot also says
//! where the thread waits for a lock now ([`lock_wait`]), written by [`crate::lock`] only when it must wait.

use std::borrow::Cow;
use std::cell::RefCell;
use std::future::Future;
use std::panic::Location;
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
    /// The place that asked for the lock the thread waits for now, and since when. Locked only through [`Slot::waits`]:
    /// [`crate::lock`] writes here, so its own lock cannot be one of `crate::lock`'s.
    waits: Mutex<Option<LockWait>>,
    thread: String,
    tid: i64,
}

impl Slot {
    fn waits(&self) -> std::sync::MutexGuard<'_, Option<LockWait>> {
        self.waits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// A wait for a lock that another thread holds: the place of its [`crate::lock`] call, and since when it waits.
#[derive(Clone, Copy, Debug)]
pub struct LockWait {
    pub at: &'static Location<'static>,
    pub since: Instant,
}

/// The record of one wait for a lock: gone from the thread's slot when it is dropped.
pub(crate) struct Waits(Arc<Slot>);

impl Drop for Waits {
    fn drop(&mut self) {
        *self.0.waits() = None;
    }
}

/// This thread waits for the lock asked for AT, until the answer is dropped. None on a thread that never polled a
/// [`Named`] task (it has no slot), while its slot is made, and while the thread ends.
pub(crate) fn waits_at(at: &'static Location<'static>) -> Option<Waits> {
    let slot = MINE
        .try_with(|m| m.try_borrow().ok().and_then(|s| s.clone()))
        .ok()
        .flatten()?;
    *slot.waits() = Some(LockWait {
        at,
        since: stund::real::instant(),
    });
    Some(Waits(slot))
}

/// The lock that thread TID waits for now ([`crate::lock`]); none when it waits for none, and off Linux (no thread ids).
pub fn lock_wait(tid: i64) -> Option<LockWait> {
    let slot = crate::lock(slots())
        .iter()
        .find(|s| s.tid == tid && tid != 0)
        .cloned()?;
    *slot.waits()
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
pub(crate) fn tid() -> i64 {
    std::fs::read_link("/proc/thread-self")
        .ok()
        .and_then(|p| p.file_name()?.to_str()?.parse().ok())
        .unwrap_or(0)
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn tid() -> i64 {
    0
}

/// This thread's slot, registered at its first poll.
fn mine() -> Arc<Slot> {
    MINE.with(|m| {
        m.borrow_mut()
            .get_or_insert_with(|| {
                let slot = Arc::new(Slot {
                    now: Mutex::new(None),
                    waits: Mutex::new(None),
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
        if let Some(i) = self.holds.iter().position(|h| h.id == id) {
            let hold = self.holds.remove(i);
            self.ended = Some((self.ends() + 1, hold));
        }
    }

    /// How many holds have ended by their guards: a canary notes it at each tick ([`own_ends`]).
    pub fn ends(&self) -> u64 {
        self.ended.as_ref().map_or(0, |(n, _)| *n)
    }

    /// The tail of the hold that ended last, for a canary whose last tick saw ENDS ends: the canary has not ticked since
    /// that hold ended, so its lateness is still that work's, while NOW is under the hold's bound from its start.
    pub fn tail(&self, now: Instant, ends: u64) -> Option<Own> {
        let (n, h) = self.ended.as_ref()?;
        let age = now.saturating_duration_since(h.since);
        (*n > ends && age < h.bound).then_some(Own {
            cause: h.cause,
            age,
        })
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
        let mut book = crate::lock(book());
        book.leave(self.0);
        // written by the book's one writer, under its lock: a beat reads it with no lock
        OWN_ENDS.store(book.ends(), Ordering::Relaxed);
    }
}

/// The process book's count of ended holds ([`OwnBook::ends`]), for the beats' writes.
static OWN_ENDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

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
    OWN_ENDS.load(Ordering::Relaxed)
}

/// The hold a canary that last wrote when ENDS holds had ended is still late from: a live one, or the tail of the one
/// that ended since ([`OwnBook::tail`]).
pub fn own_for(now: Instant, ends: u64) -> Option<Own> {
    let book = crate::lock(book());
    book.now(now).or_else(|| book.tail(now, ends))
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

// ---- the evidence of a late runtime: what the kernel says (the judge is `judge`) ----

pub mod evidence;
pub mod judge;
pub use judge::{Evidence, HeldPoll, Look, Pressure, Verdict, Worker, judge};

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

/// The kernel's view of thread TID: its `State:` value and wait channel (`/proc/self/task/TID`); none off Linux or when
/// the thread has ended.
pub fn kernel_wait(tid: i64) -> Option<(String, String)> {
    let state = proc_read(tid, "status")?
        .lines()
        .find_map(|l| l.strip_prefix("State:").map(|s| s.trim().to_owned()))?;
    Some((state, proc_read(tid, "wchan")?.trim().to_owned()))
}

/// Where a thread is in the kernel, from `/proc/self/task/TID/syscall`: in a system call (its number), or in none. A thread
/// that sleeps in the disk's wait while it is in no call waits for a page of a mapped file (a page of the hub's own binary
/// or of a map that the disk had to read: a page fault), which no call of the hub's made. One that sleeps there inside a
/// file call is the hub's own call, made on a worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Syscall {
    /// In no system call: running, or blocked by a page fault.
    Outside,
    /// In the system call with this number (of the machine's architecture).
    In(i64),
}

/// The words of `/proc/<pid>/task/<tid>/syscall`: `running`, `-1 SP PC` (blocked, in no call), or `NR ARGS… SP PC`.
pub fn parse_syscall(text: &str) -> Option<Syscall> {
    let first = text.split_whitespace().next()?;
    if first == "running" {
        return Some(Syscall::Outside);
    }
    match first.parse::<i64>().ok()? {
        -1 => Some(Syscall::Outside),
        nr => Some(Syscall::In(nr)),
    }
}

/// Where thread TID is in the kernel now; none off Linux, when the thread has ended, or when the kernel does not say.
pub fn syscall_of(tid: i64) -> Option<Syscall> {
    parse_syscall(&proc_read(tid, "syscall")?)
}

/// The program counter of a thread blocked in no call: the third word of `-1 SP PC`; none for a thread in a call, running,
/// or when the text says none.
pub fn parse_pc(text: &str) -> Option<u64> {
    let mut words = text.split_whitespace();
    (words.next()? == "-1").then_some(())?;
    let pc = words.nth(1)?;
    u64::from_str_radix(pc.strip_prefix("0x")?, 16).ok()
}

/// The program counter of thread TID when it is blocked in no call.
pub fn pc_of(tid: i64) -> Option<u64> {
    parse_pc(&proc_read(tid, "syscall")?)
}

/// Whether a `/proc/self/pagemap` ENTRY (8 bytes for one page) says the page is present: bit 63. The other bits (the swap
/// bit, the frame number) are never read.
pub fn entry_present(entry: u64) -> bool {
    entry >> 63 == 1
}

/// Whether the page of PC is mapped in this process now (`/proc/self/pagemap`, bit 63 only); none off Linux or when the
/// entry cannot be read, never a guess.
pub fn pc_present(pc: u64) -> Option<bool> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    use std::os::unix::fs::FileExt;
    // procfs, not a disk (see `proc_read`): the entry of PC's page is 8 bytes at its index
    let page = rustix::param::page_size() as u64;
    let mut entry = [0u8; 8];
    std::fs::File::open("/proc/self/pagemap")
        .ok()?
        .read_exact_at(&mut entry, pc / page * 8)
        .ok()?;
    Some(entry_present(u64::from_ne_bytes(entry)))
}

/// The held poll of THREAD (kernel thread TID) in TASK for MS: the one place that reads what the kernel says of a held
/// thread, for the stall check and for the beats' verdict.
pub fn held_poll(thread: String, tid: i64, task: String, ms: u128) -> HeldPoll {
    let pc = pc_of(tid);
    HeldPoll {
        thread,
        task,
        ms,
        wait: kernel_wait(tid),
        call: syscall_of(tid),
        pc,
        pc_present: pc.and_then(pc_present),
    }
}

/// One line of `/proc/self/maps`: a range of the process's memory, its permissions and the file it maps (none: anonymous).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mapping {
    pub start: u64,
    pub end: u64,
    pub perms: String,
    pub path: String,
}

impl Mapping {
    /// Whether the range runs code.
    fn runs_code(&self) -> bool {
        self.perms.as_bytes().get(2) == Some(&b'x')
    }
}

/// The lines of `/proc/<pid>/maps`: `START-END PERMS OFFSET DEV INODE   PATH`. A line that does not parse is left out.
pub fn parse_maps(text: &str) -> Vec<Mapping> {
    text.lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let (range, perms) = (words.next()?, words.next()?);
            let (start, end) = range.split_once('-')?;
            // offset, device and inode, then the path (which may hold a space: the rest of the line)
            let path = words.skip(3).collect::<Vec<_>>().join(" ");
            Some(Mapping {
                start: u64::from_str_radix(start, 16).ok()?,
                end: u64::from_str_radix(end, 16).ok()?,
                perms: perms.to_owned(),
                path,
            })
        })
        .collect()
}

/// This process's mappings now; none off Linux.
pub fn maps_now() -> Option<Vec<Mapping>> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    use std::io::Read;
    let mut text = String::new();
    // procfs, not a disk (see `proc_read`)
    std::fs::File::open("/proc/self/maps")
        .ok()?
        .read_to_string(&mut text)
        .ok()?;
    Some(parse_maps(&text))
}

/// Whether PC is in the hub's own code: a range that runs code and maps a file (the binary or a shared library).
pub fn pc_in_image(pc: u64, maps: &[Mapping]) -> bool {
    maps.iter()
        .any(|m| m.start <= pc && pc < m.end && m.runs_code() && m.path.starts_with('/'))
}

/// The files this process maps as data: a mapped file that is no code's (not the binary, not a library: no range of it runs
/// code), not a device or a memory file. A store or an index that the hub maps is one; reading it faults a page in, which
/// the code of the hub made, so it is the hub's own.
pub fn data_files(maps: &[Mapping]) -> Vec<String> {
    let code: std::collections::BTreeSet<&str> = maps
        .iter()
        .filter(|m| m.runs_code())
        .map(|m| m.path.as_str())
        .collect();
    let mut files: Vec<String> = maps
        .iter()
        .filter(|m| m.path.starts_with('/'))
        .filter(|m| !m.path.starts_with("/dev/") && !m.path.starts_with("/memfd:"))
        .filter(|m| !code.contains(m.path.as_str()))
        .map(|m| m.path.clone())
        .collect();
    files.sort();
    files.dedup();
    files
}

/// The name of the file call NR is, when it is one a worker must never make (a file is opened, read, written, listed,
/// renamed or removed, or its data is forced out): the call the hub's own code made on a thread that runs tasks.
pub fn file_call(nr: i64) -> Option<&'static str> {
    // the numbers of the architectures the hub runs on (`unistd.h`); no other call is named
    #[cfg(target_arch = "x86_64")]
    const CALLS: &[(i64, &str)] = &[
        (0, "read"),
        (1, "write"),
        (2, "open"),
        (4, "stat"),
        (5, "fstat"),
        (6, "lstat"),
        (17, "pread64"),
        (18, "pwrite64"),
        (21, "access"),
        (73, "flock"),
        (74, "fsync"),
        (75, "fdatasync"),
        (77, "ftruncate"),
        (78, "getdents"),
        (82, "rename"),
        (83, "mkdir"),
        (84, "rmdir"),
        (87, "unlink"),
        (89, "readlink"),
        (217, "getdents64"),
        (257, "openat"),
        (258, "mkdirat"),
        (262, "newfstatat"),
        (263, "unlinkat"),
        (267, "readlinkat"),
        (269, "faccessat"),
        (316, "renameat2"),
        (332, "statx"),
    ];
    #[cfg(target_arch = "aarch64")]
    const CALLS: &[(i64, &str)] = &[
        (32, "flock"),
        (34, "mkdirat"),
        (35, "unlinkat"),
        (46, "ftruncate"),
        (48, "faccessat"),
        (56, "openat"),
        (61, "getdents64"),
        (63, "read"),
        (64, "write"),
        (67, "pread64"),
        (68, "pwrite64"),
        (78, "readlinkat"),
        (79, "newfstatat"),
        (80, "fstat"),
        (82, "fsync"),
        (83, "fdatasync"),
        (276, "renameat2"),
        (291, "statx"),
    ];
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    const CALLS: &[(i64, &str)] = &[];
    CALLS.iter().find(|(n, _)| *n == nr).map(|(_, name)| *name)
}

/// The kernel's file F of thread TID (`/proc/self/task/TID/F`); none off Linux or when the thread has ended.
fn proc_read(tid: i64, f: &str) -> Option<String> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    // procfs, not a disk: a file of the kernel's, read through the handle (saman is below eitri, which owns file reads)
    use std::io::Read;
    let mut text = String::new();
    std::fs::File::open(format!("/proc/self/task/{tid}/{f}"))
        .ok()?
        .read_to_string(&mut text)
        .ok()?;
    Some(text)
}

/// The verdict of the judge for a canary late by LATE with budget THRESHOLD, from what the kernel says now: the polls held
/// past THRESHOLD, and the evidence of the late time. The runtime-bound beats ask it ([`judge::reads_slow`]); the stall
/// check asks the same judge with the polls it saw.
pub fn late_verdict(threshold: Duration, late: Duration) -> Verdict {
    let held: Vec<HeldPoll> = holders(threshold)
        .into_iter()
        .map(|(thread, tid, task, ms)| held_poll(thread, tid, task, ms))
        .collect();
    let evidence = evidence::read(late);
    // the mappings tell a wait for a page of the hub's code from one for a page of its data: for a held poll, and for a
    // worker that sleeps in a file system's wait
    let waiting = matches!(&evidence, Evidence::Read { workers, .. } if workers.iter().any(Worker::in_fs_wait));
    let maps = (!held.is_empty() || waiting).then(maps_now).flatten();
    judge(&Look {
        late,
        threshold,
        held: &held,
        evidence,
        maps: maps.as_deref(),
    })
}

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

/// The kernel's run-queue wait of thread TID so far (`schedstat`'s second field, in ns); none off Linux or when the
/// thread has ended.
fn run_wait(tid: i64) -> Option<Duration> {
    let text = proc_read(tid, "schedstat")?;
    let ns: u64 = text.split_whitespace().nth(1)?.parse().ok()?;
    Some(Duration::from_nanos(ns))
}

/// Every thread that polled a [`Named`] task (the runtime's workers), as the kernel shows it now; none off Linux.
pub fn threads_now() -> Vec<ThreadNow> {
    let slots: Vec<(String, i64)> = crate::lock(slots())
        .iter()
        .map(|s| (s.thread.clone(), s.tid))
        .collect();
    slots
        .into_iter()
        .filter_map(|(thread, tid)| {
            let (state, wchan) = kernel_wait(tid)?;
            Some(ThreadNow {
                thread,
                tid,
                state,
                wchan,
                run_wait: run_wait(tid)?,
            })
        })
        .collect()
}

/// THREADS as one line for a stall: each thread's state, wait channel and run-queue wait so far.
pub fn threads_line(threads: &[ThreadNow]) -> String {
    threads
        .iter()
        .map(|t| {
            format!(
                "{} (state {}, wchan {}, waited {} ms to run)",
                t.thread,
                t.state,
                t.wchan,
                t.run_wait.as_millis()
            )
        })
        .collect::<Vec<_>>()
        .join("; ")
}

#[cfg(test)]
mod tests;
