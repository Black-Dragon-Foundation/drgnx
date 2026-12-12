//! Blocking classes (docs/develop/standards/concurrency.md, "Blocking classes"): work that blocks a thread (git, a file
//! walk, SQLite, a long computation) runs through a [`Class`], never on a runtime worker.
//!
//! A class has a fixed number of threads (permits) and a bound on the callers that wait for one. A call past the bound
//! is refused with [`villa::Kind::Unavailable`] naming the class, so a flood in one class (a hundred git calls) cannot take
//! the blocking threads of another, and cannot queue without limit. The class counts what it runs, what waits and what it
//! refused ([`Class::now`]); `status` and the stacks dump read the counts.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use tokio::sync::Semaphore;

/// One class of blocking work: see the module.
pub struct Class {
    name: &'static str,
    threads: usize,
    queue: usize,
    /// One permit for each thread: made at the first call (a `const` class cannot count the cores).
    permits: OnceLock<Arc<Semaphore>>,
    running: AtomicUsize,
    waiting: AtomicUsize,
    refused: AtomicUsize,
}

/// What a class does now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClassNow {
    /// Calls on a blocking thread now.
    pub running: usize,
    /// Calls that wait for a thread of the class.
    pub waiting: usize,
    /// Calls refused since the process started (the queue was full).
    pub refused: usize,
}

impl Class {
    /// A class NAME of THREADS threads (0: the machine's cores less one, at least one, found at the first call) with at
    /// most QUEUE callers waiting for one.
    pub const fn new(name: &'static str, threads: usize, queue: usize) -> Class {
        Class {
            name,
            threads,
            queue,
            permits: OnceLock::new(),
            running: AtomicUsize::new(0),
            waiting: AtomicUsize::new(0),
            refused: AtomicUsize::new(0),
        }
    }

    /// The class's name.
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// The most calls that run at once.
    pub fn threads(&self) -> usize {
        if self.threads > 0 {
            return self.threads;
        }
        std::thread::available_parallelism()
            .map_or(1, std::num::NonZeroUsize::get)
            .saturating_sub(1)
            .max(1)
    }

    /// The most callers that wait for a thread.
    pub fn queue(&self) -> usize {
        self.queue
    }

    /// What the class does now.
    pub fn now(&self) -> ClassNow {
        ClassNow {
            running: self.running.load(Ordering::Relaxed),
            waiting: self.waiting.load(Ordering::Relaxed),
            refused: self.refused.load(Ordering::Relaxed),
        }
    }

    /// F on a blocking thread of this class, as the task TASK ([`crate::spawn_blocking`]: the virtual clock's wait hook
    /// holds). F gets the [`crate::Blocking`] token: it runs on a blocking thread, so it may call the blocking helpers.
    /// Refused with [`villa::Kind::Unavailable`] when QUEUE callers wait already.
    pub async fn run<F, T>(&'static self, task: &'static str, f: F) -> villa::Result<T>
    where
        F: FnOnce(&crate::Blocking) -> T + Send + 'static,
        T: Send + 'static,
    {
        let permits = self
            .permits
            .get_or_init(|| Arc::new(Semaphore::new(self.threads())))
            .clone();
        // a free thread: no wait
        let permit = match permits.clone().try_acquire_owned() {
            Ok(p) => p,
            Err(_) => {
                // a caller more than QUEUE waits for: refused, not queued without end
                let taken = self
                    .waiting
                    .try_update(Ordering::AcqRel, Ordering::Acquire, |w| {
                        (w < self.queue).then_some(w + 1)
                    });
                if taken.is_err() {
                    self.refused.fetch_add(1, Ordering::Relaxed);
                    return Err(villa::Error::unavailable(format!(
                        "the `{}` blocking class is full: {} calls wait for one of its {} threads",
                        self.name,
                        self.queue,
                        self.threads()
                    )));
                }
                // the count goes down when the wait ends, however it ends (a dropped caller too)
                let _waiting = Count(&self.waiting);
                permits
                    .acquire_owned()
                    .await
                    .map_err(|_| villa::Error::internal("a blocking class was closed"))?
            }
        };
        self.running.fetch_add(1, Ordering::Relaxed);
        let running = Count(&self.running);
        let class = self.name;
        crate::spawn_blocking(task, move |b| {
            let _held = permit;
            let _running = running;
            let _listed = Listed::new(class, task);
            f(b)
        })
        .await
    }
}

/// A blocking call that runs now, for the stacks dump: a thread in the disk wait is named by the call it is in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    /// The class that runs it.
    pub class: &'static str,
    /// The task name the caller gave it.
    pub task: &'static str,
    /// The thread it runs on (the kernel's id, as in `/proc/self/task`).
    pub tid: i64,
    /// How long it has run, in ms.
    pub age_ms: u64,
}

/// The calls on a blocking thread now: `(id, class, task, tid, began)`.
type Running = (u64, &'static str, &'static str, i64, stund::real::Instant);

fn running_calls() -> &'static std::sync::Mutex<Vec<Running>> {
    static CALLS: OnceLock<std::sync::Mutex<Vec<Running>>> = OnceLock::new();
    CALLS.get_or_init(std::sync::Mutex::default)
}

/// The blocking calls that run now, the longest first.
pub fn calls() -> Vec<Call> {
    let mut calls: Vec<Call> = crate::lock(running_calls())
        .iter()
        .map(|(_, class, task, tid, began)| Call {
            class,
            task,
            tid: *tid,
            age_ms: u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX),
        })
        .collect();
    calls.sort_by_key(|c| std::cmp::Reverse(c.age_ms));
    calls
}

/// A call's entry in the list of [`calls`]: made on its blocking thread, gone when it ends (a panic too).
struct Listed(u64);

impl Listed {
    fn new(class: &'static str, task: &'static str) -> Listed {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        crate::lock(running_calls()).push((
            id,
            class,
            task,
            crate::stall::tid(),
            stund::real::instant(),
        ));
        Listed(id)
    }
}

impl Drop for Listed {
    fn drop(&mut self) {
        crate::lock(running_calls()).retain(|c| c.0 != self.0);
    }
}

/// A count that goes down when this drops (the counts of [`Class::now`] never leak).
struct Count(&'static AtomicUsize);

impl Drop for Count {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Git: `git` runs and the reads of repository files. 4 threads, 256 callers wait.
pub static GIT: Class = Class::new("git", 4, 256);

/// Files: walks, reads and appends. 8 threads, 1024 callers wait.
pub static FS: Class = Class::new("fs", 8, 1024);

/// SQLite: opening a store and the reads and writes that are not a store thread's. 4 threads, 256 callers wait.
pub static SQLITE: Class = Class::new("sqlite", 4, 256);

/// Processes: the start of a child (`fork` and `exec`: the caller waits until the child reaches `exec`, which a loaded
/// machine delays by seconds). 8 threads, 1024 callers wait: each wait is short, and the queue holds a burst of starts.
pub static PROC: Class = Class::new("proc", 8, 1024);

/// CPU: work that computes (a simulation, a compile, a hash of many files). The cores less one, 256 callers wait.
pub static CPU: Class = Class::new("cpu", 0, 256);

#[cfg(test)]
mod tests;
