//! The edit history as the sessions reach it: [`Flight`], what a session's tool calls and step claims tell the hold
//! over its tree's watcher events, and the port [`EditHistory`] to the history itself (`ratatoskr::history`, compiled
//! until B1a Task 15b re-implements these calls).  Each call is blocking: a session makes it off the hub's workers.
//! [`Landing`] is the last act of an agent's write, which the history runs inside its own step.

use std::path::Path;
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
