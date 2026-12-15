//! What this crate's code reads of the hub it runs in (`docs/develop/hub.md`, "Crates of the hub"): [`Host`], the
//! hub's parts at or below this crate, and the ports for the calls that go up the layer order ([`Agents`] and
//! [`AgentSession`] for the sessions, [`Timeline`], [`History`]).  `ratatoskr::Front` implements them all
//! (`front/hosts.rs`), so a `&Front` is a `&dyn Host` at every call.
//!
//! Each port method returns owned values or `Arc`s, never a guard: no lock is held across a call into the hub.

use runstav::methods::agents::{
    ById, DoParams, Entry, MoveParams, SessionStatus, Snapshot, Started, Transcript,
};
use runstav::methods::matrix::Role;
use runstav::wire::Error;
use serde_json::Value;
use std::collections::HashSet;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use stofn::caller::Caller;
use stofn::origin::{HoldSource, Origin};

/// A port's future: owned, sent across threads.
pub type Boxed<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The hub's parts this crate reads.
pub trait Host: Send + Sync + 'static {
    // the hub's own
    fn writer(&self) -> &vitni::coord::Writer;
    fn settings(&self) -> &Arc<hattr::Settings>;
    fn editors(&self) -> &Arc<kall::editors::Editors>;
    fn dirs(&self) -> &OnceLock<crate::graph::StoreDirs>;
    fn browser_nevers(&self) -> &kanna::nevers::Nevers;
    fn tools(&self) -> &Arc<norn::tools::Coord>;
    // this crate's, held by the hub
    fn orch(&self) -> &crate::orch::gates::Runs;
    fn queue(&self) -> &crate::orch::queue::Queue;
    fn groups(&self) -> &crate::orch::groups::Listed;
    fn runs(&self) -> &crate::runner::Runs;
    fn matrix(&self) -> &crate::matrix_gate::MatrixGate;
    fn budgets(&self) -> &crate::budget::Budgets;
    fn supervisor(&self) -> &crate::supervisor::Supervisor;
    fn briefs(&self) -> &crate::brief::Briefs;
    fn manager(&self) -> &crate::manager::Managers;
    fn records(&self) -> &crate::records::Mirrors;
    fn plugins(&self) -> &crate::plugins::Plugins;
    fn predict(&self) -> &Arc<crate::runner::predict::Live>;
    fn huddles(&self) -> &Arc<crate::runner::huddle::Huddles>;
    fn say(&self) -> &crate::say::Say;
    fn outside(&self) -> &crate::outside::Bound;
    fn exec(&self) -> &leidangr::exec::Runner;

    /// EVENT with DATA to every editor.
    fn broadcast(&self, event: &str, data: Value);
    /// The settings read again; their notices go out.
    fn refresh_settings(&self) -> Boxed<'_, ()>;
    /// The gateway follows the budgets of JOB.
    fn follow_budget<'a>(&'a self, job: &'a str) -> Boxed<'a, ()>;
    /// SID is a manager: its MCP connection gets the manager's tools.
    fn mark_manager(&self, sid: &str);
    /// The plugins' MCP tools changed: the connections are told.
    fn plugins_refresh(&self);
    /// The queue of every machine, once the job runner is open (`exec::queue`; it opens at the hub's start).
    fn exec_queue(&self) -> Result<Arc<leidangr::runners::queue::Queue>, Error>;
    /// `exec/start` of the sealed job S, made by the hub (`exec::start_sealed`).
    fn start_sealed<'a>(
        &'a self,
        s: &'a Sealed,
        p: runstav::methods::exec::StartParams,
    ) -> Boxed<'a, Result<runstav::methods::exec::Started, Error>>;

    // the ports
    fn agents(&self) -> &dyn Agents;
    fn timeline(&self) -> &dyn Timeline;
    fn history(&self) -> &dyn History;
}

