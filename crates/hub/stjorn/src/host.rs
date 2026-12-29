//! What this crate's code reads of the hub it runs in (`docs/develop/hub.md`, "Crates of the hub"): [`Host`] (which
//! extends [`Base`]), the hub's parts at or below this crate, and the ports for the calls that go up the layer order ([`Agents`] and
//! [`AgentSession`] for the sessions, [`Timeline`], [`History`], [`Jobs`] for the hub's jobs, so that this crate
//! and the crates above it reach the job runner through no type of its own, and [`Projects`] for the open projects).
//! `ratatoskr::Front` implements them all (`front/hosts.rs`), so a `&Front` is a `&dyn Host` at every call.
//!
//! Each port method returns owned values or `Arc`s, never a guard: no lock is held across a call into the hub.

use crate::cleared::Out;
use hattr::host::{Base, Boxed};
use runstav::methods::agents::{
    ById, DoParams, Entry, MoveParams, SessionStatus, Slice, Snapshot, Started, Transcript,
};
use runstav::methods::exec::{ExecDone, ExecRow};
use runstav::methods::matrix::Role;
use runstav::wire::Error;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use stofn::caller::Caller;
use stofn::origin::{HoldSource, Origin};
use vordr::evidence::Evidence;

/// What a check's end calls ([`Host::on_check_ended`]).
pub type CheckEndedCb = Box<dyn Fn(&runstav::methods::runners::CheckEnded) + Send + Sync>;

/// The hub's parts this crate reads.
pub trait Host: Base + 'static {
    // the hub's own
    fn writer(&self) -> &vitni::coord::Writer;
    fn editors(&self) -> &Arc<kall::editors::Editors>;
    fn dirs(&self) -> &OnceLock<crate::graph::StoreDirs>;
    fn browser_nevers(&self) -> &kanna::nevers::Nevers;
    fn tools(&self) -> &Arc<verk::Coord>;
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

    /// The settings read again; their notices go out.
    fn refresh_settings(&self) -> Boxed<'_, ()>;
    /// The gateway follows the budgets of JOB.
    fn follow_budget<'a>(&'a self, job: &'a str) -> Boxed<'a, ()>;
    /// The plugins' MCP tools changed: the connections are told.
    fn plugins_refresh(&self);
    /// A binding or the setting `agents.outside-manager` changed: each live outside bridge's tool list is made again, and
    /// a bridge whose list moved is told (`tools/list_changed`). The default: none.
    fn outside_refresh(&self) {}
    /// S joins the disk register of the jobs' queue. `Err`: the job runner is not open (it opens at the hub's start).
    fn add_disk_source(&self, s: Arc<dyn forseti::disk::DiskSource>) -> Result<(), Error>;
    /// CB hears each gate check that ends, once, when its last stage's row is final. `Err` as above.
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
    fn jobs(&self) -> &dyn Jobs;
    fn projects(&self) -> &dyn Projects;
}

/// A shared host is the host: a `&Arc<dyn Host>` passes where a `&dyn Host` is taken (an unsizing coercion never
/// looks through the `Arc`, as `&Arc<Front>` to `&Front` did).
impl<H: Host + ?Sized> Host for Arc<H> {
    fn writer(&self) -> &vitni::coord::Writer {
        (**self).writer()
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
    fn tools(&self) -> &Arc<verk::Coord> {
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
    fn refresh_settings(&self) -> Boxed<'_, ()> {
        (**self).refresh_settings()
    }
    fn follow_budget<'a>(&'a self, job: &'a str) -> Boxed<'a, ()> {
        (**self).follow_budget(job)
    }
    fn plugins_refresh(&self) {
        (**self).plugins_refresh();
    }
    fn outside_refresh(&self) {
        (**self).outside_refresh();
    }
    fn add_disk_source(&self, s: Arc<dyn forseti::disk::DiskSource>) -> Result<(), Error> {
        (**self).add_disk_source(s)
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
    fn jobs(&self) -> &dyn Jobs {
        (**self).jobs()
    }
    fn projects(&self) -> &dyn Projects {
        (**self).projects()
    }
}

/// A project that the hub has open now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenProject {
    pub id: String,
    /// The number of this opening: a project that closes and opens again has another one.
    pub epoch: u64,
    /// The main checkout.
    pub root: PathBuf,
    /// The checkouts to follow: the main one and each one that somebody holds.
    pub checkouts: Vec<PathBuf>,
}

/// Who needs a checkout followed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HeldBy {
    /// The agent's session with this id, until it ends.
    Session(String),
    /// The editor of this connection, until it closes.
    Conn(u64),
}

