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

/// The one semaphore of the process (a stub: every class shares it).
static SHARED: OnceLock<Arc<Semaphore>> = OnceLock::new();

impl Class {
    /// A class NAME of THREADS threads (0: the machine's cores less one, at least one, found at the first call) with at
    /// most QUEUE callers waiting for one.
    pub const fn new(name: &'static str, threads: usize, queue: usize) -> Class {
        Class {
            name,
            threads,
            queue,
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
    /// holds). Refused with [`villa::Kind::Unavailable`] when QUEUE callers wait already.
    pub async fn run<F, T>(&'static self, task: &'static str, f: F) -> villa::Result<T>
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        let permits = SHARED
            .get_or_init(|| Arc::new(Semaphore::new(self.threads())))
            .clone();
        self.waiting.fetch_add(1, Ordering::Relaxed);
        let permit = permits.acquire_owned().await;
        self.waiting.fetch_sub(1, Ordering::Relaxed);
        let permit = permit.map_err(|_| villa::Error::internal("a blocking class was closed"))?;
        self.running.fetch_add(1, Ordering::Relaxed);
        crate::spawn_blocking(task, move || {
            let _held = permit;
            let out = f();
            self.running.fetch_sub(1, Ordering::Relaxed);
            out
        })
        .await
    }
}

/// Git: `git` runs and the reads of repository files. 4 threads, 256 callers wait.
pub static GIT: Class = Class::new("git", 4, 256);

/// Files: walks, reads and appends. 8 threads, 1024 callers wait.
pub static FS: Class = Class::new("fs", 8, 1024);

/// SQLite: opening a store and the reads and writes that are not a store thread's. 4 threads, 256 callers wait.
pub static SQLITE: Class = Class::new("sqlite", 4, 256);

/// CPU: work that computes (a simulation, a compile, a hash of many files). The cores less one, 256 callers wait.
pub static CPU: Class = Class::new("cpu", 0, 256);

#[cfg(test)]
mod tests;