/// A shared host is the host: a `&Arc<dyn Host>` passes where a `&dyn Host` is taken (an unsizing coercion never
/// looks through the `Arc`, as `&Arc<Front>` to `&Front` did).
impl<H: Host + ?Sized> Host for Arc<H> {
    fn writer(&self) -> &vitni::coord::Writer {
        (**self).writer()
    }
    fn settings(&self) -> &Arc<hattr::Settings> {
        (**self).settings()
    }
    fn editors(&self) -> &Arc<kall::editors::Editors> {
        (**self).editors()
    }
    fn dirs(&self) -> &OnceLock<crate::graph::StoreDirs> {
        (**self).dirs()
    }
    fn browser_nevers(&self) -> &kanna::nevers::Nevers {
        (**self).browser_nevers()
    }
    fn tools(&self) -> &Arc<norn::tools::Coord> {
        (**self).tools()
    }
    fn orch(&self) -> &crate::orch::gates::Runs {
        (**self).orch()
    }
    fn queue(&self) -> &crate::orch::queue::Queue {
        (**self).queue()
    }
    fn groups(&self) -> &crate::orch::groups::Listed {
        (**self).groups()
    }
    fn runs(&self) -> &crate::runner::Runs {
        (**self).runs()
    }
    fn matrix(&self) -> &crate::matrix_gate::MatrixGate {
        (**self).matrix()
    }
    fn budgets(&self) -> &crate::budget::Budgets {
        (**self).budgets()
    }
    fn supervisor(&self) -> &crate::supervisor::Supervisor {
        (**self).supervisor()
    }
    fn briefs(&self) -> &crate::brief::Briefs {
        (**self).briefs()
    }
    fn manager(&self) -> &crate::manager::Managers {
        (**self).manager()
    }
    fn records(&self) -> &crate::records::Mirrors {
        (**self).records()
    }
    fn plugins(&self) -> &crate::plugins::Plugins {
        (**self).plugins()
    }
    fn predict(&self) -> &Arc<crate::runner::predict::Live> {
        (**self).predict()
    }
    fn huddles(&self) -> &Arc<crate::runner::huddle::Huddles> {
        (**self).huddles()
    }
    fn say(&self) -> &crate::say::Say {
        (**self).say()
    }
    fn outside(&self) -> &crate::outside::Bound {
        (**self).outside()
    }
    fn exec(&self) -> &leidangr::exec::Runner {
        (**self).exec()
    }
    fn broadcast(&self, event: &str, data: Value) {
        (**self).broadcast(event, data);
    }
    fn refresh_settings(&self) -> Boxed<'_, ()> {
        (**self).refresh_settings()
    }
    fn follow_budget<'a>(&'a self, job: &'a str) -> Boxed<'a, ()> {
        (**self).follow_budget(job)
    }
    fn mark_manager(&self, sid: &str) {
        (**self).mark_manager(sid);
    }
    fn plugins_refresh(&self) {
        (**self).plugins_refresh();
    }
    fn exec_queue(&self) -> Result<Arc<leidangr::runners::queue::Queue>, Error> {
        (**self).exec_queue()
    }
    fn start_sealed<'a>(
        &'a self,
        s: &'a Sealed,
        p: runstav::methods::exec::StartParams,
    ) -> Boxed<'a, Result<runstav::methods::exec::Started, Error>> {
        (**self).start_sealed(s, p)
    }
    fn agents(&self) -> &dyn Agents {
        (**self).agents()
    }
    fn timeline(&self) -> &dyn Timeline {
        (**self).timeline()
    }
    fn history(&self) -> &dyn History {
        (**self).history()
    }
}

/// A job the hub starts for a command it doesn't trust (`orch::gates`' runs: the command an agent ran, or the pack's
/// over a tree an agent wrote; a bisect's predicate).  It runs in an agent's sandbox (the Session launch shape) with
/// the tree TREE its only writable folder, on this machine, as the starter `sealed-LABEL`: no session holds it, so its
/// events reach no agent; the hub's own decision, so no matrix cell is asked.
pub struct Sealed {
    /// Letters, digits, `-` and `_`: the job's sandbox folders are keyed by it.
    pub label: String,
    pub tree: PathBuf,
}

/// The agent sessions the hub holds (`agents::Hub`).
pub trait Agents: Send + Sync {
    /// Wakes when any session changed (a turn began or ended, a status moved, a process came or went): the event that
    /// replaces a look at the sessions on an interval.
    fn changes(&self) -> tokio::sync::watch::Receiver<u64>;
    fn find(&self, id: &str) -> Result<Arc<dyn AgentSession>, Error>;
    fn get(&self, id: &str) -> Result<Transcript, Error>;
    fn snapshots(&self) -> Vec<Snapshot>;
    fn who(&self, sid: &str) -> Option<norn::matrix::Who>;
    fn worktree(&self, sid: &str) -> Option<PathBuf>;
    fn db(&self) -> Option<&urdr::Handle>;
    /// What a manager delegated to worker SID (CELLS, as JSON) kept in the sessions' store, as of AT.
    fn keep_delegation<'a>(
        &'a self,
        sid: &'a str,
        cells: String,
        at: f64,
    ) -> Boxed<'a, Result<(), String>>;
    fn live_sessions(&self) -> Vec<Arc<dyn AgentSession>>;
    fn prompt(&self, id: &str, text: String, origin: Origin) -> Result<(), Error>;
    fn kill<'a>(&'a self, id: &'a str) -> Boxed<'a, Result<bool, Error>>;
    /// The budget's raise lifts its hold on session ID's queue (with RESUME the continue first): whether it held it.
    fn lift_budget(&self, id: &str, resume: bool) -> Result<bool, Error>;
    fn observations(&self) -> Vec<crate::supervisor::Obs>;
    fn mark_stalled(&self, id: &str);
    /// SOURCE no longer pauses session ID's turn running (its hold on the queue stays).
    fn drop_pending(&self, id: &str, source: HoldSource) -> Result<(), Error>;
    fn cancel_after_tool(&self, id: &str, source: HoldSource) -> Result<(), Error>;
    /// A session started as CALLER (`agents/start`).
    fn start<'a>(
        &'a self,
        p: runstav::methods::agents::StartParams,
        caller: &'a Caller,
    ) -> Boxed<'a, Result<Started, Error>>;
    /// A session started by the hub as the user, the child of PARENT, with the id SID.
    fn start_child<'a>(
        &'a self,
        p: runstav::methods::agents::StartParams,
        parent: &'a str,
        sid: &'a str,
    ) -> Boxed<'a, Result<Started, Error>>;
    /// `agents/do` as CALLER.
    fn do_op<'a>(&'a self, caller: &'a Caller, p: DoParams) -> Boxed<'a, Result<bool, Error>>;
    /// `agents/stop` as CALLER.
    fn stop<'a>(&'a self, caller: &'a Caller, p: ById) -> Boxed<'a, Result<bool, Error>>;
    /// `agents/move` as CALLER.
    fn move_to<'a>(
        &'a self,
        caller: &'a Caller,
        p: MoveParams,
    ) -> Boxed<'a, Result<Started, Error>>;
    /// Session SID ends and starts afresh with FIRST as its first prompt (false: it could not).
    fn rotate<'a>(&'a self, sid: &'a str, first: String) -> Boxed<'a, bool>;
    /// Session SID's role is ROLE in the store.
    fn record_role<'a>(&'a self, sid: &'a str, role: &'a str) -> Boxed<'a, ()>;
    /// Session SID's rows leave the store.
    fn delete_row<'a>(&'a self, sid: &'a str) -> Boxed<'a, ()>;
    /// The sessions the store records, each with its worktree.
    fn recorded(&self) -> Boxed<'_, Vec<(String, PathBuf)>>;
}