/// The open projects (docs/develop/hub.md, "Open projects"). A follower reads the list when the bus store
/// `straumr::PROJECTS` says that it changed. It does its work for one opening of a project, named by its EPOCH: a call
/// about an opening that is over does nothing.
pub trait Projects: Send + Sync {
    /// The projects that are open now, by id.
    fn open(&self) -> Vec<OpenProject>;
    /// The events of the project's one watcher from now on; they end when it closes. None: that opening is over.
    fn events<'a>(
        &'a self,
        id: &'a str,
        epoch: u64,
    ) -> Boxed<'a, Option<std::sync::mpsc::Receiver<hrafn::WatchEvent>>>;
    /// The project's watcher watches each of BRANCHES by its ref, whatever checkout is on it. Give a branch once.
    fn watch_refs<'a>(&'a self, id: &'a str, epoch: u64, branches: Vec<String>) -> Boxed<'a, ()>;
    /// The checkout TREE joins the project's watcher; the checkout that the index takes as its base is in it already. False:
    /// it is not watched.
    fn join<'a>(&'a self, id: &'a str, epoch: u64, tree: hrafn::TreeSpec) -> Boxed<'a, bool>;
    /// BY holds CHECKOUT until BY ends, and its project is open or opens. False: it is not followed now (its project does not
    /// open, or BY has ended). A project that was asked for before keeps the hold, and follows the checkout when it opens.
    fn hold<'a>(&'a self, checkout: &'a Path, by: HeldBy) -> Boxed<'a, bool>;
    /// The session SID ended: it holds nothing any more.
    fn release(&self, sid: &str);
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
    fn prompt(&self, id: &str, text: Out, origin: Origin) -> Result<(), Error>;
    fn kill<'a>(&'a self, id: &'a str) -> Boxed<'a, Result<bool, Error>>;
    /// The budget's raise lifts its hold on session ID's queue (with RESUME the continue first): whether it held it.
    fn lift_budget(&self, id: &str, resume: bool) -> Result<bool, Error>;
    fn observations(&self) -> Vec<crate::supervisor::Obs>;
    fn mark_stalled(&self, id: &str);
    /// SOURCE no longer pauses session ID's turn running (its hold on the queue stays).
    fn drop_pending(&self, id: &str, source: HoldSource) -> Result<(), Error>;
    fn cancel_after_tool(&self, id: &str, source: HoldSource) -> Result<(), Error>;
    /// The rows IDS of the Agents panel changed in a part that is not the session's own (its budget's card or limit).
    fn rows_changed(&self, ids: Vec<String>);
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
    fn rotate<'a>(&'a self, sid: &'a str, first: crate::cleared::Draft) -> Boxed<'a, bool>;
    /// Session SID's role is ROLE in the store.
    fn record_role<'a>(&'a self, sid: &'a str, role: &'a str) -> Boxed<'a, ()>;
    /// Session SID's rows leave the store.
    fn delete_row<'a>(&'a self, sid: &'a str) -> Boxed<'a, ()>;
    /// The sessions the store records, each with its worktree.
    fn recorded(&self) -> Boxed<'_, Vec<Recorded>>;
}

