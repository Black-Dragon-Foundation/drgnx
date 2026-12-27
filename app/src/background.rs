//! The UI thread's file IO runs here: a job goes into one queue and the UI thread goes on. A job's result reaches the
//! UI thread as a [`Msg`](crate::link::Msg) or a notice, never as a wait. One consumer task on the engine's work pool
//! takes the jobs in the order they were sent and awaits each on the files' blocking class
//! ([`saman::blocking::FS`]) before it takes the next: the jobs run in order, the job gets the class's
//! [`saman::Blocking`] token, and the pool's worker never blocks on the disk.
//!
//! A job that may never end (a look at a folder on a mount that hangs) has a queue of its own (a second
//! [`Background`]), so that no other job waits for it. A request of which only the newest counts (an open) is a task
//! of its own ([`Background::latest`]).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use tidindi::{Level, Notice, Notices};

/// A job: its name and its work.
type Job = (
    &'static str,
    Box<dyn FnOnce(&saman::Blocking) -> villa::Result<()> + Send>,
);

/// The jobs not taken yet, and whether the consumer task runs. Both change under one lock, so a job sent while the
/// consumer ends either is taken by it or starts a new one: never lost.
#[derive(Default)]
struct Queue {
    jobs: VecDeque<Job>,
    draining: bool,
    /// The last consumer task started: [`Background::flush`] awaits it. It ends only when the queue is empty.
    consumer: Option<saman::Task<()>>,
}

/// The work pool the UI thread's own jobs run on, and the notices a failed job says.
pub struct Background {
    pool: Arc<saman::Executor>,
    notices: Arc<Notices>,
    queue: Arc<Mutex<Queue>>,
    /// The task of the newest request given to [`Background::latest`].
    latest: Mutex<Option<saman::Task<()>>>,
}

impl Background {
    pub fn new(pool: Arc<saman::Executor>, notices: Arc<Notices>) -> Background {
        Background {
            pool,
            notices,
            queue: Arc::default(),
            latest: Mutex::new(None),
        }
    }

    /// TASK, named NAME, is the newest of its kind: the one before it is cancelled and tells nothing. TASK waits on a
    /// blocking class for its own file work; it is not in the queue of [`Background::run`].
    pub fn latest(&self, name: &'static str, task: impl Future<Output = ()> + Send + 'static) {
        *saman::lock(&self.latest) = Some(self.pool.spawn(name, task));
    }

    /// WORK, named NAME, after every job sent before it. It never waits for the job: a failure is one notice.
    pub fn run(
        &self,
        name: &'static str,
        work: impl FnOnce(&saman::Blocking) -> villa::Result<()> + Send + 'static,
    ) {
        let mut q = saman::lock(&self.queue);
        q.jobs.push_back((name, Box::new(work)));
        if !std::mem::replace(&mut q.draining, true) {
            // the consumer before this one, if any, has ended: it set `draining` to false as its last step
            q.consumer = Some(
                self.pool
                    .spawn("app:io", drain(self.queue.clone(), self.notices.clone())),
            );
        }
    }

    /// Wait until every job sent before this call has run, and the newest request of [`Background::latest`] has ended (a
    /// test or a tool; never the UI thread, never a pool worker).
    pub fn flush(&self) {
        let consumer = saman::lock(&self.queue).consumer.take();
        // the consumer ends only when the queue is empty, so the jobs sent before this call have run when it has
        if let Some(c) = consumer {
            self.pool.block_on(c).unwrap_or_default();
        }
        let latest = saman::lock(&self.latest).take();
        if let Some(t) = latest {
            self.pool.block_on(t).unwrap_or_default();
        }
    }
}

impl Drop for Background {
    /// The jobs sent run on: dropping the consumer's task would cancel them.
    fn drop(&mut self) {
        if let Some(c) = saman::lock(&self.queue).consumer.take() {
            c.detach("the jobs sent before the app ended still run; a job's result is a notice or a message");
        }
    }
}

/// Take the jobs of QUEUE in order, each awaited on the files' class, until the queue is empty.
async fn drain(queue: Arc<Mutex<Queue>>, notices: Arc<Notices>) {
    loop {
        let next = {
            let mut q = saman::lock(&queue);
            let next = q.jobs.pop_front();
            if next.is_none() {
                q.draining = false;
            }
            next
        };
        let Some((name, work)) = next else {
            return;
        };
        let failed = match saman::blocking::FS.run(name, work).await {
            Ok(Ok(())) => None,
            Ok(Err(e)) | Err(e) => Some(e),
        };
        if let Some(e) = failed {
            notices.post(Notice {
                source: "app".into(),
                level: Level::Warning,
                title: format!("{name} did not finish"),
                text: e.to_string(),
                ..Notice::default()
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [D] pure: two jobs sent one after the other run in that order, the second only after the first ended, and
    /// `flush` returns only after both.
    #[test]
    fn jobs_run_in_order_and_flush_waits_for_them() {
        let pool = Arc::new(saman::Executor::new(1).unwrap());
        let bg = Background::new(pool, Arc::new(Notices::new()));
        let log = Arc::new(Mutex::new(Vec::new()));
        // opened once the second job was sent; a gate that stays shut fails the test in seconds
        let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let (first, shut) = (log.clone(), gate.clone());
        bg.run("test:first", move |_b| {
            // the first job ends only after the second was sent: a consumer that does not await it lets the second
            // run first, and the flush end before both
            let (open, changed) = &*shut;
            let (g, r) = changed
                .wait_timeout_while(saman::lock(open), std::time::Duration::from_secs(10), |o| {
                    !*o
                })
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            drop(g);
            assert!(!r.timed_out(), "the second job was never sent");
            saman::lock(&first).push("first");
            Ok(())
        });
        let second = log.clone();
        bg.run("test:second", move |_b| {
            saman::lock(&second).push("second");
            Ok(())
        });
        *saman::lock(&gate.0) = true;
        gate.1.notify_all();
        bg.flush();
        assert_eq!(*saman::lock(&log), ["first", "second"]);
    }
}
