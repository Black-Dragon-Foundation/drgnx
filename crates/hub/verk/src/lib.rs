//! Verk: the 16 coordination tools on `mimir` (docs/develop/coordination.md, "The tools"), the `work` and `memory`
//! facades, and the memory and research ops. The tools own no store: every write goes through `norn`'s writers (the
//! one writer of each `work.db` table), so a change in a tool rebuilds the tools' users, not `norn`'s 19 dependents.
//! Who calls a tool is `norn::identity::Identity` (the policy in `norn` reads it too).

use mimir::Fail;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use mimir::BoxFuture;

use urdr::graph::{ReadPool, WriterHandle};

use norn::deny::SharedDeny;
use norn::identity::{self, Identity};
use norn::store::CoordDb;

pub mod change;
pub mod code;
pub mod comment;
pub mod debug;
pub mod extensions;
pub mod facade;
mod fail;
pub mod gitfacts;
pub mod graph;
pub mod guard;
mod help;
pub mod huddle;
pub mod job;
pub mod jobs;
mod kept;
pub mod lanes;
pub mod manager;
pub mod memory;
pub mod pair;
pub mod plan;
pub mod procedure;
pub mod process;
pub mod queue;
pub mod read;
pub mod records;
pub mod report;
pub mod reports;
pub mod research;
pub mod settings;
pub mod surface;
pub mod table;
pub mod tracker;
pub mod tx;
pub mod ui;

pub use tracker::{ToolSets, tools_for};

use runstav::methods::settings::EditorAnswer;

/// The `hello` note of an identity that is its pid alone (`drgnx-coord-mcp--parent`'s fallback).
const PID_ALONE: &str = "the agent's start time could not be read: this identity is its pid alone, which another process may get later";

/// The tools' checks of the caller's [`Identity`]: each refusal is the tool's answer text.
trait Who {
    /// The check every call starts with (`drgnx-coord-mcp--guard` calls `--identity`): an identity that is the user
    /// ("user" in any case, spaces around it ignored) or not a plain id refuses every tool.
    fn check(&self) -> Result<(), Fail>;
    /// The caller's id for a write (`drgnx-coord-mcp--me`), checked; an error for a caller with no identity.
    fn me(&self) -> Result<&str, Fail>;
    /// `hello`'s note for an outside identity that is its pid alone, else `None`.
    fn note(&self) -> Option<&'static str>;
}

impl Who for Identity {
    fn check(&self) -> Result<(), Fail> {
        let Some(id) = self.id() else { return Ok(()) };
        if id.trim().eq_ignore_ascii_case("user") {
            return Err(Fail::refused(format!(
                "\"user\" is the user: no agent speaks as the user (the agent's id is {id})"
            )));
        }
        if !identity::plain_id(id) {
            return Err(Fail::refused(format!(
                "The agent's id is not a plain id (letters, digits and . _ : - only, at most 64): {id:?}"
            )));
        }
        if let Identity::Outside { kind, .. } = self
            && !identity::valid_kind(kind)
        {
            return Err(Fail::refused(format!(
                "An agent kind is a short lower-case name (claude, codex, zed…), not {kind:?}"
            )));
        }
        Ok(())
    }

    fn me(&self) -> Result<&str, Fail> {
        self.check()?;
        self.id().ok_or_else(|| Fail::refused("This server has no agent identity (it serves neither a drgnx session nor an outside agent that names its kind): it can only read"
                .to_string()))
    }

    fn note(&self) -> Option<&'static str> {
        match self {
            Identity::Outside { id, kind, .. } => id
                .strip_prefix(&format!("ext:{kind}:"))
                .filter(|tag| !tag.contains('-'))
                .map(|_| PID_ALONE),
            _ => None,
        }
    }
}

/// An error for an outside agent WHO calling TOOL (or naming a job's task, `task T`): the tool's answer text
/// ([`identity::outside_refusal`]).
fn not_outside(who: &Identity, tool: &str) -> Result<(), Fail> {
    match who {
        Identity::Outside { .. } => Err(Fail::needs_user(identity::outside_refusal(tool, who))),
        _ => Ok(()),
    }
}

/// A row of the hub's session table (`agents/list`).
pub type SessionRow = runstav::methods::agents::Snapshot;

/// What the tools need of the hub; Ratatoskr implements it (Task 9).
pub trait Hub: Send + Sync {
    /// The hub's sessions, read from its own table; `None` = the hub is not ready.
    fn sessions(&self) -> BoxFuture<'_, Option<Vec<SessionRow>>>;
    /// A coalesced `coord/notify`.
    fn notify(&self);

