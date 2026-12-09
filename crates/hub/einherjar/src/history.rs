//! The edit history as the sessions reach it: [`Flight`], what a session's tool calls and step claims tell the hold
//! over its tree's watcher events, and the port [`EditHistory`] to the history itself (`ratatoskr::history`, compiled
//! until B1a Task 15b re-implements these calls).  Each call is blocking: a session makes it off the hub's workers.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// A session's tool calls and step claims, as the hold over its tree's watcher events reads them: the session sets
/// `call` while a tool call runs and counts the steps it closes (`sent`); its claim stage counts the steps it has
/// claimed.  Busy while a call runs or a closed step is not claimed yet.
#[derive(Debug, Default)]
pub struct Flight {
    pub call: AtomicBool,
    pub sent: AtomicU64,
    pub claimed: AtomicU64,
}

impl Flight {
    pub fn busy(&self) -> bool {
        self.call.load(Ordering::SeqCst)
            || self.claimed.load(Ordering::SeqCst) < self.sent.load(Ordering::SeqCst)
    }
}

/// The hub's edit histories, one per project (`history::wire::Hubs` under the state folder).
pub trait EditHistory: Send + Sync {
    /// The history of the git worktree ROOT and its tree there; none for a folder that is no git worktree, or a
    /// history that does not open.
    fn of_tree(&self, b: &saman::Blocking, root: &Path) -> Option<Arc<dyn TreeHistory>>;
}

/// One worktree's edit history (`history::Hub` with its `Tree`).
pub trait TreeHistory: Send + Sync {
    /// An agent session works in the tree: its FLIGHT holds the watcher's events there until the guard drops.
    fn attach_agent(&self, flight: Arc<Flight>) -> Box<dyn Send + Sync>;
    /// A tool step's edits claimed: the files it NAMED, the watcher's events held while its call ran, and, with
    /// PLAIN_GIT, every path that differs from the head; one record of session SID caused by CAUSE at END.
    fn claim(
        &self,
        b: &saman::Blocking,
        named: &[String],
        plain_git: bool,
        sid: &str,
        cause: spor::Cause,
        end: f64,
    ) -> villa::Result<()>;
    /// The newest record session SID caused at or before END; with STEP, only one that step caused.
    fn newest_caused(
        &self,
        b: &saman::Blocking,
        sid: &str,
        end: f64,
        step: Option<i64>,
    ) -> Option<i64>;
    /// The boundary of a hold at NOW: the record the user's changes are read from.
    fn boundary(&self, b: &saman::Blocking, now: f64) -> villa::Result<i64>;
    /// The user's changes since record SINCE in the files the editor tracks, and those files.
    fn changes_since(
        &self,
        b: &saman::Blocking,
        since: i64,
    ) -> villa::Result<(String, Vec<String>)>;
    /// The cause the next batch of an open buffer's editor carries.
    fn note_cause(&self, cause: spor::Cause);
    /// The agent's write of BYTES to REL, recorded before it lands: one record of session SID caused by CAUSE.
    fn on_agent_write(
        &self,
        b: &saman::Blocking,
        rel: &str,
        bytes: &[u8],
        sid: &str,
        cause: spor::Cause,
        now: f64,
    ) -> villa::Result<()>;
}
