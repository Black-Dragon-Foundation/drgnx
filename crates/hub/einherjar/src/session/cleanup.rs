//! A session's two cleanup lists (docs/develop/hub.md, "A session's life"): what goes with its process
//! ([`life::Effect::ProcessGone`], once per process) and what goes with the session ([`life::Effect::SessionEnd`], once,
//! after its process's).  The transition says which is due; nothing else frees what they free.
//!
//! - Its process's: the turn cancelled and the group ended (as it goes, [`Going`]), the worktree's stubs, the provider
//!   proxy, the gateway registration and its jobs' booking, the current ask, presence and traces.
//! - Its own: the MCP session (its socket opens with the first launch and closes only here), the identity, what a manager delegated to it (in memory and in `runtime.db`), its budget scope, the pair
//!   door's hold, the wakes of its jobs, a planning session's planning, and its place in the hub's table.  Its row
//!   stays, the tombstone.

use super::*;
use std::pin::Pin;

/// How a session's process goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Going {
    /// It exited on its own (or was gone already): nothing is signalled.
    Exited,
    /// Closed on purpose (idle on a job, a swap): `session/close`, then the group.
    Closed,
    /// `agents/stop`: the turn cancelled, then the group, with a grace period.
    Stopped,
    /// `agents/kill`, a lock broken: the group at once.
    Killed,
}

impl cell::Leaving {
    /// The lists of the process that left, run in order once the row and the transcript have landed (what follows reads
    /// them): its own, then the session's when FX ends it.
    pub(super) async fn clean_up(self, fx: &[life::Effect], going: Going) {
        let end = fx.iter().find_map(|e| match e {
            life::Effect::SessionEnd(reason) => Some(reason.clone()),
            _ => None,
        });
        let me = self.process.clone();
        let run = me.clone();
        me.uncut(async move {
            run.run_lists(end, going).await;
            drop(self);
        })
        .await;
    }
}

impl Session {
    /// RUN in a task of its own, counted by the hub until it ends.  The caller waits for it, but a caller that is cut
    /// (the hub's stop ends the task that ran a kill) leaves it to run to its end: a clean-up cut part way drops the
    /// session's network without its end.
    async fn uncut(&self, run: impl Future<Output = ()> + Send + 'static) {
        let running = self.front().map(|f| f.agent_hub().cleaning());
        let task: Pin<Box<dyn Future<Output = ()> + Send>> = Box::pin(async move {
            run.await;
            drop(running);
        });
        annall::done(
            crate::clock::spawn("session:clean-up", task).await,
            "session",
        );
    }

    /// The lists of [`cell::Leaving::clean_up`].
    async fn run_lists(self: Arc<Self>, end: Option<life::EndReason>, going: Going) {
        // `going` is the typed reason: exited on its own, closed, stopped (`agents/stop`), killed
        tracing::info!(sid = self.id, ?going, "a session's process leaves its cell");
        self.flush_transcript();
        // what changed last, to the views that are open: the cell publishes this process no more
        self.emit();
        self.commit().await;
        self.disk.written().await;
        self.process_gone(going).await;
        if let Some(reason) = end {
            self.session_end(&reason).await;
        }
        self.changed();
    }

    /// A launch landed on a row that no longer waits on it (a stop or a kill came first, and ended the session with its
    /// lists): its process's list, the group at once, so no process is left over, and what its object took as it was
    /// made ([`super::spawn::assemble`]: the identity, the budget scope) given back.  The row is not touched.
    pub(super) async fn end_launched(self: &Arc<Self>) {
        let me = self.clone();
        self.uncut(async move { me.run_end_launched().await }).await;
    }

    /// The list of [`Session::end_launched`].
    async fn run_end_launched(self: Arc<Self>) {
        self.process_gone(Going::Killed).await;
        self.identities.free(&self.id);
        self.budgets.unenroll(&self.scope());
        // the launch opened the session's socket again after the session's end had closed it
        if let Some(front) = self.front() {
            annall::done(front.mcp().close(&self.id).await, "session");
        }
    }

    /// Its network ends (the provider proxy, the browser's, the keychain bus): taken from its slot first, so the lock is
    /// never held across the end's wait.
    pub(super) async fn end_net(&self) {
        let net = lock(&self.net).take();
        if let Some(n) = net {
            n.end().await;
        }
    }

    /// What is bound to its process, gone.
    async fn process_gone(self: &Arc<Self>, going: Going) {
        match going {
            Going::Exited => {}
            Going::Closed => {
                annall::done(self.conn.close_session(&self.acp).await, "session");
                draugr::kill_group(self.conn.pid(), STOP_GRACE, &draugr::RealSignaller).await;
            }
            Going::Stopped | Going::Killed => {
                annall::done(self.conn.cancel(&self.acp), "session");
                let grace = if going == Going::Killed {
                    Duration::ZERO
                } else {
                    STOP_GRACE
                };
                draugr::kill_group(self.conn.pid(), grace, &draugr::RealSignaller).await;
            }
        }
        // the last steps first: each ends its own operation, with what its tool reported
        self.steps_written().await;
        self.flow.end_begun(self.history.as_ref(), &self.id).await;
        self.remove_stubs().await;
        self.end_net().await;
        let Some(front) = self.front() else { return };
        // its gateway token no longer forwards and its jobs are no longer booked (a next launch registers its own)
        for j in front.budgets().job_of(&self.id) {
            front.budgets().unbind_job(&j);
        }
        if let Some(t) = self.take_gateway() {
            annall::done(front.unregister_gateway(&t).await, "session");
        }
        asks_gone(&*front, &self.id).await;
    }

    /// What is bound to the session, gone: it ended for REASON (the cell's one list, [`SessionCell::end_bound`]).
    async fn session_end(self: &Arc<Self>, reason: &life::EndReason) {
        // the editors' last snapshot of it says why it ended
        self.emit();
        self.cell.end_bound(reason, self.role()).await;
    }
}