    /// The agents outside drgnx that run now, as their records name them (`work op=agents`). The default: none.
    fn outside_agents(&self) -> BoxFuture<'_, Vec<norn::write::agent_ids::Listed>> {
        Box::pin(async { Vec::new() })
    }

    /// The `settings/proposed` EVENT to the editor, and its `settings/confirm` waited for at most WAIT (none when
    /// WAIT is zero). The default (a hub with no editor link): no editor.
    fn propose(
        &self,
        _event: runstav::methods::settings::Proposed,
        _wait: std::time::Duration,
    ) -> BoxFuture<'_, EditorAnswer> {
        Box::pin(async { EditorAnswer::NoEditor })
    }

    /// Whether VALUE is a value the setting NAME decodes (a name that is not one of the hub's own settings is the
    /// editor's to judge). The default: yes. The refusal is the decoder's text.
    fn check_value(&self, _name: &str, _value: &serde_json::Value) -> Result<(), Fail> {
        Ok(())
    }

    /// `settings/explain` to the editor and its rows (`settings/explained`), waited for at most
    /// [`settings::EXPLAIN_WAIT`]; `None`: no editor, or no answer in time.
    fn explain(
        &self,
        _scope: runstav::methods::settings::SettingScope,
        _names: Option<Vec<String>>,
        _root: Option<String>,
    ) -> BoxFuture<'_, Option<Vec<serde_json::Value>>> {
        Box::pin(async { None })
    }

    /// The agent API of the UI: session SID's call of the UI command COMMAND with ARGS. The hub checks the matrix's
    /// `ui.read` or `ui.run` row for the session, sends the call to the editor the session is attached to and waits at
    /// most WAIT for its answer. The editor's result, or the reason it has none: a refusal, no editor attached, no
    /// answer in time. The default (a hub with no editor link): no editor.
    fn ui_call(
        &self,
        _sid: &str,
        _command: String,
        _args: serde_json::Value,
        _wait: std::time::Duration,
    ) -> BoxFuture<'_, Result<serde_json::Value, Fail>> {
        Box::pin(async { Err(Fail::retry(crate::ui::NO_EDITOR)) })
    }

    /// A view proposal (Task 14b): ID read (`accept` none) or decided; SESSION is the agent asking.  The answer is
    /// the tool's text.  A hub with no records: an error.
    fn proposal(
        &self,
        _id: String,
        _accept: Option<bool>,
        _session: Option<String>,
    ) -> BoxFuture<'_, Result<String, Fail>> {
        Box::pin(async { Err(Fail::refused("this hub has no records")) })
    }

    /// The hub's `exec/METHOD` (a job) called as the session SID: its result, or the refusal's text.  The default (no
    /// hub): no jobs.
    fn exec(
        &self,
        _sid: &str,
        _method: &'static str,
        _params: serde_json::Value,
    ) -> BoxFuture<'_, Result<serde_json::Value, Fail>> {
        Box::pin(async { Err(Fail::refused("jobs are the hub's: none here")) })
    }

    /// The matrix's verdict for the bound outside agent ACTOR (`ext:KIND:PID-HASH`) in ROLE doing ACTION, on a record it
    /// created itself when OWN_RECORD: `Ok` when allowed, else the refusal's text (an Ask names its card).  CHANGE is
    /// the call asked about: the user's yes to its card lets exactly that call through once.  ROLE is the one the
    /// guard read for this call ([`guard::role_checked`]), so the guard and the matrix see one role; the hub still
    /// refuses an actor whose binding is gone.  The default (no hub): refused.
    fn gate(
        &self,
        _actor: &str,
        _role: norn::matrix::Role,
        _action: norn::matrix::Action,
        _own_record: bool,
        _change: norn::grants::Change,
    ) -> BoxFuture<'_, Result<(), Fail>> {
        Box::pin(async { Err(Fail::refused("the matrix is the hub's: none here")) })
    }

    /// A manager tool OP (`agent_start`, …) called as the session SID with ARGS: the answer's text, or the refusal's.
    /// The hub checks the session is a manager, the matrix and the grants.  The default (no hub): no managers.
    fn manager(
        &self,
        _sid: &str,
        _op: &'static str,
        _args: serde_json::Value,
    ) -> BoxFuture<'_, Result<String, Fail>> {
        Box::pin(async { Err(Fail::refused("managers are the hub's: none here")) })
    }

    /// The session SID waited on a job that runs (refused): the hub counts it and cancels the turn at the limit.
    fn wait_refused(&self, _sid: &str) {}

    /// A paired chat SID's read of PATH (pair mode): the editor's text (unsaved edits included) or the disk's, or the
    /// refusal's text.  The default (no hub): none.
    fn pair_read(&self, _sid: &str, _path: String) -> BoxFuture<'_, Result<String, Fail>> {
        Box::pin(async { Err(Fail::refused("pair mode is the hub's: none here")) })
    }

    /// A paired chat SID's write W, through the editor that has the file open: the editor's verdict as text, or the
    /// refusal's.  The default (no hub): none.
    fn pair_write(&self, _sid: &str, _w: pair::PairWrite) -> BoxFuture<'_, Result<String, Fail>> {
        Box::pin(async { Err(Fail::refused("pair mode is the hub's: none here")) })
    }

    /// Session SID's reply in huddle HUDDLE: TEXT, its position, and the decision it PROPOSES, if any.  The answer is
    /// the tool's text, or the refusal's.  The default (no hub): no huddles.
    fn huddle_reply(
        &self,
        _sid: &str,
        _huddle: String,
        _text: String,
        _proposal: Option<String>,
    ) -> BoxFuture<'_, Result<String, Fail>> {
        Box::pin(async { Err(Fail::refused("huddles are the hub's: none here")) })
    }

    /// Session SID's answer TEXT in the thread of COMMENT, which the hub steered to it: the tool's text, or the
    /// refusal's.  The default (no hub): no comments.
    fn comment_reply(
        &self,
        _sid: &str,
        _comment: String,
        _text: String,
    ) -> BoxFuture<'_, Result<String, Fail>> {
        Box::pin(async { Err(Fail::refused("comments are the hub's: none here")) })
    }

    /// Session SID's debugger tool OP (`debug_read`, …; graphical debugging D4) with ARGS: the answer's text, or the
    /// refusal's.  The hub checks the matrix's `debug.*` rows for the session.  The default (no hub): no debugger.
    fn debug(
        &self,
        _sid: &str,
        _op: &'static str,
        _args: serde_json::Value,
    ) -> BoxFuture<'_, Result<String, Fail>> {
        Box::pin(async { Err(Fail::refused("the debugger is the hub's: none here")) })
    }

    /// The role of the hub's session SID (its matrix column), as its session record says now; `None` for an id the hub
    /// has no record of.  The default (no hub): none.
    fn session_role<'a>(&'a self, _sid: &'a str) -> BoxFuture<'a, Option<norn::matrix::Role>> {
        Box::pin(async { None })
    }

    /// The lines that a `code` read of FILE (absolute) adds: one for each memory that is about it. The default (no hub):
    /// none.
    fn read_memories(&self, _file: PathBuf) -> BoxFuture<'_, Vec<String>> {
        Box::pin(async { Vec::new() })
    }

    /// The question OP of the `code` tool (`search`, `symbols`, `outline`, …) with ARGS, about the project at ROOT, the
    /// folder the caller works in: the hub's index answers it. SESSION names the caller for its seen ledger (an outside
    /// agent's bridge identity, or `session:SID`); none: no ledger. The default (no hub): refused.
    fn code(
        &self,
        _root: PathBuf,
        _session: Option<String>,
        _op: String,
        _args: serde_json::Value,
    ) -> BoxFuture<'_, mimir::ToolResult> {
        Box::pin(async {
            mimir::ToolResult::Err(mimir::Fail::refused(
                "the code index is the hub's: none here",
            ))
        })
    }

    /// The schema of the arguments of the op OP of `code`, from the search tool that answers it, for `op=help`. The default
    /// (no hub): none.
    fn code_help(&self, _op: &str) -> Option<serde_json::Value> {
        None
    }

    /// The digest of what changed since the last look of the outside manager SID (Task 32: the hub cannot start an
    /// outside agent's turn, so its wake is its inbox, made when it reads it). `None`: SID is no outside manager, the
    /// setting `agents.outside-manager` is off, or nothing changed. The default (no hub): none.
    fn inbox_digest(&self, _sid: &str) -> BoxFuture<'_, Option<String>> {
        Box::pin(async { None })
    }

    /// The op OP of the workbench tool TOOL (`change`, `tx`) with ARGS, for the overlay of SESSION in the project at ROOT, the
    /// folder the caller works in: the text for the agent, or the refusal's. The default (no hub): refused.
    fn workbench(
        &self,
        _root: PathBuf,
        _session: Option<String>,
        _tool: String,
        _op: String,
        _args: serde_json::Value,
    ) -> BoxFuture<'_, mimir::ToolResult> {
        Box::pin(async {
            mimir::ToolResult::Err(mimir::Fail::refused(
                "the workbench is the hub's: none here",
            ))
        })
    }

    /// Whether only the manager writes the loop's records (`work.loop-records-need-manager`), read now. The default (no
    /// hub): no.
    fn loop_records_need_manager(&self) -> bool {
        false
    }

    /// Session SID escalated (`escalate`): the hub may open a huddle about a clash it is in.  The default: nothing.
    fn escalated(&self, _sid: &str) {}

    /// Session SID's call of the tool TOOL ended; its answer goes out once this returns.  The hub reads what the call
    /// wrote first (the ask it links to).  The default: nothing.
    fn after_tool(&self, _sid: &str, _tool: &str) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }

    /// Session SID calls the tool TOOL of the hub's server SERVER (`drgnx`) with ARGS, which the tool's schema
    /// accepted: the hub's `before-tool` hooks run first. `Ok` runs it with those arguments (ARGS, or a hook's
    /// change, which the caller checks against the schema again); `Err` refuses it with that text. The default: ARGS.
    fn before_tool<'a>(
        &'a self,
        _sid: &'a str,
        _server: &'static str,
        _tool: &'a str,
        args: serde_json::Value,
    ) -> BoxFuture<'a, Result<serde_json::Value, Fail>> {
        Box::pin(async move { Ok(args) })
    }

    /// The runtime settings the hub read itself (`settings.el`, the shipped defaults, the editor's overrides) as rows
    /// `{name, value, source}`: NAMES only, or all.
    fn known_settings(&self, _names: Option<&[String]>) -> Vec<serde_json::Value> {
        Vec::new()
    }

    /// The integration branches (`work.integration-branches`) of the project that FOLDER is in; an error when its settings
    /// cannot be read (the branches of no project never stand in for them). The default (a hub with no settings): the
    /// shipped ones.
    fn integration_branches(&self, _folder: PathBuf) -> BoxFuture<'_, Result<Vec<String>, Fail>> {
        Box::pin(async { Ok(vec!["main".to_owned(), "master".to_owned()]) })
    }

    /// What the Extensions catalog says of ID (`pkg:NAME`, `plugin:NAME`): its name and source; `None` for an id it
    /// does not hold.  The default (a hub with no catalog): none.
    fn extension_fact(&self, _id: &str) -> BoxFuture<'_, Option<extensions::ExtensionFact>> {
        Box::pin(async { None })
    }

    /// The runners' resource graph now (`graph_read`'s `runners:` scope): all of it, or the subgraph around the node
    /// AROUND, as `{nodes: [{id, kind}], edges: [{from, to, rel, note}]}`. The default (no runners): none.
    fn runners_graph(
        &self,
        _around: Option<String>,
    ) -> BoxFuture<'_, Result<serde_json::Value, Fail>> {
        Box::pin(async { Err(Fail::refused("the runners are the hub's: none here")) })
    }

    /// The overlap forecast (`graph_read op=overlap`) between the sides A and B (`plan:…`, `lane:…` or
    /// `branch:NAME`, a branch of REPO): the paths both touch now or will, as `{shared: [{path, a, b, verdict}]}`.  The
    /// default (no hub): none.
    fn overlap(
        &self,
        _a: String,
        _b: String,
        _repo: Option<String>,
    ) -> BoxFuture<'_, Result<serde_json::Value, Fail>> {
        Box::pin(async {
            Err(Fail::refused(
                "the overlap forecast is the hub's: none here",
            ))
        })
    }

    /// The resume brief of lane LANE (`lane_read`): its plan and wave, branch and worktree, last run, task and next
    /// step, waits, notes and owned paths.  The default (no hub): none.
    fn lane_brief(&self, _lane: String) -> BoxFuture<'_, Result<String, Fail>> {
        Box::pin(async { Err(Fail::refused("the lane brief is the hub's: none here")) })
    }

    /// The name of the project that the folder HOME stands for, as a recall reads it; none outside a repository. The
    /// default (no hub): none.
    fn project_scope(&self, _home: Option<PathBuf>) -> BoxFuture<'_, Result<Option<String>, Fail>> {
        Box::pin(async { Ok(None) })
    }

    /// The memory layer's reads that need Hrafn (`memory_recall`, `research_recall`, `memory_brief`), asked as OP with
    /// ARGS for the caller of CLASS working in HOME: the answer's text, or the refusal's. The default (no hub): none.
    fn memory_op(
        &self,
        _class: runstav::registry::Class,
        _op: &str,
        _args: serde_json::Value,
        _home: Option<PathBuf>,
    ) -> BoxFuture<'_, Result<String, Fail>> {
        Box::pin(async { Err(Fail::refused("recall is the hub's: none here")) })
    }

    /// A card a tool made or changed, as the `card` event the editors get (`{id, kind, title, state, data}`).  The
    /// default (no editors): nothing.
    fn card_event(&self, _event: serde_json::Value) {}

    /// Build the review package of TASK, which went into its review (`norn::write::package::build`): the head and the
    /// test edits since the red run come from git, which only the hub reads. The package's id, or none when the task's
    /// runs do not name a red tree, a head and a worktree. The default (no hub): none.
    fn review_package(&self, _task: String) -> BoxFuture<'_, Result<Option<String>, Fail>> {
        Box::pin(async { Ok(None) })
    }
}

