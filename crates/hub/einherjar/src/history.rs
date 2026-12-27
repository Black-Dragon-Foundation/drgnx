//! The edit history as the sessions reach it: [`Flight`], what a session's tool calls and step claims tell the hold
//! over its tree's watcher events, and the port [`EditHistory`] to the history itself (`ratatoskr::history`, compiled
//! until B1a Task 15b re-implements these calls).  Each call is blocking: a session makes it off the hub's workers.
//! [`Landing`] is the last act of an agent's write, which the history runs inside its own step.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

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

/// The worktree as it was at a point before a call's changes were claimed: what tells a session's change from one that
/// was made outside it.
#[derive(Clone, Debug)]
pub struct Start {
    /// The checkpoints' folder, and the tree of the session's folder there.
    pub checkpoints: PathBuf,
    pub tree: String,
    /// The history's place then ([`TreeHistory::mark`]): a later change of a file is newer than the tree.
    pub mark: i64,
    /// Taken before the call ran; else after an earlier step, and a change from outside can be in between.
    pub before_run: bool,
}

/// The trees of a session's calls: one before each call that may write, taken before the call runs, and the one after the
/// last edit step for a call that told the hub too late.
#[derive(Debug, Default)]
pub struct Starts {
    calls: Mutex<HashMap<String, Start>>,
    after: Mutex<Option<Start>>,
}

impl Starts {
    /// The tree before the call `call`.
    pub fn before(&self, call: &str, start: Start) {
        saman::lock(&self.calls).insert(call.to_owned(), start);
    }

    /// A new tree of the call `call` is being taken: an older one is not the tree before it any more.
    pub fn forget(&self, call: &str) {
        saman::lock(&self.calls).remove(call);
    }

    /// The tree after a step.
    pub fn after(&self, start: Start) {
        *saman::lock(&self.after) = Some(Start {
            before_run: false,
            ..start
        });
    }

    /// The tree to measure the call `call` from: its own, else the one after the last step; none when there is neither.
    pub fn take(&self, call: Option<&str>) -> Option<Start> {
        let own = call.and_then(|c| saman::lock(&self.calls).remove(c));
        own.or_else(|| saman::lock(&self.after).clone())
    }
}

/// The hub's edit histories, one per project (`history::wire::Hubs` under the state folder).
pub trait EditHistory: Send + Sync {
    /// The history of the git worktree ROOT and its tree there; none for a folder that is no git worktree, or a
    /// history that does not open.
    fn of_tree(&self, b: &saman::Blocking, root: &Path) -> Option<Arc<dyn TreeHistory>>;
}

/// A closed tool step, as [`TreeHistory::claim`] takes it.
pub struct StepClaim<'a> {
    /// The files that the call named, from the session's folder.
    pub named: &'a [String],
    /// Whether git's own list of changes may be read in this tree.
    pub plain_git: bool,
    pub sid: &'a str,
    pub cause: spor::Cause,
    /// When the step ended.
    pub end: f64,
    /// The tree from before the call.
    pub start: Option<&'a Start>,
}

/// One worktree's edit history (`history::Hub` with its `Tree`).
pub trait TreeHistory: Send + Sync {
    /// An agent session works in the tree: its FLIGHT holds the watcher's events there until the guard drops.
    fn attach_agent(&self, flight: Arc<Flight>) -> Box<dyn Send + Sync>;
    /// A tool step's edits claimed: the files it named, the watcher's events held while its call ran, and, with
    /// `plain_git`, every path that differs from the head; one record of its session.
    fn claim(&self, b: &saman::Blocking, step: StepClaim<'_>) -> villa::Result<()>;
    /// The place in the history that a tree taken now is of: the stream of CAUSE's task has this many events.
    fn mark(&self, b: &saman::Blocking, cause: &spor::Cause) -> villa::Result<i64>;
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
    /// The agent's write of BYTES to REL: LANDING puts them in the file, and one record of session SID caused by CAUSE
    /// says so.  The two are one step for every claim of the tree, and a write that does not land has no record.  A
    /// history that cannot record leaves LANDING as it is: the caller lands it ([`Landing::end`]).
    fn on_agent_write(
        &self,
        b: &saman::Blocking,
        rel: &str,
        bytes: &[u8],
        sid: &str,
        cause: spor::Cause,
        landing: &Arc<Landing>,
    ) -> villa::Result<()>;
}

/// The last act of an agent's write: its new bytes wait beside the file, on the disk, and this puts them in its place
/// (a rename).  It runs once, whoever asks first: the history inside its own step, or the writer when there is no
/// history.
pub struct Landing(Mutex<Place>);

type Put = Box<dyn FnOnce(&saman::Blocking) -> villa::Result<()> + Send>;

enum Place {
    Waits(Put),
    Landed,
    Failed(villa::Error),
    /// The act began and did not end (it panicked), or its error was told already.
    Over,
}

impl Landing {
    pub fn new(
        put: impl FnOnce(&saman::Blocking) -> villa::Result<()> + Send + 'static,
    ) -> Arc<Landing> {
        Arc::new(Landing(Mutex::new(Place::Waits(Box::new(put)))))
    }

    /// The landing of a write whose file holds the bytes already.
    pub fn landed() -> Arc<Landing> {
        Arc::new(Landing(Mutex::new(Place::Landed)))
    }

    /// Lands the write unless that was done; whether the file holds the bytes.
    pub fn land(&self, b: &saman::Blocking) -> bool {
        // taken out, so it runs once and with no lock held
        let was = std::mem::replace(&mut *saman::lock(&self.0), Place::Over);
        let now = match was {
            Place::Waits(put) => match put(b) {
                Ok(()) => Place::Landed,
                Err(e) => Place::Failed(e),
            },
            was => was,
        };
        let landed = matches!(now, Place::Landed);
        *saman::lock(&self.0) = now;
        landed
    }

    /// [`Landing::land`], and why the file does not hold the bytes.
    pub fn end(&self, b: &saman::Blocking) -> villa::Result<()> {
        if self.land(b) {
            return Ok(());
        }
        match std::mem::replace(&mut *saman::lock(&self.0), Place::Over) {
            Place::Failed(e) => Err(e),
            _ => Err(villa::Error::internal("the write of the file did not end")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn start(tree: &str, before_run: bool) -> Start {
        Start {
            checkpoints: PathBuf::new(),
            tree: tree.into(),
            mark: 0,
            before_run,
        }
    }

    /// A card waits after a first tree, and the second one is late: the call is measured from the tree after the last
    /// step, which says that it is not from before the call, and never from the first.
    #[test]
    fn a_tree_from_before_a_wait_is_not_the_tree_before_the_call() {
        let starts = Starts::default();
        starts.after(start("step", true));
        starts.before("c", start("first", true));
        starts.forget("c");
        let got = starts.take(Some("c")).expect("the tree after the step");
        assert_eq!((got.tree.as_str(), got.before_run), ("step", false));
    }
}