/// A transcript entry with its number in the transcript.
pub struct NumberedEntry {
    pub number: u64,
    pub entry: Entry,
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
    fn entries_for(&self, mids: &HashSet<String>, cap: usize) -> Vec<NumberedEntry>;
    /// SLICE of this session as a manager agent is told it: no text of a private file, no secret and no private path.
    fn for_an_agent(&self, slice: Slice) -> Boxed<'_, Slice>;
    fn prompt(&self, text: Out, origin: Origin) -> Result<(), Error>;
    fn prompt_keyed(&self, text: Out, origin: Origin, key: Option<String>) -> Result<(), Error>;
    fn steer_in(&self, text: Out);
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
    fn pair_write(&self, w: verk::pair::PairWrite) -> Boxed<'_, Result<String, String>>;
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

/// A session the store records, with its worktree.
pub struct Recorded {
    pub sid: String,
    pub worktree: PathBuf,
}

/// The commit a tree's history started from.
pub struct BaseCommit {
    pub tree: String,
    pub commit: String,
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
    fn base_commits(&self, state: PathBuf, trees: Vec<PathBuf>) -> Boxed<'static, Vec<BaseCommit>>;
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

/// What a gate reads of a job it repeats: the job row's command, folder, kind and image (a view of the job store, kept
/// nowhere).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobMeta {
    pub cwd: String,
    pub argv: Vec<String>,
    pub kind: String,
    pub image: Option<String>,
}

/// What a move of a job to a machine did ([`Jobs::move_job`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobMoved {
    /// It waited: it now waits for the machine named.
    Requeued,
    /// It is already there: nothing changed.
    Same,
    /// It runs on the machine named here: nothing stopped (only the user's Restart on the hub's card moves it).
    Running(String),
}

/// A job a session started that waits or runs: its id, its label (its name, else its command) and when it started.
#[derive(Clone, Debug, PartialEq)]
pub struct RunningJob {
    pub id: String,
    pub label: String,
    pub started: f64,
}

/// Why [`JobEnds::next`] gives no end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndsGap {
    /// The reader fell behind and N events were dropped: the job store is the truth, the reader catches up from it.
    Lagged(u64),
    /// The job runner ended: no end comes again.
    Closed,
}

/// The ends of the hub's jobs, in order, from the moment the hub subscribed (the job store's events behind it).
pub trait JobEnds: Send {
    /// The next job that ended.
    fn next(&mut self) -> Boxed<'_, Result<ExecDone, EndsGap>>;
}

/// The local pool's slots.
pub struct SlotCounts {
    pub total: usize,
    pub free: usize,
}

/// A job's tree that moved while it ran: the files that changed, and its facts at submit.
pub struct MovedTree {
    pub files: Vec<String>,
    pub facts: vordr::facts::Facts,
}

/// Where a job a session started is now: `queued`, `on RUNNER` or `here`.
pub struct JobPlace {
    pub id: String,
    pub at: String,
}

/// A page of the ended jobs that a session started, as (id, session), by id, and whether more follow.
pub type EndedPage = (Vec<(String, String)>, bool);