/// The clock the tools read (`float-time`): seconds since the epoch.
pub type Clock = Arc<dyn Fn() -> f64 + Send + Sync>;

/// The tools' shared state: one per hub, shared by every connection (the report limit counts per identity across
/// them).
pub struct Coord {
    db: CoordDb,
    hub: Arc<dyn Hub>,
    rates: Mutex<guard::Rates>,
    clock: Clock,
    graph: Option<GraphStore>,
    /// The folders tool callers work in, resolved to projects (Task 14: [`tracker::caller_of`]).
    projects: Mutex<norn::project::ProjectCache>,
    /// The git facts of the folders callers work in, read from git at each call ([`gitfacts`]).
    git: Arc<gitfacts::GitFacts>,
    /// Where the hub's setting "only the user closes tasks" is asked, set once at start ([`Coord::with_closes`]); unset,
    /// only the user closes.
    closes: Option<norn::tracker::CloseSource>,
}

/// The graph store the schema-7 tools read and write through (the Urdr plan): set by the hub once its writer is
/// open ([`Coord::with_graph`]); `None` before (and in the p2–p3 tests).
#[derive(Clone)]
pub struct GraphStore {
    pub writer: WriterHandle,
    pub pool: ReadPool,
    pub deny: SharedDeny,
}

impl Coord {
    pub fn new(db: CoordDb, hub: Arc<dyn Hub>) -> Coord {
        let clock: Clock = Arc::new(|| {
            stund::wall()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0.0, |d| d.as_secs_f64())
        });
        Coord::with_clock(db, hub, clock)
    }

    /// A `Coord` whose time is CLOCK's (tests fix it, as the Lisp tests stub `drgnx-coord-mcp--now`).
    pub fn with_clock(db: CoordDb, hub: Arc<dyn Hub>, clock: Clock) -> Coord {
        Coord {
            db,
            hub,
            rates: Mutex::default(),
            clock,
            graph: None,
            projects: Mutex::default(),
            git: gitfacts::GitFacts::new(report::real_git()),
            closes: None,
        }
    }

    /// This `Coord` asking SOURCE whether only the user closes tasks.
    pub fn with_closes(mut self, source: norn::tracker::CloseSource) -> Coord {
        self.closes = Some(source);
        self
    }

    /// The close rule of the project at FOLDER (none: the user's own value), asked now. Never call it inside a write.
    pub async fn closes_in(&self, folder: Option<std::path::PathBuf>) -> norn::tracker::CloseRule {
        match &self.closes {
            Some(source) => norn::tracker::CloseRule::fixed(source(folder).await),
            None => norn::tracker::CloseRule::default(),
        }
    }

    /// The close rule for the project of task ID, asked now, before the write that takes it: the writer's transaction
    /// waits for no setting, project table or file.
    pub async fn closes_for_task(
        &self,
        id: &str,
    ) -> Result<norn::tracker::CloseRule, norn::store::CoordError> {
        if self.closes.is_none() {
            return Ok(norn::tracker::CloseRule::default());
        }
        let id = id.to_owned();
        let folder = self
            .db
            .read(move |c| {
                let project = urdr::graph::entity::by_id(c, &id)?.and_then(|e| e.project);
                Ok(norn::tracker::project_folder(c, project)?)
            })
            .await?;
        Ok(self.closes_in(folder).await)
    }

    /// This `Coord` reading git through RUN (tests hold it).
    pub fn with_git(mut self, run: gitfacts::GitRun) -> Coord {
        self.git = gitfacts::GitFacts::new(run);
        self
    }

    /// The git facts of folders.
    pub fn git(&self) -> &Arc<gitfacts::GitFacts> {
        &self.git
    }

    /// The folders resolved to projects so far.
    pub fn projects(&self) -> &Mutex<norn::project::ProjectCache> {
        &self.projects
    }

    /// This `Coord` with the graph store G.
    pub fn with_graph(mut self, g: GraphStore) -> Coord {
        self.graph = Some(g);
        self
    }

    /// The graph store, once the hub has opened it.
    pub fn graph(&self) -> Option<&GraphStore> {
        self.graph.as_ref()
    }

    /// The store the tools write through.
    pub fn db(&self) -> &CoordDb {
        &self.db
    }

    /// The hub: its sessions, and `notify` after every write (the Lisp `drgnx-coord-mcp--notify-hub`).
    pub fn hub(&self) -> &dyn Hub {
        &*self.hub
    }

    /// Now, as `float-time` gives it.
    pub fn now(&self) -> f64 {
        (self.clock)()
    }
}

