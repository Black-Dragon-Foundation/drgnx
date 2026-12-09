//! The UI thread's file IO runs here: a job goes to the engine's work pool and the UI thread goes on. A job's result
//! reaches the UI thread as a [`Msg`](crate::link::Msg) or a notice, never as a wait. The pool has one worker, so jobs
//! run in the order they were sent.

use std::sync::Arc;

use tidindi::{Level, Notice, Notices};

/// The work pool the UI thread's own jobs run on, and the notices a failed job says.
pub struct Background {
    pool: Arc<saman::Executor>,
    notices: Arc<Notices>,
}

impl Background {
    pub fn new(pool: Arc<saman::Executor>, notices: Arc<Notices>) -> Background {
        Background { pool, notices }
    }

    /// WORK on the pool, named NAME. It never waits for the job: a failure is one notice.
    pub fn run(
        &self,
        name: &'static str,
        work: impl FnOnce() -> villa::Result<()> + Send + 'static,
    ) {
        let notices = self.notices.clone();
        self.pool
            .spawn(name, async move {
                if let Err(e) = work() {
                    notices.post(Notice {
                        source: "app".into(),
                        level: Level::Warning,
                        title: format!("{name} did not finish"),
                        text: e.to_string(),
                        ..Notice::default()
                    });
                }
            })
            .detach("a UI-thread job's result is a notice or a message, nothing awaits it");
    }

    /// Wait until every job sent before this call has run (a test or a tool; never the UI thread).
    pub fn flush(&self) {
        let marker = self.pool.spawn("app:flush", async {});
        // a marker behind the jobs sent before it: the pool has one worker, so they have run when it has
        self.pool.block_on(marker).unwrap_or_default();
    }
}