/// The hub's jobs, as the plan runner, the sessions and the work views read them (`leidangr` behind it, in the jobs
/// service). An `Err` says that the service did not answer: it is never "no such job" or "no evidence".
pub trait Jobs: Send + Sync {
    /// Job ID's row.
    fn get<'a>(&'a self, id: &'a str) -> Boxed<'a, villa::Result<Option<ExecRow>>>;
    /// Job ID's end, once it ended.
    fn done<'a>(&'a self, id: &'a str) -> Boxed<'a, villa::Result<Option<ExecDone>>>;
    /// The jobs that wait or run, an error when the store cannot be read.
    fn live(&self) -> Boxed<'_, Result<Vec<ExecRow>, Error>>;
    /// The ended jobs that a session started after the job AFTER, one page at most. No call gives every job: the store
    /// holds thousands.
    fn ended<'a>(&'a self, after: Option<&'a str>) -> Boxed<'a, Result<EndedPage, Error>>;
    /// Job ID ended (its group stopped), its row once it ended.
    fn stop<'a>(&'a self, id: &'a str) -> Boxed<'a, Result<ExecRow, Error>>;
    /// Job ID's process is gone.
    fn process_gone<'a>(&'a self, id: &'a str) -> Boxed<'a, villa::Result<bool>>;
    /// A job runs in the folder TOP. A caller takes an `Err` as busy.
    fn busy_in<'a>(&'a self, top: &'a Path) -> Boxed<'a, villa::Result<bool>>;
    /// A job runs in the tree at TOP, or one ended there whose evidence is not settled yet. A caller takes an `Err` as
    /// busy, and shows it.
    fn busy_in_tree<'a>(&'a self, top: &'a Path) -> Boxed<'a, villa::Result<bool>>;
    /// Job ID's end was taken (its evidence recorded): it is no longer busy in its tree.
    fn settled<'a>(&'a self, id: &'a str) -> Boxed<'a, villa::Result<()>>;
    /// The ends that were not taken yet, for a reader that may have missed some.
    fn owed_ends(&self) -> Boxed<'_, villa::Result<Vec<ExecDone>>>;
    /// The local pool's slots: (all, free); none when the runner is not open.
    fn slot_counts(&self) -> Boxed<'_, villa::Result<Option<SlotCounts>>>;
    /// The first 3 lines of job ID's log, joined with ` / `, or why it could not be read: words for a person.
    fn log_head<'a>(&'a self, id: &'a str) -> Boxed<'a, String>;
    /// Job ID's tree moved while it ran: the files that changed and its facts at submit.
    fn moved<'a>(&'a self, id: &'a str) -> Boxed<'a, villa::Result<Option<MovedTree>>>;
    /// Job ID's evidence for TASK, from its end.
    fn evidence_of<'a>(
        &'a self,
        id: &'a str,
        task: &'a str,
    ) -> Boxed<'a, villa::Result<Option<Evidence>>>;
    /// Why job ID left no evidence.
    fn no_evidence<'a>(&'a self, id: &'a str) -> Boxed<'a, villa::Result<String>>;
    /// What job ID ran ([`JobMeta`]).
    fn meta<'a>(&'a self, id: &'a str) -> Boxed<'a, villa::Result<Option<JobMeta>>>;
    /// Session SESSION's next jobs go to MACHINE (its name as the user wrote it).
    fn prefer<'a>(&'a self, session: &'a str, machine: &'a str) -> Boxed<'a, villa::Result<()>>;
    /// Job ID moves to MACHINE, by BY.
    fn move_job<'a>(
        &'a self,
        id: &'a str,
        machine: &'a str,
        by: &'a str,
    ) -> Boxed<'a, villa::Result<JobMoved>>;
    /// Running job ID starts again on MACHINE, by BY: the new job's id.
    fn restart_on<'a>(
        &'a self,
        id: &'a str,
        machine: &'a str,
        by: &'a str,
    ) -> Boxed<'a, villa::Result<String>>;
    /// The jobs SESSION started that wait or run.
    fn running(&self, session: &str) -> Vec<RunningJob>;
    /// Whether SESSION is to be taken as waiting on a job, for a decision: when that is not known, yes.
    fn has_jobs(&self, session: &str) -> bool;
    /// The jobs SESSION started that wait or run, each with where it is: `queued`, `on RUNNER` or `here`.
    fn places(&self, session: &str) -> Vec<JobPlace>;
    /// What the woken agent reads of job D's end.
    fn wake_text(&self, d: &ExecDone) -> String;
    /// The note of a run whose tree moved: the FILES that changed.
    fn moved_line(&self, files: &[String]) -> String;
    /// The environment stamp of this machine's toolchain, once it is known.
    fn env_stamp(&self) -> Boxed<'_, String>;
    /// This machine's platform as the facts name it.
    fn platform(&self) -> String;
}