/// A tool call's context.
pub type Ctx = (Arc<Coord>, Identity);

/// Every coordination tool.
pub fn tools() -> Vec<Box<dyn mimir::Tool<Ctx>>> {
    let mut all = report::tools();
    all.extend(job::tools());
    all.extend(read::tools());
    all.extend(tracker::tools());
    all.extend(graph::tools());
    all.extend(settings::tools());
    all.extend(code::tools());
    all.extend(change::tools());
    all.extend(tx::tools());
    all.extend(ui::tools());
    all
}

/// The agent core's tools every worker gets (agent system part 1): jobs (Task 15), the structured report and the
/// plan tools (Task 21), view proposals (Task 14b).  The job tools are in [`tools_for`] (Task 15); the others answer
/// "not yet" and are not served until their tasks fill them.
pub const CORE_TOOLS: [&str; 11] = [
    "job_start",
    "job_result",
    "job_log",
    "job_stop",
    "report_submit",
    "plan_read",
    "plan_write",
    "record_conflict_read",
    "record_conflict_resolve",
    "records_read",
    "records_write",
];

/// The tools the outside agent's bridge answers itself, in every tier, from the hub's control socket (`mimir::bridge::
/// Local`): they work while the hub is stalled, so the hub never serves them (`runstav::control` holds their rows).
pub const BRIDGE_TOOLS: &[&str] = &["hub"];