/// One session (`agents::session::Session`).
pub trait AgentSession: Send + Sync {
    fn id(&self) -> &str;
    fn cwd(&self) -> &Path;
    fn parent(&self) -> Option<&str>;
    fn status(&self) -> SessionStatus;
    fn role(&self) -> Role;
    fn who(&self) -> norn::matrix::Who;
    fn job_id(&self) -> Option<&str>;
    fn worktree(&self) -> PathBuf;
    fn project(&self) -> Option<String>;
    fn current_step(&self) -> Option<i64>;
    fn observe(&self) -> crate::supervisor::Obs;
    fn snapshot(&self) -> Snapshot;
    fn entries_for(&self, mids: &HashSet<String>, cap: usize) -> Vec<(u64, Entry)>;
    fn prompt(&self, text: String, origin: Origin) -> Result<(), Error>;
    fn prompt_keyed(&self, text: String, origin: Origin, key: Option<String>) -> Result<(), Error>;
    fn steer_in(&self, text: String);
    fn do_op(&self, p: DoParams) -> Result<bool, Error>;
    fn refuse_wait(&self) -> u32;
    fn lift_budget(&self, resume: bool) -> bool;
    fn mark_stalled(&self);
    fn drop_pending(&self, source: HoldSource);
    fn hooks_unread(&self, step: &str, why: &str) -> String;
    fn hook_note(&self, step: Option<i64>, source: Option<String>, text: String);
    fn hook_site(
        &self,
        at: crate::hook_points::At,
    ) -> Boxed<'_, Result<crate::hook_points::Site, String>>;
    fn pair_read(&self, path: String) -> Boxed<'_, Result<String, String>>;
    fn pair_write(&self, w: norn::tools::pair::PairWrite) -> Boxed<'_, Result<String, String>>;
    /// CONCLUSION was recorded by this session's current step (its next write names it as the reason).
    fn conclusion_recorded(&self, conclusion: &str);
    /// No turn runs and none is queued.
    fn is_free(&self) -> bool;
    /// The rows of the steps it closed are written.
    fn steps_written(&self) -> Boxed<'_, ()>;
    /// The command of its shell step running now.
    fn open_shell_command(&self) -> Option<String>;
}

/// The timeline (`timeline::Timeline`).
pub trait Timeline: Send + Sync {
    /// The task session SID ended: the checkpoint cap may prune its snapshots.
    fn session_finished(&self, sid: &str);
    /// A step row as the wire's step.
    fn wire_for(&self, s: norn::read::steps::Step) -> Boxed<'_, runstav::methods::timeline::Step>;
}

/// The edit history (`history`, compiled until B1a Task 15b re-implements these calls).
pub trait History: Send + Sync {
    /// A merge of SOURCE into TARGET (whose head was OLD) is recorded in TARGET's history, under the state folder.
    fn merge_record<'a>(
        &'a self,
        state: &'a Path,
        target: &'a Path,
        source: &'a Path,
        old: Option<String>,
    ) -> Boxed<'a, ()>;
    /// The commit each of TREES' histories started from (those that have one), by the tree's path, under the state
    /// folder STATE (read off the async threads).
    fn base_commits(
        &self,
        state: PathBuf,
        trees: Vec<PathBuf>,
    ) -> Boxed<'static, Vec<(String, String)>>;
    /// The newest history record session SID made of the text of REL in the tree at TREE (the comments' writer),
    /// asked of the history's own thread.
    fn newest_write<'a>(
        &'a self,
        tree: &'a Path,
        rel: &'a str,
        sid: &'a str,
    ) -> Boxed<'a, Option<i64>>;
    /// The files session SID edited (its worktree's changes since its base; none: no record).
    fn edited_files<'a>(&'a self, sid: &'a str) -> Boxed<'a, Vec<String>>;
}