/// Every tool name a bound outside agent gets on top of [`tools`] at the process tier: the `process` rows of
/// [`table::TOOL_TABLE`] (the plans, the records, the queue, the lanes, the memory, the loop and the streams).
pub fn outside_tool_names() -> Vec<&'static str> {
    table::names_of(ToolTier::Process)
}

/// The manager's tools, served on a manager session's socket only (Task 25), each checked by the hub's matrix with
/// the manager's column.
pub const MANAGER_TOOLS: [&str; 9] = [
    "agent_start",
    "agent_message",
    "agent_pause",
    "agent_stop",
    "agent_move",
    "report_read",
    "transcript_slice",
    "trial_merge",
    "merge",
];

pub use runstav::methods::mcp::ToolTier;

/// The names of the tools a bridge of TIER serves a bound outside agent (an unbound one gets [`tools`] whatever the
/// tier): the rows of [`table::TOOL_TABLE`] whose tier is at most TIER, in table order. `Core` is [`tools`] (the reads,
/// the notes, the reports and the task tools), `Process` adds the plans, the records, the queue, the memory and the
/// process loop, `Full` adds the debugger and the record conflicts.
pub fn tools_for_tier(tier: ToolTier) -> Vec<String> {
    table::names_at(tier)
        .into_iter()
        .map(str::to_owned)
        .collect()
}

/// The tools a bound outside agent is served at TIER ([`tools_for_tier`]'s names, built).
pub fn outside_tools_for_tier(tier: ToolTier) -> Vec<Box<dyn mimir::Tool<Ctx>>> {
    let mut all = tools();
    all.extend(records::pick(tools_for_tier(tier)));
    all
}

/// The tools a bound outside agent is served at TIER, with the debugger's ([`OUTSIDE_DEBUG_TOOLS`]) only when DEBUG: its
/// folder's project has something to debug (the hub's `Sessions::debug_wanted`, the hub sessions' rule).
pub fn outside_tools_at(tier: ToolTier, debug: bool) -> Vec<Box<dyn mimir::Tool<Ctx>>> {
    let mut all = outside_tools_for_tier(tier);
    if !debug {
        all.retain(|t| !OUTSIDE_DEBUG_TOOLS.contains(&t.name()));
    }
    all
}

/// The debugger's six of the `full` rows: a `Full` bridge gets them only where there is something to debug, and the hub
/// adds them to a live bridge when its project begins to debug. This is the debug condition's list, not a tier.
pub const OUTSIDE_DEBUG_TOOLS: &[&str] = &[
    "debug_read",
    "debug_probe",
    "debug_fork",
    "debug_live",
    "debug_hypothesis",
    "debug_fix",
    "debug_start",
];

/// The tools only the `Full` tier adds to the process tools: the `full` rows of [`table::TOOL_TABLE`] (the debugger's
/// seven and the two record-conflict tools). They stay out of `Process` for the size of its list (`tools_schema.rs`).
pub fn outside_full_tools() -> Vec<&'static str> {
    table::names_of(ToolTier::Full)
}

/// The tools a hub session has and an outside agent has not, each for a reason of its own (the rows of
/// [`table::TOOL_TABLE`] with no tier), less a role's own tools (the manager's, a chat's pair tools).
pub fn hub_only_tools() -> Vec<&'static str> {
    let own: Vec<&str> = MANAGER_TOOLS
        .iter()
        .chain(pair::PAIR_TOOLS.iter())
        .copied()
        .collect();
    table::tierless()
        .into_iter()
        .filter(|n| !own.contains(n))
        .collect()
}

/// The tools a hub session of ROLE is served with SETS: today's list, the conflict tools, the area slices (work,
/// memory and process) and the role's own tools (a manager's, a chat's pair tools).
pub fn session_tools(sets: ToolSets, role: norn::matrix::Role) -> Vec<Box<dyn mimir::Tool<Ctx>>> {
    use norn::matrix::Role;
    let mut all = match role {
        // a manager's list does not follow its task or profile
        Role::Manager => tools_for(ToolSets {
            debug: sets.debug,
            ..ToolSets::default()
        }),
        Role::Worker | Role::Chat => tools_for(sets),
    };
    match role {
        Role::Manager => all.extend(manager_tools()),
        Role::Chat => all.extend(pair_tools()),
        Role::Worker => {}
    }
    all.extend(records::conflict_tools());
    all.extend(records::session_area_tools());
    all.extend(code::tools());
    all.extend(change::tools());
    all.extend(tx::tools());
    all
}

/// The tools of [`CORE_TOOLS`], in that order.
pub fn core_tools() -> Vec<Box<dyn mimir::Tool<Ctx>>> {
    let mut all = jobs::tools();
    all.extend(reports::tools());
    all.extend(plan::tools());
    all.extend(records::tools());
    all
}

/// The tools of [`MANAGER_TOOLS`], in that order.
pub fn manager_tools() -> Vec<Box<dyn mimir::Tool<Ctx>>> {
    manager::tools()
}

/// The tools of [`pair::PAIR_TOOLS`], in that order: a chat in a project's (pair mode).
pub fn pair_tools() -> Vec<Box<dyn mimir::Tool<Ctx>>> {
    pair::tools()
}

#[cfg(test)]
mod core_tests {
    use super::*;
    use mimir::{Tool, ToolResult};

    #[test]
    fn only_unbound_outside_agents_are_refused_the_task_tools() {
        let out = Identity::outside("zed", 9, Some(1.0), None).unwrap();
        assert_eq!(
            not_outside(&out, "claim_task").unwrap_err().message,
            "claim_task needs the user's binding for zed agents in this folder (drgnx outside bind --kind zed --root DIR --role worker); until then report with work op=report_edit and work op=note"
        );
        assert_eq!(not_outside(&session("s-1"), "claim_task"), Ok(()));
        assert_eq!(not_outside(&Identity::None, "claim_task"), Ok(()));
    }

    fn session(agent: &str) -> Identity {
        Identity::Session {
            agent: agent.into(),
            sid: "s1".into(),
            profile: None,
            job: Some("j".into()),
            task: Some("j#1".into()),
            home: PathBuf::from("/w"),
        }
    }

    #[test]
    fn the_user_is_never_an_identity() {
        for id in ["user", "User", " USER ", "uSeR"] {
            let e = session(id).me().unwrap_err();
            assert!(e.message.starts_with("\"user\" is the user"), "{id}: {e}");
        }
        assert!(session("a]b").check().is_err());
        assert_eq!(session("s-1").me(), Ok("s-1"));
        assert!(
            Identity::None
                .me()
                .unwrap_err()
                .message
                .contains("no agent identity")
        );
        assert_eq!(Identity::None.check(), Ok(()));
    }

    #[test]
    fn only_an_identity_of_its_pid_alone_has_a_hello_note() {
        let who = Identity::outside("codex", 4242, Some(1_700_000_000.4), None).unwrap();
        assert_eq!(who.note(), None);
        let alone = Identity::outside("codex", 7, None, None).unwrap();
        assert_eq!(alone.note(), Some(PID_ALONE));
        assert_eq!(session("s-1").note(), None);
    }

    #[test]
    fn the_core_and_manager_tools_are_their_lists_and_new_names() {
        let names =
            |v: Vec<Box<dyn Tool<Ctx>>>| v.iter().map(|t| t.name().to_owned()).collect::<Vec<_>>();
        assert_eq!(names(core_tools()), CORE_TOOLS);
        assert_eq!(names(manager_tools()), MANAGER_TOOLS);
        let served = names(tools());
        for n in CORE_TOOLS.iter().chain(&MANAGER_TOOLS) {
            assert!(!served.iter().any(|s| s == n), "{n} is already a tool");
        }
        for t in core_tools().iter().chain(&manager_tools()) {
            assert!(t.input_schema().is_object(), "{}", t.name());
        }
    }

    /// A tool of the process area, and one of the plan and record area, are not in the core tier.
    #[test]
    fn the_core_tier_lists_only_core_tools() {
        let mut core = tools_for_tier(ToolTier::Core);
        let mut today: Vec<String> = tools().iter().map(|t| t.name().to_owned()).collect();
        core.sort();
        today.sort();
        assert_eq!(core, today);
        for n in outside_tool_names() {
            assert!(!core.iter().any(|c| c == n), "{n} is not a core tool");
        }
    }

    /// The bridge's two tools are the control plane's rows, are in the guide's tier text, and are no tool the hub serves
    /// at any tier (the bridge adds them to every tier's list).
    #[test]
    fn the_bridge_tools_are_in_every_tier() {
        assert_eq!(BRIDGE_TOOLS, ["hub"]);
        let ops: Vec<&str> = runstav::control::tool_names()
            .iter()
            .map(|n| n.trim_start_matches("hub_"))
            .collect();
        assert_eq!(
            ops,
            ["stacks", "status"],
            "the ops of `hub` are the control rows"
        );
        let guide = include_str!("../../../../docs/guide/outside-agents.md");
        for tier in [ToolTier::Core, ToolTier::Process, ToolTier::Full] {
            let served = tools_for_tier(tier);
            for n in BRIDGE_TOOLS {
                assert!(!served.iter().any(|s| s == n), "{n} is served at {tier:?}");
            }
        }
        for n in BRIDGE_TOOLS {
            assert!(
                guide.contains(n),
                "docs/guide/outside-agents.md does not name {n}"
            );
        }
    }

    #[test]
    fn a_process_tool_is_absent_from_core_and_present_in_process() {
        let (core, process, full) = (
            tools_for_tier(ToolTier::Core),
            tools_for_tier(ToolTier::Process),
            tools_for_tier(ToolTier::Full),
        );
        for n in [
            "work_next",
            "dispatch",
            "impl_report",
            "review_finding_add",
            "review_done",
            "ruling_add",
        ] {
            assert!(!core.iter().any(|c| c == n), "{n} is in core");
            assert!(process.iter().any(|c| c == n), "{n} is not in process");
            assert!(full.iter().any(|c| c == n), "{n} is not in full");
        }
        // each tier holds the one under it
        assert!(core.iter().all(|c| process.contains(c)));
        assert!(process.iter().all(|c| full.contains(c)));
        assert_ne!(core.len(), process.len());
    }

    /// The debugger's six tools and the two record-conflict tools are the `Full` tier's: not in `Core`, not in `Process`.
    #[test]
    fn the_full_tier_adds_the_debug_and_conflict_tools_and_no_lower_tier_has_them() {
        let named = [
            "debug_read",
            "debug_probe",
            "debug_fork",
            "debug_live",
            "debug_hypothesis",
            "debug_fix",
            "debug_start",
            "record_conflict_read",
            "record_conflict_resolve",
        ];
        let (core, process, full) = (
            tools_for_tier(ToolTier::Core),
            tools_for_tier(ToolTier::Process),
            tools_for_tier(ToolTier::Full),
        );
        for n in named {
            assert!(!core.iter().any(|c| c == n), "{n} is in core");
            assert!(!process.iter().any(|c| c == n), "{n} is in process");
            assert!(full.iter().any(|c| c == n), "{n} is not in full");
        }
        assert_eq!(outside_full_tools(), named);
        // the built tools are the named ones, in the full tier only
        let built = |t| {
            outside_tools_for_tier(t)
                .iter()
                .map(|x| x.name().to_owned())
                .collect::<Vec<_>>()
        };
        for n in named {
            assert!(
                built(ToolTier::Full).iter().any(|b| b == n),
                "{n} not built"
            );
            assert!(
                !built(ToolTier::Process).iter().any(|b| b == n),
                "{n} built at process"
            );
        }
    }

    /// The debugger's six are the `Full` tier's only where there is something to debug (the user, 2026-12-05: option
    /// (c), the hub sessions' rule): `Full` without the condition keeps the conflict tools and has no debug tool; a lower
    /// tier never has one, whatever the condition.
    #[test]
    fn the_full_tier_has_the_debug_tools_only_under_the_debug_condition() {
        let names = |tier, debug| {
            outside_tools_at(tier, debug)
                .iter()
                .map(|t| t.name().to_owned())
                .collect::<Vec<_>>()
        };
        let (bare, debugging) = (names(ToolTier::Full, false), names(ToolTier::Full, true));
        for n in OUTSIDE_DEBUG_TOOLS {
            assert!(!bare.iter().any(|b| b == n), "{n} without the condition");
            assert!(
                debugging.iter().any(|b| b == n),
                "{n} not under the condition"
            );
            for t in [ToolTier::Core, ToolTier::Process] {
                assert!(!names(t, true).iter().any(|b| b == n), "{n} below full");
            }
        }
        for n in ["record_conflict_read", "record_conflict_resolve"] {
            assert!(bare.iter().any(|b| b == n), "{n} needs no condition");
        }
        assert_eq!(debugging.len(), bare.len() + OUTSIDE_DEBUG_TOOLS.len());
    }

    /// For every role, a hub session's list is an outside agent's `Full` list plus the hub-only tools (and the role's
    /// own: a manager's, a chat's pair tools), and an outside agent has no tool a session lacks.
    #[test]
    fn a_session_list_is_the_outside_full_list_plus_the_hub_only_tools() {
        use norn::matrix::Role;
        let names = |v: Vec<Box<dyn Tool<Ctx>>>| {
            let mut n: Vec<String> = v.iter().map(|t| t.name().to_owned()).collect();
            n.sort();
            n
        };
        let mut outside = tools_for_tier(ToolTier::Full);
        outside.sort();
        for (role, own) in [
            (Role::Worker, Vec::<Box<dyn Tool<Ctx>>>::new()),
            (Role::Manager, manager_tools()),
            (Role::Chat, pair_tools()),
        ] {
            let sets = ToolSets {
                tracker: true,
                debug: true,
            };
            let session = names(session_tools(sets, role));
            let mut dup = session.clone();
            dup.dedup();
            assert_eq!(dup, session, "{role:?}: a tool is listed twice");
            for n in &outside {
                assert!(
                    session.contains(n),
                    "{role:?}: outside has {n}, a session lacks it"
                );
            }
            let mut want: Vec<String> = hub_only_tools().iter().map(|n| (*n).to_owned()).collect();
            want.extend(names(own));
            want.extend(outside.iter().cloned());
            want.sort();
            assert_eq!(session, want, "{role:?}");
        }
        // the hub-only list is read from the table (its rows with no tier, less a role's own)
        assert_eq!(
            hub_only_tools(),
            [
                "job_start",
                "job_result",
                "job_log",
                "job_stop",
                "report_submit",
                "procedure_get",
                "extensions_suggest",
                "huddle_reply",
                "comment_reply",
            ]
        );
    }

    struct NoHub;
    impl Hub for NoHub {
        fn sessions(&self) -> BoxFuture<'_, Option<Vec<SessionRow>>> {
            Box::pin(async { None })
        }
        fn notify(&self) {}
    }

    #[test]
    fn a_manager_tool_without_a_hub_is_refused() {
        saman::block_on_current(async {
            let dir = tempfile::tempdir().unwrap();
            let coord = Arc::new(Coord::new(
                norn::scope::testkit::coord_at(dir.path().join("work.db")).await,
                Arc::new(NoHub),
            ));
            let who = Identity::Session {
                agent: "a".into(),
                sid: "s".into(),
                profile: None,
                job: None,
                task: None,
                home: dir.path().to_path_buf(),
            };
            let all = manager_tools();
            let stop = all.iter().find(|t| t.name() == "agent_stop").unwrap();
            let args = serde_json::json!({"id": "s1"});
            stop.check(&args).unwrap();
            match stop.call(&(coord, who), args).await {
                // with no hub, no session's role is known: the guard takes it as a worker's (Doc A F1)
                ToolResult::Err(text) => {
                    assert!(text.message.contains(guard::MANAGERS_ONLY), "{text}")
                }
                _ => panic!("a hub-less tool answered"),
            }
        })
    }
}
