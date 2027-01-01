//! One session: started on a profile with its lock and sandbox, its permissions answered by the user (or the matrix),
//! its snapshot and entries in records-2 shapes (`runstav::methods::agents::{Snapshot, Entry}`) so the mirror and
//! the cockpit read them unchanged (Task 8a); prompts that queue or steer, never cancel, redacted transcripts and the
//! step stream (Task 8b); `agents/move` (Task 26).
//!
//! The hub is the session's ACP client ([`hermod`]): one reader task per session turns the agent's updates into
//! entries, holds its permission requests until the user answers (`agents/permission`), and serves
//! `fs/read_text_file` and `fs/write_text_file` inside the session's directory only (a brainstorm may write only its
//! design document).  Changes reach the editors as `agent` and `agent-entries` events, at most one pair per
//! session per 50 ms (the cell's publish, armed by the first change of a burst).

mod background;
#[cfg(test)]
mod background_tests;
#[cfg_attr(
    not(test),
    allow(
        dead_code,
        reason = "the Agents side and the conversation tab read these"
    )
)]
pub mod blocks;
#[cfg(test)]
mod cell_tests;
pub mod life;
#[cfg(test)]
mod life_order_tests;
#[cfg(test)]
mod life_tests;
pub mod panel;
pub mod store;
#[cfg(test)]
mod store_tests;
pub mod turn_core;

mod cleanup;
mod entries;
mod files;
mod hub_call;
mod own_memory;
mod permission;
mod resume;
mod ruled;
mod spawn;
mod steps;
pub(crate) mod talk;
pub mod tool;
mod turn;

pub use cleanup::Going;
mod cell;
pub use cell::{SessionCell, Woke};
pub use files::*;
pub use permission::*;
pub use resume::*;
pub use spawn::*;
pub use steps::*;
pub use talk::{talk_block, talk_close, talk_focus, talk_open, talk_page};

use super::launch;
use super::lock as plock;
use super::queue::{Origin, Queued};
use super::rewind::RestoreLevel;
use super::transcript;
use super::wheel;
use crate::dispatch::Caller;
use crate::host::Host;
use crate::matrix_gate::{ActionCtx, Gate, MatrixGate};
use crate::settings::AgentProfile;
use crate::settings::profiles::Mode as ProfileMode;
use hermod::schema::v1::{ReadTextFileResponse, RequestPermissionResponse, WriteTextFileResponse};
use hermod::{Conn, ConnOpts, Event, Incoming, SessionId};
use life::WheelHold;
use norn::matrix::{Action, Who};
use runstav::methods::Empty;
use runstav::methods::agent_rows::{AnsweredBy, AnsweredWhat, RefusalData};
use runstav::methods::agents::{
    AgentOp, AgentWheel, ById, DoParams, Entry, EntryType, Mode, MoveParams, Permission,
    PermissionParams, RpcId, SendIntent, SendParams, SessionStatus, Snapshot, StartParams, Started,
    StopParams, Transcript, Usage, Via, WheelSaved, WheelState,
};
use runstav::methods::hub::{EnvVar, refused_env_name};
use runstav::methods::matrix::{Role, Unit};
use runstav::methods::timeline::{AgentStep, Step, StepClass};
use runstav::registry::Class;
use runstav::types::RequestId;
use runstav::wire::{Error, ErrorCode};
use serde_json::{Map, Value, json};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use stjorn::cleared::Out;
use tool::ToolState;
use turn_core::{HoldSource, KillWhy, QueueEdit, TurnCore, TurnEffect, TurnEvent};
use urdr::graph::entity::Home;

/// Events about one session come at most this often.
const EMIT_EVERY: Duration = Duration::from_millis(50);
/// SIGTERM, then SIGKILL after this.
const STOP_GRACE: Duration = Duration::from_secs(3);
/// A Stop that the agent has not answered by then ends its process.
const STOP_ANSWER: Duration = Duration::from_secs(2);
/// A turn whose snapshot is not taken by then goes on without it: the turn has no checkpoint.
pub const SNAPSHOT_WITHIN: Duration = Duration::from_secs(60);
/// A turn whose transcript and row are not on the disk by then ends, and its prompt waits in the queue.
pub const DISK_WITHIN: Duration = Duration::from_secs(30);
// a session's network, its budget scope and a new id: in `stjorn::runner` (the plan runner and the hook points read
// them too)
pub use stjorn::runner::{SESSION_NET, new_sid, scope_of};
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    saman::lock(m)
}

fn now() -> f64 {
    crate::clock::wall_secs()
}

/// The hub's clock in milliseconds (a background item's start).
pub(crate) fn now_ms() -> u64 {
    (now() * 1000.0) as u64
}

pub use stofn::errors::refuse;

pub fn no_session(id: &str) -> Error {
    invalid("id", format!("no session {id}"))
}

pub use stofn::errors::{internal, invalid_at as invalid};

/// A permission request the agent waits on.
struct Pending {
    request: u64,
    /// The request as a grant reads it, its raw input included (the public copy has none).
    asked: crate::grants::Step,
    /// The matrix card the request waits on: its id is the request's (the user answers the card).
    card: Option<i64>,
    public: Permission,
    options: Vec<(String, String)>,
    resp: hermod::Responder<RequestPermissionResponse>,
    /// A card that pairs the chat: a yes turns pair mode on and the request itself is refused (the change is made
    /// again through the pair door).
    pair: bool,
    /// It offers no "Allow in this chat", and an answer records no grant.
    once: bool,
    /// The write of the hub's own tool that it asks for: a yes lets exactly this one through the pair door.
    pass: Option<verk::pair::PairWrite>,
    /// What the card says besides the request.
    note: Option<&'static str>,
    /// What the rules of the project are asked again when the user adds one; none for a card that pairs the chat.
    question: Option<Box<ruled::Question>>,
    /// The rules that answered it.
    rules: Vec<String>,
    /// What the card does not show of the input ([`hub_call::unshown`]).
    unshown: NotShown,
}

impl Pending {
    /// Whether the user's answer to ID is for this request: the card's id, or `r<n>` for one without a card.
    fn is(&self, id: &RequestId) -> bool {
        self.public.id.as_ref().is_some_and(|p| same_request(p, id))
    }

    /// What the answer ANSWER says to the request (none: cancelled).
    fn what(&self, answer: Option<&str>) -> AnsweredWhat {
        let kind = answer.and_then(|a| {
            self.options
                .iter()
                .find(|(id, _)| id == a)
                .map(|(_, k)| k.as_str())
        });
        match kind {
            Some("allow_always") => AnsweredWhat::AllowedAlways,
            Some(k) if k.starts_with("allow") => AnsweredWhat::AllowedOnce,
            _ => AnsweredWhat::Denied,
        }
    }

    /// The option to answer with: CHOSEN when it was offered and is of the verdict's kind, else the first allowing
    /// (ALLOW) or rejecting one.
    fn option(&self, allow: bool, chosen: Option<&str>) -> Option<String> {
        // a pairing card never lets its request through: the change is made again through the pair door
        let allow = allow && !self.pair;
        let kind = if allow { "allow" } else { "reject" };
        chosen
            .filter(|o| {
                self.options
                    .iter()
                    .any(|(id, k)| id == o && k.starts_with(kind))
            })
            .map(str::to_owned)
            .or_else(|| {
                if allow {
                    pick_allow(&self.options)
                } else {
                    pick_reject(&self.options)
                }
            })
    }
}

/// Whether ID, as an answer names a request, is the request the editors know as PUBLIC.
fn same_request(public: &RpcId, id: &RequestId) -> bool {
    match (public, id) {
        (RpcId::Int(c), RequestId::Num(n)) => i64::try_from(*n) == Ok(*c),
        (RpcId::Int(c), RequestId::Str(s)) => c.to_string() == *s,
        (RpcId::Str(p), RequestId::Str(s)) => p == s,
        (RpcId::Str(_), RequestId::Num(_)) => false,
    }
}

/// How many answered requests a session remembers, for the answer that comes second.
const ANSWERED_KEPT: usize = 64;

/// What a process knows for its row in the Agents panel.
pub(crate) struct RowFacts {
    pub turn: u64,
    pub working: bool,
    /// The running step's title and the files it names.
    pub doing: Option<(String, Vec<String>)>,
    pub requests: Vec<RequestFacts>,
    pub files: u32,
}

/// A question that waits, as the agent sent it (with no raw input).
pub(crate) struct RequestFacts {
    pub id: RpcId,
    pub title: String,
    pub kind: Option<String>,
    pub paths: Vec<String>,
    pub options: Vec<Value>,
    /// The change that it asks for, line by line.
    pub change: Vec<String>,
    pub note: Option<String>,
    pub unshown: NotShown,
}

/// What a card does not show of the input of a request, secrets masked.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct NotShown {
    /// The values that a click on the card shows, each as `name: value`.
    pub values: Vec<String>,
    /// The request asks to run outside its sandbox: what the card says of that at once, besides its own words.
    pub outside_sandbox: Option<Vec<String>>,
}

/// The files a tool call's `locations` name.
fn locations(call: &Map<String, Value>) -> Vec<String> {
    call.get("locations")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|l| l.get("path").and_then(Value::as_str).map(str::to_owned))
        .collect()
}

/// An agent message's Markdown blocks, and what the editors have not been told of them yet.
struct MdMessage {
    entry: usize,
    stream: super::markdown::Stream,
    /// The editors have the whole `blocks` of the message (else the next event carries them, not a patch).
    sent: bool,
    patch: std::collections::BTreeMap<usize, super::markdown::Block>,
}

struct State {
    /// The turn, the queue, the Stop and the permission requests' choices (`turn_core.rs`): the session's one core, owned
    /// by its cell and shared with each process's state (read it with [`State::core`]).
    core: Arc<Mutex<TurnCore>>,
    /// The settings the transition reads, as they were at the last event the shell applied.
    policy: life::Policy,
    /// The launch this object's process (and `core`) is: set once, when it lands on the row.
    epoch: u64,
    seq: u64,
    entries: Vec<Entry>,
    /// Tool call id → index in `entries`.
    tools: HashMap<String, usize>,
    /// Tool call id → the provider's tool name and its parent tool call (`_meta.claudeCode`), kept beside the
    /// entries, whose wire shape stays as it was.
    tool_meta: HashMap<String, ToolMeta>,
    /// The start of the names of the hub's own tools and the project's folder, where [`hub_call`] reads them.
    own: Option<(&'static str, PathBuf)>,
    /// The entry the next text chunk of that kind extends.
    open: Option<(EntryType, usize)>,
    /// Entries changed since the last event.
    dirty: BTreeSet<usize>,
    /// Entries the transcript file holds that changed since (a tool call that ended later, a refusal, a replaced
    /// message): appended again at the next flush, the later line for an index replacing the earlier one.
    revised: BTreeSet<usize>,
    /// The agent message still streaming, as Markdown blocks.
    md: Option<MdMessage>,
    permissions: Vec<Pending>,
    /// The conversation's fold, while a view holds it.
    talk: Option<Box<talk::Live>>,
    /// The requests answered or ended, the newest last: who answered each and how.
    answered: VecDeque<(RpcId, AnsweredBy, AnsweredWhat)>,
    usage: Option<Usage>,
    commands: Vec<Value>,
    /// What the agent's `session_info_update`s said: `title`, `updatedAt` and `_meta`, each as its latest update left it
    /// (a `null` title took the title away).  The snapshot's `info`.
    info: Map<String, Value>,
    /// A tool call completed or failed in the last update: the reader tells the core.
    tool_ended: bool,
    /// Entries before this index are in the transcript file.
    flushed: usize,
    /// The user entry of a turn whose prompt has not reached the agent: it and what follows stay out of the
    /// transcript file until it does (the hub's end puts such a turn back in the queue and drops its entries).
    unsent_at: Option<usize>,
    /// The step running, and the steps closed since the last drain.
    cur: Option<OpenStep>,
    stash: Option<OpenStep>,
    /// The step running is one a wait just gave back: nothing has run in it since.
    given_back: bool,
    closed: Vec<ClosedStep>,
    /// The tree taken before the running turn's prompt went: the next step that closes (the turn's first) carries it.
    before: Option<String>,
    /// [`ClosedStep::mark`] of the running turn, not yet carried by its first step.
    before_mark: Option<i64>,
    /// The checkpoints of the edit steps closed since the agent's last served write, which their step's writer may
    /// not have taken yet: the next write takes them first ([`crate::timeline::Snap::before_write`]).
    edits: Vec<crate::timeline::EditCell>,
    /// The message id last seen in an update: the anchor of the steps that have none of their own (tool calls).
    last_mid: Option<String>,
    /// How many message ids the hub made for messages whose provider sent none ([`State::own_mid`]).
    minted: u64,
    /// When the agent last sent an update (or its turn began): what the supervisor's `silent` rule reads.
    last_update: f64,
    /// Tool calls started this turn, by title and command, and the most any one was repeated.
    cmd_counts: HashMap<String, u32>,
    /// The commands the hub's advice denied this turn: they count toward no `repeat`, retried or not (design §7).
    advised: HashSet<String>,
    max_repeat: u32,
    /// Tokens the finished turns used.
    tokens: u64,
    /// What the budget booked from the agent's cost readings since the last turn ended.
    turn_cost: f64,
    /// Turns started by this hub process (the snapshot's `turns`).
    turns: u64,
    /// The steps begun so far (each step's key).
    steps_begun: i64,
    /// Tool steps of a conclusion's drgnx tool begun since the reader last looked: (key, tool name).
    mcp_begun: Vec<(i64, String)>,
    /// What the updates since the reader last looked tell the presence model, by tool call.
    live_out: Vec<(String, LiveOut)>,
    /// The tool entry the last update changed, for the follow feed ([`crate::follow`]).
    follow_tool: Option<usize>,
    /// The plan's `in_progress` entry, the follow feed's line when the agent sends plans.
    plan_now: Option<String>,
    /// The conclusions this turn recorded, with their steps: an agent write's reason ([`Session::write_cause`]).
    concluded: crate::work::conclusions::TurnConclusions,
    /// ACP v2's background work, as the agent reports it (none for a v1 agent) and what the hub knows of its items.
    bg: background::Background,
    known: background::Known,
    /// The turns the agent started by itself after an item ended.
    causes: background::Causes,
}

/// What a tool call's update tells the presence model's live feed ([`crate::work::presence`]): taken under the state's
/// lock, applied after it.
#[derive(Clone, Debug)]
enum LiveOut {
    /// It runs: its detail as it stands now (the path as the agent gave it), its status, and its content's `diff` items
    /// (path, oldText, newText): an edit's lines, and its `pending` while it has not landed.
    At {
        detail: Box<norn::write::work::StepDetail>,
        status: crate::work::presence::CallStatus,
        diffs: Diffs,
    },
    /// It failed, or it ended with no step of its own open: its live entry goes.
    Gone,
}

/// A tool call's `diff` content items: (path, oldText, newText).
type Diffs = Vec<(String, Option<String>, String)>;

/// The `repeat` rule's key of a tool call: its title and its input, as the agent sent them.
fn cmd_key(title: Option<&str>, raw_input: Option<&Value>) -> String {
    format!(
        "{}\n{}",
        title.unwrap_or(""),
        raw_input.map(Value::to_string).unwrap_or_default()
    )
}

/// A tool call entry's state as the presence model reads it ([`ToolState::of`]): an orphaned call has failed.
fn call_status(rest: &Map<String, Value>) -> crate::work::presence::CallStatus {
    use crate::work::presence::CallStatus;
    match ToolState::of(rest) {
        ToolState::Running => CallStatus::InProgress,
        ToolState::Completed => CallStatus::Completed,
        ToolState::Failed | ToolState::Orphaned => CallStatus::Failed,
        ToolState::Pending | ToolState::Paused | ToolState::Cancelled => CallStatus::Pending,
    }
}

/// The core's answer to a wheel step, from what [`State::life_step`] returned (none: the step was refused).
fn wheel_answer(stepped: &Stepped) -> Option<life::WheelAnswer> {
    stepped.life.iter().find_map(|e| match e {
        life::Effect::Wheel(a) => Some(a.clone()),
        _ => None,
    })
}

/// CARDS leave the open cards (and so the needs-you lists): every request that waited on them was answered cancelled.
/// A card the user settled first stays settled.
async fn withdraw_cards(writer: &crate::coord::Writer, sid: &str, cards: Vec<i64>) {
    if cards.is_empty() {
        return;
    }
    let hub = Caller {
        class: Class::Service,
        sid: None,
        job: None,
        conn_id: 0,
    };
    let at = now();
    let r = writer
        .write(&hub, "cards/withdraw", move |tx| {
            for card in &cards {
                norn::write::cards::card_withdraw(tx, *card, at)?;
            }
            Ok(())
        })
        .await;
    if let Err(e) = r {
        tracing::warn!(session = sid, "matrix cards not withdrawn: {e:?}");
    }
}

/// What a turn core step decided, with the permission requests it took out of the snapshot.
#[derive(Default)]
struct Stepped {
    fx: Vec<TurnEffect>,
    /// To answer with the user's choice.
    answered: Vec<Pending>,
    /// To answer cancelled.
    cancelled: Vec<Pending>,
    /// The turn the take stopped ended: the wheel is held now.
    held: bool,
    /// What the transition asks of the shell beyond the core's: timers here; a launch, an install, a close for the
    /// caller of [`Session::apply`].
    life: Vec<life::Effect>,
}

/// A step that has begun.
#[derive(Clone, Debug)]
pub struct OpenStep {
    pub class: StepClass,
    pub start: f64,
    pub tool: Option<String>,
    pub tool_kind: Option<String>,
    pub tool_id: Option<String>,
    pub message_id: Option<String>,
    /// Its place among the steps the session began (a step a wait cut in two keeps it).
    pub key: i64,
    /// A call of a drgnx tool that records a conclusion ([`crate::work::conclusions`]).
    pub mcp: bool,
    /// The `Task` tool call of the subagent that made it ([`crate::work::subagents`]).
    pub parent_tool: Option<String>,
}

impl OpenStep {
    /// A tool call that changes files: its step gets a checkpoint.
    fn is_edit(&self) -> bool {
        self.class == StepClass::Tool
            && matches!(self.tool_kind.as_deref(), Some("edit" | "delete" | "move"))
    }

    /// A tool call that may have written files (any kind but read, search, fetch, think): its edits are claimed.
    fn may_write(&self) -> bool {
        self.class == StepClass::Tool
            && !matches!(
                self.tool_kind.as_deref(),
                Some("read" | "search" | "fetch" | "think" | "switch_mode")
            )
    }
}

/// A step that ended, waiting to be written to the `step` table and announced.
#[derive(Clone, Debug)]
pub struct ClosedStep {
    pub open: OpenStep,
    pub end: f64,
    /// Set on a turn's last step.
    pub turn_id: Option<String>,
    pub tokens_in: i64,
    pub tokens_out: i64,
    pub cache_read: i64,
    pub cache_write: i64,
    pub cost: Option<f64>,
    /// What a tool step read, searched or fetched, taken as the step closed (its `rawInput` is final then).
    pub detail: Option<norn::write::work::StepDetail>,
    /// A shell step's command, taken then too: the files it names are its presence ([`crate::work::presence`]).
    pub command: Option<String>,
    /// The session's context size in tokens when the step closed: kept on a turn's last step and on a job wait.
    pub context: Option<i64>,
    /// On a turn's first step: the tree the worktree held before the prompt went to the agent, its checkpoint.
    pub before: Option<String>,
    /// On a turn's first step: the history's place before that tree was taken ([`TreeHistory::mark`]), for the trees
    /// of this turn's steps.
    ///
    /// [`TreeHistory::mark`]: crate::history::TreeHistory::mark
    pub mark: Option<i64>,
    /// A tool step's call had ended when the step closed (completed or failed); none: the step was cut (a wait, the
    /// next call) while the call runs on, and its live presence entry still stands for it.
    pub call_end: Option<crate::work::presence::CallStatus>,
    /// A tool step's `diff` content items: where an edit's lines are found when the step is written.
    pub diffs: Diffs,
    /// The diffs the call reported before `diffs`: an adapter can give the exact old and new text first and lines made
    /// for the eye at the end.
    pub earlier: Vec<Diffs>,
    /// On an edit step: its checkpoint, taken by the writer or before the agent's next write, whichever is first.
    pub cell: Option<crate::timeline::EditCell>,
}

/// What a provider says of a tool call beyond ACP's fields: Claude's `_meta.claudeCode`.
#[derive(Clone, Debug, Default)]
struct ToolMeta {
    name: Option<String>,
    parent: Option<String>,
    /// The diffs that later ones replaced.
    earlier: Vec<Diffs>,
}

/// What a turn used (the last step carries it).
#[derive(Clone, Debug, Default)]
struct TurnUse {
    turn_id: Option<String>,
    tokens_in: i64,
    tokens_out: i64,
    cache_read: i64,
    cache_write: i64,
    cost: Option<f64>,
}

/// The jobs session SID started that wait or run, by id, as JOBS reads them from the job store: the one derivation of
/// what a session waits on (a session keeps no list of its own).
pub(crate) fn running_ids(jobs: &dyn stjorn::host::Jobs, sid: &str) -> Vec<String> {
    jobs.running(sid).into_iter().map(|j| j.id).collect()
}

/// A session the hub holds.
pub struct Session {
    pub id: String,
    pub started: f64,
    name: String,
    pub(crate) profile: String,
    cwd: PathBuf,
    task: Option<String>,
    job: Option<String>,
    parent: Option<String>,
    about: Option<String>,
    document: Option<PathBuf>,
    via: Via,
    mode: Option<Mode>,
    provider: Option<String>,
    enforced: bool,
    /// The provider whose lock this session's mode switches are checked against ([`plock::refused_mode_switch`]),
    /// and whether that lock holds (whatever the sandbox: `enforced` needs both).
    locked_as: Option<crate::settings::profiles::Provider>,
    lock_held: bool,
    enforced_why: Option<String>,
    /// Why its `browser` cell allows the browser but it has none (OD1 (b)).
    browser_why: Option<String>,
    /// The plugins that run for it differ from the ones it started with ([`crate::sessions::Sessions::plugins_flag`]).
    plugins_changed: Arc<AtomicBool>,
    capabilities: Option<Value>,
    /// As [`Launched::agent`].
    agent: Option<Value>,
    /// As [`Launched::proto`] and [`Launched::v2_fallback`].
    proto: Option<String>,
    v2_fallback: Option<String>,
    conn: Conn,
    acp: SessionId,
    editors: Arc<crate::settings::agents::Editors>,
    /// The pair door: a project chat's writes of the checkout go through the editor ([`crate::pair`]).
    pair: Arc<crate::pair::door::Door>,
    /// The presence model: its tool calls feed it as they run ([`Session::feed_live`]).
    presence: Arc<crate::work::presence::Live>,
    /// The follow feed: each tool call's place reaches it ([`crate::follow`]).
    follows: Arc<crate::follow::Follows>,
    /// What the matrix decides at the permission seam: the gate, the settings it reads, the store its cards go to.
    gate: MatrixGate,
    settings: Arc<crate::settings::Settings>,
    writer: crate::coord::Writer,
    /// The plan and project each session works under (the matrix's project and plan layers).
    scopes: crate::runner::Scopes,
    /// The machine the session's process runs on, stamped on each step ([`Session::set_machine`]).
    machine: Arc<Mutex<String>>,
    budgets: crate::budget::Budgets,
    /// The token of the session's gateway registration (a gateway profile).
    gateway: Mutex<Option<String>>,
    /// Its provider proxy on `proxy.sock`: dropped when its agent's process ends.
    net: Mutex<Option<super::net::SessionNet>>,
    next_request: AtomicU64,
    /// The Always grants the user gave this session ([`super::grants`]).
    grants: super::grants::Ledger,
    /// Waits refused since the turn began (a running job's `job_result`/`job_log`, a sleep loop).
    wait_refusals: AtomicU32,
    /// The session's cell: its row, its watch, the process serving it ([`cell`]).  This object is a process of it.
    cell: Arc<SessionCell>,
    /// The decision-log version the freshness gate last told this session of (Task 24).
    gated: AtomicU64,
    state: Mutex<State>,
    /// Transcripts on disk (none in unit tests).
    store: Option<transcript::Store>,
    /// `runtime.db`, where its row is kept ([`store`]; none in unit tests).
    db: Option<urdr::Handle>,
    /// The writes to the transcript, in order, off the hub's workers.
    pub disk: crate::disk::Ordered,
    /// Step snapshots: a turn's tree is taken before its prompt goes, and the tree at a hold on its wheel (none: the
    /// hub has no state folder).
    snap: Option<crate::timeline::Snap>,
    /// Closed steps, in order, to the task that writes them to the `step` table.
    steps: tokio::sync::mpsc::UnboundedSender<ClosedStep>,
    /// The count of those steps sent and written.
    pub flow: Arc<StepFlow>,
    /// How a turn ended, to the reader task.
    done: tokio::sync::mpsc::UnboundedSender<TurnEnd>,
    /// The user's messages as they reach the agent: its current ask ([`crate::work::asks`]).
    asks: crate::work::asks::AskTx,
    /// Where its conclusions' tool steps go ([`crate::work::conclusions`]).
    stamps: Arc<crate::work::conclusions::Stamps>,
    /// A planning session's turn ends go to Say it ([`crate::say`]).
    say: crate::say::SayTx,
    /// The hub, for the hooks before a tool call (none until the front is bound: no hooks run).
    hub: Arc<crate::host::HubCell>,
    /// Its Urdr project, resolved from its folder at the first hook run (`None` inside: no project).
    project: std::sync::OnceLock<Option<String>>,
    /// Which tool kinds its `before-tool` hooks see, as its lock made them at launch (and its adapter, when it offers
    /// `before-tool`).
    hooked: Option<runstav::methods::agents::Hooked>,
    /// The MCP servers the hub gave it at `session/new` (their names: the coordination tools, the search tool, the plugins').
    mcp_servers: Vec<String>,
    /// The writing style its process runs with and how it reached the agent (none: no style).
    style: Option<runstav::methods::agents::SessionStyle>,
    /// Its agent's `_drgnx/panel` extension: what it offers, its context breakdown.
    panel: panel::Panel,
    /// The projects' edit histories: every write the hub serves for the agent is recorded there (none: the hub has no
    /// state folder).
    history: Option<Arc<dyn crate::history::EditHistory>>,
    /// The hub's identities: this session holds one from its start until it ends ([`super::identity`]).
    identities: Arc<super::identity::Pool>,
}

/// How a turn's task ended.
struct TurnEnd(u64, Sent);

/// What became of a turn's prompt.
enum Sent {
    /// It went to the agent, which answered this.
    Answered(Result<hermod::PromptOutcome, hermod::Error>),
    /// The hub did not send it: the session was not on the disk when [`DISK_WITHIN`] was over.
    Late(crate::clock::Elapsed),
    /// The hub did not send it: the store refused the session's row, which still has the prompt.
    NotKept(urdr::Error),
    /// The hub could not send it: the agent's connection takes no lines.
    Refused(hermod::Error),
}

impl Sent {
    /// Why the prompt did not go, as the user reads it (none: it went).
    fn why_not(&self) -> Option<String> {
        let why = match self {
            Sent::Answered(_) => return None,
            Sent::Late(_) => format!(
                "the disk gave no answer within {} s, and the prompt goes only when the session is written",
                DISK_WITHIN.as_secs()
            ),
            Sent::NotKept(e) => format!("the hub cannot write the session ({e})"),
            Sent::Refused(e) => format!("the agent takes no prompts ({e})"),
        };
        Some(format!(
            "the prompt was not sent: {why}. The prompt is the first in the queue. Deliver the queue to send it"
        ))
    }
}

/// Where a session's steps are written and announced.
#[derive(Clone)]
pub struct StepSink {
    pub writer: crate::coord::Writer,
    pub editors: Arc<crate::settings::agents::Editors>,
    pub bus: tokio::sync::broadcast::Sender<AgentStep>,
    /// Step snapshots (none: the hub has no state folder, or a test).
    pub snap: Option<crate::timeline::Snap>,
    /// The plan and project a plan run's session works under (none: not a plan run, or a test).
    pub scopes: Option<crate::runner::Scopes>,
    /// The graph store a spec an edit step wrote is stored in (none: a test).
    pub tools: Option<Arc<verk::Coord>>,
    /// Where a spec it wrote is linked to the session's current ask (none: a test).
    pub asks: Option<crate::work::asks::AskTx>,
    /// The conclusions' stamps: a conclusion's tool step written, a turn ended (none: a test).
    pub stamps: Option<Arc<crate::work::conclusions::Stamps>>,
    /// The presence model: the files each step was in (none: a test).
    pub presence: Option<Arc<crate::work::presence::Live>>,
    /// The trace supervisor: a shell step's close takes what its command opened (none: a test).
    pub traces: Option<Arc<crate::work::trace::Traces>>,
    /// The conflict predictor: an edit step's file against the other worktrees' (none: a test).
    pub predict: Option<Arc<crate::runner::predict::Live>>,
}

/// What `open` and `resume` know of a session before its agent is running.
struct Ident {
    id: String,
    name: String,
    started: f64,
    role: Role,
    cwd: PathBuf,
    task: Option<String>,
    job: Option<String>,
    parent: Option<String>,
    about: Option<String>,
    document: Option<PathBuf>,
}

/// How a launched agent gets its conversation: a new one, the recorded one again (`session/resume`, else
/// `session/load`), or a fork of SOURCE at AT expected to restore LEVEL (`session/fork` in this new process).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Attach {
    New,
    Resume(String),
    /// The conversation of a terminal, of which the session has a copy: a fork of it, so that the copy goes on under
    /// an id of its own; an agent that cannot fork resumes it.
    Copy(String),
    #[cfg_attr(
        not(test),
        allow(dead_code, reason = "made by the rewind and the fork")
    )]
    Fork {
        source: String,
        at: Option<hermod::ForkPoint>,
        level: RestoreLevel,
    },
}

/// A launched agent with its handshake done.
pub struct Launched {
    pub conn: Conn,
    pub acp: SessionId,
    /// The level an attach by fork really restored: its own, or `Summary` when the agent cannot fork or the fork failed
    /// (a new conversation, LEVEL_WHY saying why).  None for a new or resumed conversation.
    pub level: Option<RestoreLevel>,
    pub level_why: Option<String>,
    caps: Option<Value>,
    /// Who the agent said it is: `{name, version, authMethods, proto}` (the snapshot's `agent`).
    agent: Option<Value>,
    /// The ACP version the agent speaks (`v1`, `v2`), and why it is v1 when v2 was asked (`rejected: …`, `exited: …`).
    proto: Option<String>,
    v2_fallback: Option<String>,
    enforced: bool,
    /// Whether the provider's lock holds (`lock::plan`'s verdict, whatever the sandbox).
    lock_held: bool,
    enforced_why: Option<String>,
    /// The token of the gateway registration this launch made (a gateway profile).
    gateway: Option<String>,
    /// Its provider proxy, bound before the spawn (and its browser's web proxy and CDP broker).
    net: Option<super::net::SessionNet>,
    browser_why: Option<String>,
    hooked: Option<runstav::methods::agents::Hooked>,
    mcp_servers: Vec<String>,
    /// The writing style the agent runs with, and how it reached it.
    style: Option<runstav::methods::agents::SessionStyle>,
    /// The chat's row on what was left out of the project's Claude settings.
    project_note: Option<String>,
}

impl Launched {
    /// Its network ended: what a launch that no session takes (a test's) does before it goes.
    pub async fn end_net(&mut self) {
        if let Some(n) = self.net.take() {
            n.end().await;
        }
    }
}

async fn insert_row(db: &urdr::Handle, s: &Session) {
    let r = store::record(
        db,
        store::Record {
            sid: s.id.clone(),
            name: s.name.clone(),
            profile: s.profile.clone(),
            role: format!("{:?}", s.role()).to_lowercase(),
            cwd: s.cwd.to_string_lossy().into_owned(),
            task: s.task.clone(),
            job: s.job.clone(),
            acp: s.acp.0.to_string(),
            locked: s.lock_held,
            parent: s.parent.clone(),
            at: s.started,
        },
    )
    .await;
    if let Err(e) = r {
        tracing::warn!(sid = s.id, "cannot record a session in runtime.db: {e}");
    }
}

/// The rows of session SID, which never started (a worker's or a move's start that failed), gone.  A session that ran
/// keeps its row when it ends: the tombstone ([`cell::Leaving::clean_up`]).
pub async fn delete_row(db: &urdr::Handle, sid: &str) {
    if let Err(e) = store::delete_session(db, sid).await {
        tracing::warn!(sid, "cannot remove a session from runtime.db: {e}");
    }
}

/// The `session` entity (`run_by` its agent, `works_on` its task); best effort: a store that is not ready, or a task
/// the graph does not know, leaves the session running.
async fn record_entities(front: &dyn Host, caller: &Caller, s: &Session) {
    use norn::recorded::{self, Record};
    use urdr::graph::entity::{self, Origin};
    let (sid, name, profile, task) = (
        s.id.clone(),
        s.name.clone(),
        s.profile.clone(),
        s.task.clone(),
    );
    // the session's `start` event, for `events/since`
    let (job, started_name) = (s.job.clone(), name.clone());
    let data = json!({
        "profile": s.profile, "role": format!("{:?}", s.role()).to_lowercase(), "cwd": s.cwd,
        "job": s.job, "about": s.about, "brainstorm": s.document.is_some(),
    });
    let new = |id: String, kind: &str, title: String, data: Value, home: Home| Record {
        id,
        kind: kind.into(),
        home,
        title: Some(title),
        status: None,
        body: None,
        data,
        origin: Origin::Recorded,
        source: None,
    };
    let r = front
        .writer()
        .write(caller, "agents/start", move |tx| {
            norn::write::event::event(
                tx,
                norn::write::event::Event {
                    at: now(),
                    agent: Some(sid.clone()),
                    job: job.clone(),
                    task: task.clone(),
                    kind: norn::write::event::EventKind::Start,
                    summary: format!("started {started_name}"),
                    data: None,
                    turn: false,
                },
            )?;
            let refused =
                |e: urdr::graph::WriteError| norn::store::CoordError::Refused(e.to_string());
            let agent_id = format!("agent:{profile}");
            let agent = match entity::by_id(tx.sql(), &agent_id)
                .map_err(|e| norn::store::CoordError::Refused(e.to_string()))?
            {
                Some(a) => a.n,
                None => {
                    // a profile is of no one project
                    let agent = new(agent_id, "agent", profile.clone(), json!({}), Home::HUB);
                    recorded::create(tx, agent).map_err(refused)?.n
                }
            };
            let home = norn::project::home_of_writer(tx);
            let ses = recorded::create(
                tx,
                new(format!("session:{sid}"), "session", name, data, home),
            )
            .map_err(refused)?;
            recorded::link(tx, ses.n, "run_by", agent, Origin::Recorded, None).map_err(refused)?;
            if let Some(t) = task
                && let Some(te) = entity::by_id(
                    tx.sql(),
                    &norn::write::tasks::entity_id(norn::write::tasks::task_key(&t)),
                )
                .map_err(|e| norn::store::CoordError::Refused(e.to_string()))?
            {
                recorded::link(tx, ses.n, "works_on", te.n, Origin::Recorded, None)
                    .map_err(refused)?;
            }
            Ok(())
        })
        .await;
    if let Err(e) = r {
        tracing::warn!(sid = s.id, "session entity not recorded: {e}");
    }
}

impl Session {
    /// The budget scope of this session.
    /// The project its plan run works under: the plugins and rules of that project apply.
    pub fn project(&self) -> Option<String> {
        self.scopes.get(&self.id).and_then(|(_, project)| project)
    }

    pub fn scope(&self) -> runstav::methods::timeline::BudgetScope {
        scope_of(self.role(), &self.id)
    }

    /// AMOUNTS spent by this session, in their units.
    fn spend(&self, amounts: Vec<(Unit, f64)>) {
        for (unit, amount) in amounts {
            let hits = self.budgets.spend(&self.scope(), unit, amount);
            self.budgets.notify(hits);
        }
    }

    /// The token of the gateway registration, taken (the session is going).
    pub fn take_gateway(&self) -> Option<String> {
        lock(&self.gateway).take()
    }

    /// Remove the empty `.envrc`-style stubs the hub made in the worktree to pin them (see `sandbox::remove_stubs`).
    async fn remove_stubs(&self) {
        let env = runstav::paths::Env::process();
        let scratch = launch::scratch_path(&env, &self.id);
        let cwd = self.cwd.clone();
        annall::done(
            crate::clock::blocking(move |b| crate::sandbox::remove_stubs(b, &scratch, &cwd)).await,
            "the session's stubs removed",
        );
    }

    /// The folder the session works in.
    pub fn worktree(&self) -> PathBuf {
        self.cwd.clone()
    }

    /// Who this session is, for the matrix's columns.
    pub fn who(&self) -> Who {
        Who {
            role: Some(self.role()),
            agent: Some(self.profile.clone()),
            provider: self.provider.clone(),
        }
    }

    /// The change number up by one, and the cell's publisher asked to look again.
    fn changed(self: &Arc<Self>) {
        lock(&self.state).seq += 1;
        self.drain_steps();
        self.schedule();
    }

    /// The steps that closed go to the writer task, in order.
    fn drain_steps(&self) {
        let (closed, call) = {
            let mut st = lock(&self.state);
            // a tool step open (or one a wait cut into, coming back after): its call runs
            let call = [&st.cur, &st.stash]
                .into_iter()
                .any(|s| s.as_ref().is_some_and(|o| o.class == StepClass::Tool));
            (std::mem::take(&mut st.closed), call)
        };
        let flight = &self.flow.flight;
        for c in closed {
            self.flow.sent.fetch_add(1, Ordering::SeqCst);
            // counted before the call is let go, so the hold never lapses between the call's end and the step's claim
            flight.sent.fetch_add(1, Ordering::SeqCst);
            annall::done(self.steps.send(c), "steps send");
        }
        flight.call.store(call, Ordering::SeqCst);
    }

    /// Returns once every step this session has closed so far is a row of the `step` table.
    pub async fn steps_written(&self) {
        self.drain_steps();
        let target = self.flow.sent.load(Ordering::SeqCst);
        annall::done(
            self.flow
                .written
                .subscribe()
                .wait_for(|w| *w >= target)
                .await,
            "session",
        );
    }

    /// The entries not yet in the transcript file, written next, off the hub's workers ([`crate::disk`]): each private
    /// one without its text ([`crate::private_entry`]) and all redacted; a turn not yet sent to the agent waits.  Queued
    /// under the state's lock, so the ranges land in order.
    fn flush_transcript(&self) {
        let Some(store) = &self.store else { return };
        let mut st = lock(&self.state);
        let fresh = st.take_flush();
        if fresh.is_empty() {
            return;
        }
        let (store, sid) = (store.clone(), self.id.clone());
        let (hub, cwd) = (self.hub.clone(), self.cwd.clone());
        self.disk.push_after(
            format!("session {sid}: transcript not written"),
            async move {
                let host = hub.get();
                let fresh = crate::private_entry::judged(host.as_deref(), Some(cwd), fresh).await;
                move |b: &saman::Blocking| store.append(b, &sid, &fresh)
            },
        );
    }

    /// The user went back to an earlier step, and this launch goes on from there: the conversation says so.
    pub(crate) fn note_cut(self: &Arc<Self>) {
        let mut rest = Map::new();
        rest.insert("at".into(), json!(now_ms() as f64 / 1000.0));
        lock(&self.state).push(EntryType::Cut, rest);
        self.changed();
    }

    /// The row written, as the core keeps it now ([`SessionCell::sealed`]); returns once it has landed (write-ahead: what
    /// leaves the hub after it waits for this).
    pub async fn commit(&self) {
        self.commit_wake(None).await;
    }

    /// [`Session::commit`], with WAKE's `wake` row gone in the same transaction (the row holds its prompt now).
    pub(super) async fn commit_wake(&self, wake: Option<&str>) {
        if let Err(e) = self.keep_row(wake).await {
            tracing::warn!(sid = self.id, "the session's row not kept: {e}");
        }
    }

    /// [`Session::commit_wake`] for a caller that goes on only when the row is on the disk: the store's refusal is its
    /// answer. A newer row there is as good: it was taken after.
    async fn keep_row(&self, wake: Option<&str>) -> Result<(), urdr::Error> {
        let Some(db) = self.db.clone() else {
            return Ok(());
        };
        let row = self.cell.sealed();
        if !store::write(&db, &self.id, &row, wake).await? {
            tracing::debug!(sid = self.id, rev = row.rev, "a newer row is kept");
        }
        Ok(())
    }

    /// [`Session::commit`] in a task of its own, for a step taken where nothing waits.
    pub fn persist(self: &Arc<Self>) {
        let me = self.clone();
        crate::clock::spawn("session:row", async move { me.commit().await });
    }

    /// What the snapshot shows changed: the cell's publisher looks again (it is no transition of the session's life: a
    /// publish never moves the row's version, and goes out with a process or without one).
    fn schedule(&self) {
        self.cell.changed();
    }

    /// What a turn core step decided, done: the requests it took answered cancelled, then each effect the shell
    /// performs the same way wherever it comes from.  The rest (refusals, holds, the user's answers) are the
    /// caller's.
    fn perform(self: &Arc<Self>, s: Stepped) {
        for p in s.cancelled {
            self.settle(p, None);
        }
        if s.held {
            self.wheel_held();
        }
        for e in s.fx {
            match e {
                TurnEffect::StartTurn { turn, item } => self.start_turn(turn, item),
                TurnEffect::CancelTurn => {
                    annall::done(self.conn.cancel(&self.acp), "session");
                }
                TurnEffect::ArmStopDeadline { turn } => self.stop_deadline(turn),
                TurnEffect::Persist => self.persist(),
                TurnEffect::Announce => self.changed(),
                TurnEffect::Withdraw { card } => self.withdraw_later(vec![card]),
                TurnEffect::Discard(items) => {
                    // a message the store gave this session and that never ran waits in the store again, for its
                    // next session
                    let w = self.writer.clone();
                    crate::clock::spawn("session:put-back", async move {
                        super::deliver::put_back(&w, &items).await;
                    });
                }
                _ => {}
            }
        }
        for e in s.life {
            if let life::Effect::Arm { at, timer } = e {
                self.arm(at, timer);
            }
        }
    }

    /// The matrix cards a step withdraws.
    fn withdrawn(fx: &[TurnEffect]) -> Vec<i64> {
        fx.iter()
            .filter_map(|e| match e {
                TurnEffect::Withdraw { card } => Some(*card),
                _ => None,
            })
            .collect()
    }

    /// [`withdraw_cards`] of this session's.
    async fn withdraw_cards(&self, cards: Vec<i64>) {
        withdraw_cards(&self.writer, &self.id, cards).await;
    }

    /// [`Session::withdraw_cards`] in a task of its own, for a step taken where nothing waits.
    fn withdraw_later(self: &Arc<Self>, cards: Vec<i64>) {
        if cards.is_empty() {
            return;
        }
        let me = self.clone();
        crate::clock::spawn("session:card-withdraw", async move {
            me.withdraw_cards(cards).await;
        });
    }

    fn emit(&self) {
        let (seq, entries, changed) = {
            let mut st = lock(&self.state);
            let idx: Vec<usize> = std::mem::take(&mut st.dirty).into_iter().collect();
            let changed = idx.first().copied();
            let mut entries: Vec<(u64, Entry)> = idx
                .into_iter()
                .filter_map(|i| st.entries.get(i).map(|e| (i as u64, e.clone())))
                .collect();
            // an agent message arrives as Markdown blocks: all of them the first time (and for a new subscriber), after
            // that the patch of the ones that changed
            if let Some(m) = st.md.as_mut()
                && let Some((_, e)) = entries.iter_mut().find(|(i, _)| *i == m.entry as u64)
            {
                if !m.sent {
                    e.rest.insert("blocks".into(), json!(m.stream.blocks()));
                    m.sent = true;
                } else if !m.patch.is_empty() {
                    let patch: Vec<_> = m.patch.values().collect();
                    e.rest.insert("patch".into(), json!(patch));
                }
                m.patch.clear();
            }
            (st.seq, entries, changed)
        };
        let snapshot = self.snapshot();
        self.editors.broadcast_agent(
            &self.id,
            json!({"id": self.id, "seq": seq, "session": snapshot}),
        );
        self.talk_emit(changed);
        if entries.is_empty() {
            return;
        }
        let subscribers = self.editors.entry_subscribers(&self.id);
        if subscribers.is_empty() {
            return;
        }
        let entries: Vec<(u64, Entry)> = entries
            .iter()
            .map(|(i, e)| (*i, super::wire::public_entry(e)))
            .collect();
        let data = json!({"id": self.id, "seq": seq, "entries": entries});
        for conn in subscribers {
            self.editors.send_to(conn, "agent-entries", data.clone());
        }
    }

    /// Connection CONN gets this session's entries from now on; the change number they continue from.
    pub fn subscribe_entries(&self, conn: u64) -> u64 {
        // the number is read under the same lock the dirty set is drained under, so no entry falls between
        let mut st = lock(&self.state);
        self.editors.subscribe_entries(&self.id, conn);
        // the next event of the message streaming now carries all its blocks, whoever had the earlier ones
        if let Some(m) = st.md.as_mut() {
            m.sent = false;
        }
        st.seq
    }

    /// Bytes FROM..TO of tool call TOOL_CALL's output, at most a page of them.
    pub fn tool_output(
        &self,
        tool_call: &str,
        from: u64,
        to: u64,
    ) -> Option<super::tool_output::Page> {
        let st = lock(&self.state);
        let idx = *st.tools.get(tool_call)?;
        let rest = &st.entries.get(idx)?.rest;
        let parts = rest
            .get("content")
            .map(super::tool_output::text_parts)
            .unwrap_or_default();
        let kept: u64 = parts.iter().map(|p| p.len() as u64).sum();
        let total = rest
            .get("outputBytes")
            .and_then(Value::as_u64)
            .unwrap_or(kept);
        Some(super::tool_output::page(&parts, total, from, to))
    }

    /// The output of background item ITEM: a terminal's newest bytes (as the hub kept them), or a tool call's output.
    pub fn background_output(&self, item: &str) -> Option<runstav::methods::agents::ToolOutput> {
        let cap = super::tool_output::PAGE_CAP;
        if let Some(t) = lock(&self.state).known.terminals.get(item) {
            let (text, total_bytes, truncated) = background::terminal_text(&t.bytes, cap);
            return Some(runstav::methods::agents::ToolOutput {
                text,
                total_bytes,
                truncated,
            });
        }
        let page = self.tool_output(item, 0, cap as u64)?;
        Some(runstav::methods::agents::ToolOutput {
            text: page.text,
            total_bytes: page.total_bytes,
            truncated: page.truncated,
        })
    }

    /// The raw input of tool call TOOL_CALL, capped.
    pub fn tool_input(&self, tool_call: &str) -> Option<(Value, bool)> {
        let st = lock(&self.state);
        let idx = *st.tools.get(tool_call)?;
        let raw = st.entries.get(idx)?.rest.get("rawInput")?;
        Some(super::wire::capped_tool_input(raw))
    }

    /// Its running step's title (none between steps).
    pub fn doing(&self) -> Option<String> {
        lock(&self.state).cur.as_ref().and_then(|c| c.tool.clone())
    }

    /// What the Agents panel's row says of the process: read under one lock, raw (the list redacts).
    pub(crate) fn row_facts(&self) -> RowFacts {
        let st = lock(&self.state);
        let core = st.core();
        let doing = st.cur.as_ref().and_then(|c| {
            let entry = c
                .tool_id
                .as_ref()
                .and_then(|id| st.tools.get(id))
                .and_then(|&i| st.entries.get(i));
            let title = entry
                .and_then(|e| e.rest.get("title"))
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| c.tool.clone())?;
            Some((title, entry.map(|e| locations(&e.rest)).unwrap_or_default()))
        });
        // the files that the last turn changed: the edit calls after its prompt
        let from = st
            .entries
            .iter()
            .rposition(|e| e.kind == EntryType::User)
            .unwrap_or(0);
        let edited: BTreeSet<String> = st.entries[from..]
            .iter()
            .filter(|e| {
                e.kind == EntryType::Tool
                    && matches!(
                        e.rest.get("kind").and_then(Value::as_str),
                        Some("edit" | "delete" | "move")
                    )
            })
            .flat_map(|e| locations(&e.rest))
            .collect();
        let requests = st
            .permissions
            .iter()
            .filter_map(|p| {
                let tool = p.public.tool.as_ref().and_then(Value::as_object);
                Some(RequestFacts {
                    id: p.public.id.clone()?,
                    title: p.public.title.clone().unwrap_or_default(),
                    kind: tool
                        .and_then(|t| t.get("kind"))
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    paths: tool.map(locations).unwrap_or_default(),
                    options: p.public.options.clone(),
                    change: hub_call::change_lines(tool.and_then(|t| t.get("content"))),
                    note: p.note.map(str::to_owned),
                    unshown: p.unshown.clone(),
                })
            })
            .collect();
        RowFacts {
            turn: core.turn(),
            working: core.status() == SessionStatus::Busy,
            doing,
            requests,
            files: u32::try_from(edited.len()).unwrap_or(u32::MAX),
        }
    }

    /// The jobs the session itself started (`exec/start`), as items of its background list.
    fn own_jobs(&self) -> Vec<runstav::methods::agents::BackgroundItem> {
        self.front()
            .map(|f| f.jobs().running(&self.id))
            .unwrap_or_default()
            .into_iter()
            .map(|j| background::job_item(&j.id, &j.label, (j.started * 1000.0) as u64))
            .collect()
    }

    /// `agents/background-cancel`: stop one background item, by the request its kind has (a terminal, a tool call, a
    /// child session) or by stopping the job (the hub's own).  An item that does not advertise cancel is refused and
    /// nothing is sent.
    pub async fn background_cancel(&self, front: &dyn Host, item: &str) -> Result<(), Error> {
        use background::Route;
        let own = self.job_ids().iter().any(|j| j == item);
        let found = if own {
            self.own_jobs().into_iter().find(|i| i.id == item)
        } else {
            lock(&self.state).bg.find(item).cloned().ok()
        };
        let Some(found) = found else {
            return Err(invalid(
                "item",
                format!("`{item}` is not a running background item of {}", self.id),
            ));
        };
        let route = background::route_cancel(&found, own)
            .map_err(|_| refuse(&format!("`{item}` does not advertise cancel")))?;
        let sent = match route {
            Route::Terminal(id) => self.conn.cancel_terminal(&self.acp, &id).await,
            Route::ToolCall(id) => self.conn.cancel_tool_call(&self.acp, &id).await,
            Route::Subagent(id) => self.conn.cancel_child(&SessionId::new(id)),
            Route::Job(id) => {
                return front.jobs().stop(&id).await.map(drop);
            }
        };
        sent.map_err(|e| match e {
            hermod::Error::Rpc { message, .. } => {
                refuse(&format!("the agent refused: «{message}»"))
            }
            e => internal(format!("background-cancel: {e}")),
        })
    }

    pub fn snapshot(&self) -> Snapshot {
        let identity = self.identities.get(&self.id);
        // the jobs it started, read from the hub before any lock of the session is taken
        let jobs = self.job_ids();
        // the row first, then the State (the lock order)
        let row = self.cell.row();
        let st = lock(&self.state);
        // then the core (one guard for the whole snapshot)
        let core = st.core();
        let status = self.status_of(&row, &core);
        Snapshot {
            ordinal: identity.as_ref().map(|i| i.ordinal),
            handle: identity.as_ref().map(|i| i.handle.clone()),
            monogram: identity.map(|i| i.monogram),
            last_active: Some(st.last_update),
            id: self.id.clone(),
            name: Some(self.name.clone()),
            profile: Some(self.profile.clone()),
            cwd: Some(self.cwd.to_string_lossy().into_owned()),
            task: self.task.clone(),
            job: self.job.clone(),
            status: Some(status),
            via: Some(self.via),
            mode: self.mode,
            queue: core.queue().texts(),
            // a take holds the queue at once, though the turn it stops ends after its tool call
            paused: (core.paused() || core.wheel().is_some()).then_some(true),
            permissions: st.permissions.iter().map(|p| p.public.clone()).collect(),
            reviews: Vec::new(),
            usage: st.usage.clone(),
            commands: st.commands.clone(),
            capabilities: self.capabilities.clone(),
            agent: self.agent.clone(),
            setup: self.conn.reported_setup(&self.acp),
            info: (!st.info.is_empty()).then(|| Value::Object(st.info.clone())),
            exit: life::exit_of(&row.life).map(life::AgentExit::status),
            stderr: life::exit_of(&row.life)
                .map(|e| e.stderr_tail.clone())
                .filter(|s| !s.is_empty()),
            entries_count: Some(st.entries.len() as u64),
            turns: Some(st.turns),
            enforced: Some(self.enforced),
            enforced_why: self.enforced_why.clone(),
            browser_why: self.browser_why.clone(),
            plugins_changed: self.plugins_changed.load(Ordering::SeqCst),
            role: Some(self.role()),
            provider: self.provider.clone(),
            parent: self.parent.clone(),
            about: self.about.clone(),
            waiting_on: Some(jobs.join(","))
                .filter(|j| status == SessionStatus::Waiting && !j.is_empty()),
            hooked: self.hooked.clone(),
            panel: self.panel.snapshot(),
            waiting: self.pair.waiting(&self.id),
            paired: self.pair.paired_now(&self.id),
            held_by: core.wheel().map(|_| "user".to_string()),
            model: self.conn.reported_model(&self.acp),
            mcp: self.mcp_servers.clone(),
            background: st.background_view(self.own_jobs()),
            background_ended: st.bg.ended.iter().cloned().collect(),
            caused: st.causes.list.clone(),
            proto: self.proto.clone(),
            v2_fallback: self.v2_fallback.clone(),
            style: self.style.clone(),
            since: Some(row.since as f64 / 1000.0),
            ended: life::ended_of(&row.life),
            closed: life::closed_of(&row.life),
        }
    }

    pub fn transcript(&self) -> Transcript {
        let snap = self.snapshot();
        let st = lock(&self.state);
        Transcript {
            session: snap,
            entries: st
                .entries
                .iter()
                .cloned()
                .map(super::wire::with_blocks)
                .collect(),
            seq: st.seq,
            next: None,
            remaining: None,
        }
    }

    fn fence(&self) -> Fence {
        Fence {
            cwd: self.cwd.clone(),
            document: self.document.clone(),
            read_only: self.role() == Role::Chat
                && self.cwd != launch::scratch_path(&runstav::paths::Env::process(), &self.id),
            held: Fence::held(self),
        }
    }

    pub fn do_op(self: &Arc<Self>, p: DoParams) -> Result<bool, Error> {
        let item = |what: &str| match &p.item {
            Some(RequestId::Num(id)) => Ok(*id),
            _ => Err(invalid(
                "item",
                format!("{what} needs item, the queued message's number"),
            )),
        };
        match p.op {
            AgentOp::Review => Err(invalid(
                "item",
                "no such review (no write is held for review)",
            )),
            AgentOp::DeliverQueue => {
                self.turn_event(TurnEvent::QueueEdited(QueueEdit::Deliver));
                Ok(true)
            }
            AgentOp::Unqueue => {
                let id = item("unqueue")?;
                self.queue_edited(QueueEdit::Unqueue(id), id)
            }
            AgentOp::Requeue => {
                let id = item("requeue")?;
                let text = p.text.as_ref().map_or("", |t| t.as_str());
                self.queue_edited(QueueEdit::Requeue(id, text.to_string()), id)
            }
        }
    }

    fn queue_edited(self: &Arc<Self>, edit: QueueEdit, id: u64) -> Result<bool, Error> {
        if self
            .turn_event(TurnEvent::QueueEdited(edit))
            .contains(&TurnEffect::NoSuchItem)
        {
            return Err(invalid("item", format!("no queued message {id}")));
        }
        Ok(true)
    }

    /// EV, a door's turn event, through the process serving the session ([`SessionCell::step`]: this one, or the one
    /// that replaced it), and what it decided done; its effects, for the caller's own.
    fn turn_event(self: &Arc<Self>, ev: TurnEvent) -> Vec<TurnEffect> {
        let done = self.cell.step(life::Event::Turn(ev), cell::By::Door);
        let fx = done.out.fx.clone();
        // a turn event takes no process out of the slot
        let (_, _leaving) = self.cell.performed(done);
        fx
    }

    /// [`Session::turn_event`] for what this process did, stamped with its epoch ([`life::Event::Proc`]).
    fn proc_event(self: &Arc<Self>, ev: TurnEvent) -> Vec<TurnEffect> {
        let policy = self.policy();
        let stepped = {
            let mut l = self.locked();
            l.policy = policy;
            l.proc_step(ev)
        };
        self.after_turn_event(stepped)
    }

    fn after_turn_event(self: &Arc<Self>, stepped: Stepped) -> Vec<TurnEffect> {
        let fx = stepped.fx.clone();
        self.perform(stepped);
        self.life_changed();
        fx
    }

    /// The settings the session's transitions read, as they are now.
    fn policy(&self) -> life::Policy {
        cell::policy_of(&self.settings)
    }

    /// EV applied to the session by its one writer ([`SessionCell::step`]): the core's effects and the timers done
    /// there; what else it asks (a launch, a join, an end) returned for the caller.  The row is written by the caller's
    /// [`Session::commit`] (write-ahead: before a launch leaves the hub).  For an event that takes the process out of
    /// the slot, use [`Session::end_by`].
    pub fn apply(self: &Arc<Self>, ev: life::Event) -> Vec<life::Effect> {
        if matches!(
            ev,
            life::Event::Exited(_)
                | life::Event::Close(_)
                | life::Event::JobsRunning
                | life::Event::LockBroken(_)
                | life::Event::Detach(_)
                | life::Event::Due(_)
        ) {
            return self.cell.apply_by(ev, cell::By::Process(self));
        }
        self.cell.apply(ev)
    }

    /// The row as it stands now.
    pub fn row(&self) -> life::Row {
        self.cell.row()
    }

    /// Whoever waits on this session's life looks again ([`Session::watch`]).
    pub fn life_changed(&self) {
        self.cell.changed();
    }

    /// Changes of this session's life: an event applied, its process replaced.
    pub fn watch(&self) -> tokio::sync::watch::Receiver<u64> {
        self.cell.watch()
    }

    /// The launch this object serves (its row's epoch when it landed): the hub's table keeps the newest.
    pub fn epoch(&self) -> u64 {
        lock(&self.state).epoch
    }

    /// The process of EPOCH's launch has landed on the session's cell (a new session's, a resume's): it takes the slot,
    /// and the core is made from the row (`Launched`), in one step.  What that decided (the first queued turn) is the
    /// caller's to do once the row has landed; none when the row no longer waits on this launch (a stop or kill came
    /// first: the caller ends the process).  TOLD goes first in its queue, held when HOLD ([`life::Event::Told`]).
    fn landed(self: &Arc<Self>, epoch: u64, told: Option<Queued>, hold: bool) -> Option<Stepped> {
        let by = cell::By::Landing {
            process: self,
            epoch,
            told: told.map(Box::new),
            hold,
        };
        let mut done = self.cell.step(life::Event::Launched { epoch }, by);
        if !done.out.life.contains(&life::Effect::Install { epoch }) {
            return None;
        }
        done.out
            .life
            .retain(|e| matches!(e, life::Effect::Arm { .. }));
        Some(done.out)
    }

    /// TIMER is due at AT: the cell's ([`SessionCell::arm`]).
    fn arm(self: &Arc<Self>, at: life::Stamp, timer: life::Timer) {
        self.cell.arm(at, timer);
    }

    /// The launch FX asks for (a relaunch after an exit), from the session's cell ([`SessionCell::launch`]).
    pub(super) fn launch_again(self: &Arc<Self>, fx: &[life::Effect]) {
        self.cell.launch(fx);
    }

    /// The running turn, if any, is the only thing Stop cancels: the permission requests it waits on are answered
    /// cancelled, the queue is held, and an agent that has not ended the turn after STOP_ANSWER loses its process.  A
    /// second Stop of the same turn changes nothing.  A turn whose prompt has not reached the agent yet is put back
    /// instead: the prompt waits at the front of the held queue, and nothing is sent.  A closed session runs no turn
    /// (false), nor does one whose agent exited.
    pub fn stop_turn(self: &Arc<Self>) -> bool {
        if life::process(&self.cell.life()).is_none() {
            return false;
        }
        !self
            .turn_event(TurnEvent::Stop)
            .contains(&TurnEffect::NotRunning)
    }

    /// [`Session::stop_turn`] for turn TURN only: false when that turn does not run.
    pub fn stop_turn_of(self: &Arc<Self>, turn: u64) -> bool {
        if life::process(&self.cell.life()).is_none() {
            return false;
        }
        !self
            .turn_event(TurnEvent::StopTurn { turn })
            .contains(&TurnEffect::NotRunning)
    }

    /// The Stop's deadline for TURN: its process group ends if that turn still runs then.
    fn stop_deadline(self: &Arc<Self>, turn: u64) {
        let me = self.clone();
        crate::clock::spawn("session:stop-answer", async move {
            crate::clock::sleep(STOP_ANSWER).await;
            let fx = me.proc_event(TurnEvent::Kill {
                why: KillWhy::StopDue { turn },
            });
            if fx.contains(&TurnEffect::KillProcess) {
                draugr::kill_group(me.conn.pid(), STOP_GRACE, &draugr::RealSignaller).await;
            }
        });
    }

    /// Pause: cancel once the tool call running now completes and hold the queue; with no turn running, hold the
    /// queue.
    pub fn pause_after_tool(self: &Arc<Self>, source: HoldSource) -> Result<(), Error> {
        if self
            .turn_event(TurnEvent::PauseAfterTool { source })
            .contains(&TurnEffect::Exited)
        {
            return Err(invalid("id", "the session has exited"));
        }
        Ok(())
    }

    /// SOURCE no longer pauses the turn running ([`TurnEvent::DropPending`]); a hold it has on the queue stays.
    pub fn drop_pending(self: &Arc<Self>, source: HoldSource) {
        self.turn_event(TurnEvent::DropPending { source });
    }

    /// The budget's raise lifts the budget's hold on the queue ([`TurnEvent::Lift`] as its owner): with RESUME,
    /// "Continue." goes first, labelled "resumed by you" ([`wheel::resumed`]); the next turn starts
    /// unless another source holds the queue.  Whether the budget held it.
    pub fn lift_budget(self: &Arc<Self>, resume: bool) -> bool {
        if self.status() == SessionStatus::Exited {
            return false;
        }
        let fx = self.turn_event(TurnEvent::Lift {
            source: life::Source::Budget,
            by: life::Source::Budget,
            first: resume.then(wheel::resumed),
        });
        fx.contains(&TurnEffect::Persist)
    }

    /// The user takes the wheel ([`super::wheel`]): the turn running stops after its tool call, no turn starts until
    /// the give, and once no turn runs the wheel is held.  A second take changes nothing.  Answered once the hold is
    /// in the session's row (a hub killed right after the answer still holds the wheel when it starts again).
    pub async fn wheel_take(self: &Arc<Self>) -> Result<(), Error> {
        // a give that waits for a silent editor ends: the user keeps the wheel
        self.editors.cancel_wheel_save(&self.id);
        let stepped = {
            let done = self
                .cell
                .step(life::Event::Wheel(life::WheelOp::Take), cell::By::Door);
            match wheel_answer(&done.out) {
                Some(life::WheelAnswer::Already) => return Ok(()),
                Some(life::WheelAnswer::Taken) => done,
                Some(life::WheelAnswer::Refused(why)) => return Err(invalid("id", why)),
                _ => return Err(invalid("id", "the session has ended")),
            }
        };
        // a paired chat's door closes at the take: its writes still queued in an editor are dropped
        self.pair.hold(&self.id, true);
        self.commit().await;
        // a wheel step takes no process out of the slot
        let (_, _leaving) = self.cell.performed(stepped);
        Ok(())
    }

    /// The wheel is held (the turn the take stopped has ended, or none ran): the boundary first (the edit history's,
    /// and the step snapshot for the files it does not track; [`wheel::HeldAt`]), kept with the hold for a restart,
    /// then `agent-wheel held`.
    fn wheel_held(self: &Arc<Self>) {
        let me = self.clone();
        crate::clock::spawn("session:wheel-held", async move {
            let tree = match &me.snap {
                Some(s) => s.wheel_held(&me.id, &me.cwd).await,
                None => None,
            };
            let op = me.history_boundary().await;
            // the process may have left meanwhile: the step reaches the row without it
            let base = wheel::HeldAt { tree, op }.to_store();
            let done = me.cell.step(
                life::Event::Wheel(life::WheelOp::Base(base)),
                cell::By::Door,
            );
            me.commit().await;
            let (_, _leaving) = me.cell.performed(done);
            me.editors.broadcast(
                "agent-wheel",
                json!(AgentWheel {
                    id: me.id.clone(),
                    state: WheelState::Held,
                }),
            );
        });
    }

    /// The user gives the wheel back: refused until held.  A session in a worktree of its own has the editor save
    /// its buffers there first (refused while one stays unsaved); then the user's changes since the hold go to the
    /// agent first ([`wheel::give_allowed`]), its queue after, and `agent-wheel free`.
    pub async fn wheel_give(self: &Arc<Self>) -> Result<(), Error> {
        let base = match lock(&self.state).core().wheel() {
            Some(WheelHold::Held { base }) => wheel::HeldAt::from_store(base.as_deref()),
            Some(WheelHold::Taking) => return Err(refuse(wheel::NOT_YET)),
            None => return Err(refuse(wheel::NOT_HELD)),
        };
        let snapshot = if wheel::saves_on_give(self.role()) {
            let cwd = self.cwd.to_string_lossy().into_owned();
            let unsaved = match self.editors.wheel_save(&self.id, &cwd).await {
                kall::editors::Saved::Unsaved(files) => files,
                kall::editors::Saved::EditorGone => {
                    return Err(refuse(
                        "not given back: the editor closed its connection before it said that its files are saved",
                    ));
                }
                kall::editors::Saved::Cancelled => {
                    return Err(refuse(
                        "not given back: this give was cancelled (the wheel was taken again, or given once more)",
                    ));
                }
            };
            if !unsaved.is_empty() {
                return Err(refuse(&format!(
                    "not given back: save these files first: {}",
                    unsaved.join(", ")
                )));
            }
            match (&self.snap, &base.tree) {
                (Some(s), Some(b)) => s
                    .changes_since(&self.id, &self.cwd, b)
                    .await
                    .unwrap_or_default(),
                _ => String::new(),
            }
        } else {
            // a chat works in the user's checkout: its edits there reach it from the edit history only
            String::new()
        };
        // the files the editor tracks from the edit history (an agent's op before the boundary is not in it); the
        // snapshot only for the rest
        let (history, tracked) = match base.op {
            Some(op) => self.history_changes(op).await,
            None => (String::new(), Vec::new()),
        };
        let front = self.front();
        let first =
            wheel::give_allowed(front.as_deref(), &self.cwd, &history, &tracked, &snapshot).await;
        let stepped = {
            let done = self.cell.step(
                life::Event::Wheel(life::WheelOp::Give(first)),
                cell::By::Door,
            );
            match wheel_answer(&done.out) {
                Some(life::WheelAnswer::Given) => done,
                Some(life::WheelAnswer::Refused(why)) => return Err(refuse(&why)),
                _ => return Err(refuse("the session has ended")),
            }
        };
        self.pair.hold(&self.id, false);
        self.commit().await;
        let (_, _leaving) = self.cell.performed(stepped);
        self.editors.broadcast(
            "agent-wheel",
            json!(AgentWheel {
                id: self.id.clone(),
                state: WheelState::Free,
            }),
        );
        Ok(())
    }

    /// The edit history's boundary of a hold in this session's worktree ([`crate::history::TreeHistory::boundary`]);
    /// none when the folder has no history.
    async fn history_boundary(&self) -> Option<i64> {
        let (hubs, cwd) = (self.history.clone()?, self.cwd.clone());
        let now = crate::clock::wall_secs();
        crate::clock::blocking(move |b| hubs.of_tree(b, &cwd).map(|hub| hub.boundary(b, now)))
            .await
            .ok()??
            .map_err(|e| tracing::info!(sid = self.id, "no history boundary for the hold: {e}"))
            .ok()
    }

    /// The user's changes since record OP in the files the editor tracks in this session's worktree, and those files
    /// ([`crate::history::TreeHistory::changes_since`]).
    async fn history_changes(&self, op: i64) -> (String, Vec<String>) {
        let Some(hubs) = self.history.clone() else {
            return (String::new(), Vec::new());
        };
        let cwd = self.cwd.clone();
        match crate::clock::blocking(move |b| {
            hubs.of_tree(b, &cwd).map(|hub| hub.changes_since(b, op))
        })
        .await
        {
            Ok(Some(Ok(c))) => c,
            Ok(Some(Err(e))) => {
                tracing::warn!(sid = self.id, "the changes since the hold not read: {e}");
                (String::new(), Vec::new())
            }
            Ok(None) | Err(_) => (String::new(), Vec::new()),
        }
    }

    /// What the supervisor reads of this session.
    pub fn observe(&self) -> crate::supervisor::Obs {
        // the jobs it started, read from the hub before any lock of the session is taken
        let jobs = self.job_ids();
        let row = self.cell.row();
        let st = lock(&self.state);
        let core = st.core();
        crate::supervisor::Obs {
            sid: self.id.clone(),
            task: self.task.clone(),
            role: self.role(),
            cwd: self.cwd.clone(),
            status: self.status_of(&row, &core),
            last_update: st.last_update,
            busy_elsewhere: !st.permissions.is_empty(),
            max_repeat: st.max_repeat,
            tokens: st.tokens,
            context: st
                .usage
                .as_ref()
                .and_then(|u| Some(u.used? / u.size.filter(|s| *s > 0.0)?)),
            context_tokens: st.usage.as_ref().and_then(|u| u.used),
            jobs,
            held: core.wheel().is_some(),
        }
    }

    /// The supervisor found this busy session silent: the time until its turn ends is a `stalled` step.
    pub fn mark_stalled(self: &Arc<Self>) {
        {
            let mut st = lock(&self.state);
            let busy = st.core().status() == SessionStatus::Busy;
            if !busy || st.cur.as_ref().map(|c| c.class) == Some(StepClass::Stalled) {
                return;
            }
            st.stash_begin(StepClass::Stalled);
        }
        self.changed();
    }

    pub fn status(&self) -> SessionStatus {
        // the row first, then the State (the lock order)
        let row = self.cell.row();
        let st = lock(&self.state);
        self.status_of(&row, &st.core())
    }

    /// The status ROW and CORE show, derived the one way for the process's snapshot and the processless cell's
    /// ([`life::status_of`]): an idle session that waits on a job running is `Waiting`, never stored.
    fn status_of(&self, row: &life::Row, core: &TurnCore) -> SessionStatus {
        life::status_of(row, core, self.has_jobs())
    }

    /// A closed step is still to be written: handed to the step writer (or about to be) with its row not yet in the
    /// `step` table.  A hub that ends now loses its anchors, so restart-when-idle counts the session busy.
    pub fn steps_pending(&self) -> bool {
        self.flow.sent.load(Ordering::SeqCst) > *self.flow.written.borrow()
            || !lock(&self.state).closed.is_empty()
    }

    /// The job this session works for.
    pub fn job_id(&self) -> Option<&str> {
        self.job.as_deref()
    }

    /// The coordination store this session's decisions and messages live in.
    pub fn coord(&self) -> &crate::coord::Writer {
        &self.writer
    }

    /// Is WHO this session (its id, or its name)?
    pub fn is_for(&self, who: &str) -> bool {
        who == self.id || who == self.name
    }

    /// Free for a delivery: idle, not held by a Stop, nothing waiting (`drgnx-agents-free-p`).  A delivery is a new
    /// turn, never an interruption.
    pub fn is_free(&self) -> bool {
        life::process(&self.cell.life()).is_some()
            && lock(&self.state).core().is_free()
            && !self.front().is_some_and(|f| f.jobs().has_jobs(&self.id))
    }

    /// Does the prompt the hub keyed KEY (`message:ID`, `wake:JOB`) wait in the queue or stand in the transcript?  (A
    /// wake that was delivered before a restart is not delivered again.)  The key is set by the hub that delivers
    /// the prompt, so a peer's message that quotes a header never matches.
    pub fn holds_key(&self, key: &str) -> bool {
        lock(&self.state).holds(key)
    }

    /// TEXT goes ahead of the ordinary queued prompts (the freshness gate's notice: the agent reads it at its next
    /// turn; hermod cannot inject into a running one).
    pub fn steer_in(self: &Arc<Self>, text: Out) {
        self.turn_event(TurnEvent::QueueEdited(QueueEdit::SteerIn(text)));
    }

    /// The provider cleared old tool results out of this session's context: a new clear cycle begins.
    pub fn tool_results_cleared(self: &Arc<Self>) {
        self.turn_event(TurnEvent::Cleared);
    }

    /// A request of this session carried TOKENS of input while the clearing trigger is TRIGGER tokens: near it, the
    /// agent is told once for each clear cycle to write down what it learned.
    pub fn context_input(self: &Arc<Self>, tokens: u64, trigger: u32) {
        self.turn_event(TurnEvent::ContextInput { tokens, trigger });
    }

    /// The hub, once bound and while it lives (the hooks before a tool call reach the plugins through it).
    pub fn front(&self) -> Option<Arc<dyn Host>> {
        self.hub.get()
    }

    /// Where a `before-tool` point of this session runs AT: its project, folder, role, profile, job and task. `Err`
    /// (naming git) when its project cannot be read: the step behind the point is refused ([`Self::hooks_unread`]),
    /// never run with fewer hooks, since a project's hooks can be guards; nothing is kept, the next point asks again.
    pub(crate) async fn hook_site(
        &self,
        at: crate::hook_points::At,
    ) -> Result<crate::hook_points::Site, String> {
        let project = match self.project.get() {
            Some(p) => p.clone(),
            None => {
                let p = match ActionCtx::of_session(&self.scopes, &self.id).project {
                    Some(p) => Some(p),
                    None => match self.front() {
                        Some(f) => norn::project::folder::project_of(f.tools().db(), &self.cwd)
                            .await
                            .map_err(|e| e.to_string())?
                            .map(|r| r.id),
                        None => None,
                    },
                };
                annall::done(self.project.set(p.clone()), "session");
                p
            }
        };
        Ok(crate::hook_points::Site {
            at,
            session: self.id.clone(),
            project,
            root: Some(self.cwd.clone()),
            role: serde_json::to_value(self.role())
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned)),
            profile: Some(self.profile.clone()),
            job: self.job.clone(),
            task: self.task.clone(),
        })
    }

    /// STEP refused because its hook point's project could not be read (WHY, from [`Self::hook_site`]): the chat
    /// shows it and the log has it; the answer is the refusal the agent gets.
    pub fn hooks_unread(self: &Arc<Self>, step: &str, why: &str) -> String {
        let text = crate::hook_points::unread_project(step, why);
        tracing::warn!(sid = %self.id, "{text}");
        {
            let mut rest = Map::new();
            rest.insert("text".into(), json!(text));
            lock(&self.state).push(EntryType::Error, rest);
        }
        self.changed();
        text
    }

    /// The tool call TOOL of a permission request as the hooks see it, with what this session folded of the same
    /// `toolCallId` (its kind, when the request has none; the adapter's tool name, else, for a request with no title
    /// of its own (DeepSeek Harness sends the id only), the folded call's one-word title) and its step.
    pub fn tool_call_info(&self, tool: Option<&Value>) -> crate::hook_points::ToolCallInfo {
        let id = tool
            .and_then(|t| t.get("toolCallId"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let untitled = tool.and_then(|t| t.get("title")).is_none();
        let (name, step) = {
            let st = lock(&self.state);
            let folded = st.tools.get(id).and_then(|i| st.entries.get(*i));
            let title = folded
                .filter(|_| untitled)
                .and_then(|e| e.rest.get("title"))
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty() && !t.contains(char::is_whitespace))
                .map(str::to_owned);
            let name = st.tool_meta.get(id).and_then(|m| m.name.clone()).or(title);
            let step = st
                .cur
                .as_ref()
                .filter(|c| !id.is_empty() && c.tool_id.as_deref() == Some(id))
                .map(|c| c.key);
            (name, step)
        };
        let judged = self.judged_call(tool);
        crate::hook_points::ToolCallInfo::from_acp(judged.as_ref(), None, name.as_deref(), step)
    }

    /// What caused the agent's write at STEP (`step.seq`): this session, that step, the task it works on, and the
    /// newest conclusion it recorded in this turn at or before that step (none: "no reason recorded"; an older turn's
    /// is never borrowed).
    pub fn write_cause(&self, step: Option<i64>) -> spor::Cause {
        let st = lock(&self.state);
        crate::work::conclusions::write_cause(
            &self.id,
            self.task.as_deref(),
            st.turns,
            step,
            &st.concluded,
        )
    }

    /// The session recorded CONCLUSION (`decision:N`, a note's id) now: in its turn, at the step running.
    pub fn conclusion_recorded(&self, conclusion: &str) {
        let mut st = lock(&self.state);
        let (turn, step) = (st.turns, st.cur.as_ref().map(|c| c.key));
        st.concluded.record(turn, step, conclusion.to_owned());
    }

    /// The step running now (`step.seq`), if any.
    pub fn current_step(&self) -> Option<i64> {
        lock(&self.state).cur.as_ref().map(|c| c.key)
    }

    /// A hook's note TEXT (from SOURCE, `rule:ID` or `plugin:NAME@…`) under STEP: a `note` entry of the transcript.
    pub fn hook_note(self: &Arc<Self>, step: Option<i64>, source: Option<String>, text: String) {
        let mut rest = Map::new();
        rest.insert("text".into(), json!(text));
        if let Some(s) = step {
            rest.insert("step".into(), json!(s));
        }
        if let Some(s) = source {
            rest.insert("source".into(), json!(s));
        }
        lock(&self.state).push(EntryType::Note, rest);
        self.changed();
    }

    /// The `before-tool` hooks at the seam, for the request TOOL that `classify` read as ACTION with FACTS during
    /// TURN (design addendum §4.1, "The seam, step by step"):
    /// - a hub tool's step is hooked at its server, not here (its row says so);
    /// - nothing subscribed: today's seam ([`SeamHooks::Today`]: no `dry`, no row);
    /// - else the matrix's `dry` (the settings read again first): Never refuses with no hook run; on Allow or Ask
    ///   the hooks run. A deny answers the reject option and makes no card; a turn cancelled meanwhile answers
    ///   `cancelled`; a `dry` Allow answers Allow with no `decide`; a `dry` Ask goes to `decide`.
    async fn seam_hooks(
        self: &Arc<Self>,
        tool: Option<&Value>,
        action: Action,
        facts: &runstav::methods::matrix::Facts,
        options: &[(String, String)],
        turn: u64,
    ) -> SeamHooks {
        use crate::hook_points::{self as points, At};
        let Some(front) = self.front() else {
            return SeamHooks::Today;
        };
        let call = self.tool_call_info(tool);
        let own = tool.is_some_and(|t| t.get(hub_call::MARK).is_some());
        if own || (call.kind == "other" && points::hub_tool_name(call.name.as_deref())) {
            // only the seam's row that says so: the step's hooks run (or refuse it) at the hub's server
            match self.hook_site(At::Seam).await {
                Ok(site) => points::hub_tool_at_the_seam(&front, &site, &call).await,
                Err(e) => {
                    tracing::warn!(sid = %self.id, "a hub tool's seam row is not written: {e}")
                }
            }
            return SeamHooks::Today;
        }
        let site = match self.hook_site(At::Seam).await {
            Ok(site) => site,
            Err(e) => {
                let why = self.hooks_unread(call.step_name(), &e);
                self.steer_in(Out::relayed(why));
                return SeamHooks::Answer(pick_reject(options));
            }
        };
        let links = points::root_links(site.root.as_deref()).await;
        let Some(prepared) = points::prepare(front.plugins(), &site, &call, links.as_deref())
        else {
            return SeamHooks::Today;
        };
        let verdict = self.dry_verdict(action, facts).await;
        if verdict == runstav::methods::matrix::Verdict::Never {
            return SeamHooks::Answer(pick_reject(options));
        }
        let cell = norn::matrix::Cell {
            verdict,
            limit: None,
        };
        let out = points::run(&front, &site, &call, prepared, Some(cell)).await;
        if !lock(&self.state).core().asks_in(turn) {
            return SeamHooks::Answer(None);
        }
        match out.decision {
            norn::hooks::Decision::Deny(_) => SeamHooks::Answer(pick_reject(options)),
            norn::hooks::Decision::Proceed { .. } if pick_allow(options).is_some() => {
                SeamHooks::Answer(pick_allow(options))
            }
            _ => SeamHooks::Decide,
        }
    }

    /// What the matrix says of ACTION with FACTS for this session, with no card.
    async fn dry_verdict(
        &self,
        action: Action,
        facts: &runstav::methods::matrix::Facts,
    ) -> runstav::methods::matrix::Verdict {
        self.gate.refresh_from(&self.settings);
        let ctx = ActionCtx {
            facts: facts.clone(),
            ..ActionCtx::of_session(&self.scopes, &self.id)
        };
        let (g, who, at) = (self.gate.clone(), self.who(), now());
        // a store that fails asks the user, as `decide` does
        self.writer
            .db
            .read(move |c| Ok(g.dry(c, &who, action, &ctx, at).verdict))
            .await
            .unwrap_or(runstav::methods::matrix::Verdict::Ask)
    }

    /// First call for decision-log version V: true (the gate tells the agent once per version).
    pub fn gate_told(&self, v: u64) -> bool {
        self.gated.swap(v, Ordering::AcqRel) != v
    }

    /// A job this session started runs: when its turn ends the session waits for it (no model request).
    pub fn has_jobs(&self) -> bool {
        !self.job_ids().is_empty()
    }

    /// The jobs this session started that wait or run, by id: the hub's job store as the jobs port reads it (none
    /// before the hub is bound).
    fn job_ids(&self) -> Vec<String> {
        self.front()
            .map(|f| running_ids(f.jobs(), &self.id))
            .unwrap_or_default()
    }

    /// Closed on purpose (idle on a job, a swap that never came): the agent's process is gone, a wake or a send
    /// brings it back.
    pub fn is_closed(&self) -> bool {
        matches!(self.cell.life(), life::Life::Closed { .. })
    }

    fn setting_u64(&self, name: &str, default: u64) -> u64 {
        cell::setting_u64(&self.settings, name, default)
    }

    /// The agent waited on a running job (a `job_result` or `job_log` of it, a sleep loop): refused.  After
    /// `agents-wait-refusals` of them in one turn the turn is cancelled by the hub's own Stop ([`TurnEvent::HubStop`],
    /// the one owner of this limit: the supervisor has no rule for it, as its pause only the user could lift):
    /// the queue is held for the hub until the job's result (the wake) lifts it and prompts the session again.
    pub fn refuse_wait(self: &Arc<Self>) -> u32 {
        let n = self.wait_refusals.fetch_add(1, Ordering::Relaxed) + 1;
        if u64::from(n) >= self.setting_u64("agents.wait-refusals", 3) {
            self.hub_stop_turn();
        }
        n
    }

    /// The hub's own Stop of the turn running ([`TurnEvent::HubStop`]); none runs: nothing.
    fn hub_stop_turn(self: &Arc<Self>) {
        if life::process(&self.cell.life()).is_some() {
            self.turn_event(TurnEvent::HubStop);
        }
    }

    /// The machine the session's process runs on: `work::machines::LOCAL` (the hub's own) from the start.
    pub fn machine(&self) -> String {
        lock(&self.machine).clone()
    }

    /// Say where the session's process runs (a machine of the registry): the steps written from now on carry it
    /// (`Step.machine`).  The hub's own machine until a placement says otherwise.
    pub fn set_machine(&self, machine: &str) {
        *lock(&self.machine) = machine.to_owned();
    }

    /// What its agent answered to `initialize` (`agentCapabilities`).
    #[cfg_attr(not(test), allow(dead_code, reason = "read by the rewind"))]
    pub fn capabilities(&self) -> Option<&Value> {
        self.capabilities.as_ref()
    }

    /// Its conversation is about to be swapped (a rewind): the running turn is cancelled and cut off, a prompt that
    /// has not reached the agent goes back to the queue, and the queue is kept on disk for the session that follows.
    #[cfg_attr(not(test), allow(dead_code, reason = "called by the rewind"))]
    pub fn detach(self: &Arc<Self>) {
        self.turn_event(TurnEvent::Detach);
    }

    /// Its new conversation is live (a rewind's): TOLD first, then the queue as the swap kept it.  Also a revert's
    /// that stopped before anything changed: the same conversation goes on.
    pub fn reattach(self: &Arc<Self>, told: Option<Out>) {
        self.turn_event(TurnEvent::Reattach { told });
    }

    /// Its process closed on purpose while it waits on a job (`agents.close-idle-after`; `session/close` where the
    /// agent has it): `Closed` in the row, the queue kept there; a wake or a send resumes it.
    pub async fn close_now(self: &Arc<Self>) {
        let ev = life::Event::Close(life::CloseWhy::IdleOnJob);
        self.cell
            .leave(ev, cell::By::Process(self), Going::Closed)
            .await;
    }

    /// The close TIMER ([`life::Timer::CloseIdle`]) is due: the process closes if it has been idle on its job since the
    /// timer was armed ([`life::transition`] decides).
    pub(super) async fn close_due(self: &Arc<Self>, timer: life::Timer) {
        let ev = life::Event::Due(timer);
        self.cell
            .leave(ev, cell::By::Process(self), Going::Closed)
            .await;
    }

    /// Its conversation is swapped (SWAP): the process is cut off (`Detached` in the row, its deadline armed) and
    /// closed with what is bound to it; the swap's new launch goes on from the row ([`Session::reattach_row`]).
    pub(super) async fn detach_for_swap(self: &Arc<Self>, swap: life::SwapKind) {
        let ev = life::Event::Detach(swap);
        self.cell
            .leave(ev, cell::By::Process(self), Going::Closed)
            .await;
    }

    /// The swap's new conversation launches: the row `Resuming` under a new epoch, written before the launch; that
    /// epoch ([`SessionCell::run_launch`] runs it).  None when the row is not waiting on a swap.
    pub(super) async fn reattach_row(self: &Arc<Self>) -> Option<u64> {
        let fx = self.cell.apply(life::Event::Reattach);
        self.commit().await;
        life::launch_epoch(&fx)
    }

    /// The session ends by EV (a stop, a kill, a lock broken), its process going as GOING: the row a tombstone, and
    /// both cleanup lists run.  A session that does not end by it (a Stop of a running turn) is left to its core.
    pub async fn end_by(self: &Arc<Self>, ev: life::Event, going: Going) {
        // a lock broken is the process's own; a stop and a kill go to whichever process serves the session
        let by = match ev {
            life::Event::LockBroken(_) => cell::By::Process(self),
            _ => cell::By::Door,
        };
        self.cell.leave(ev, by, going).await;
    }
}

pub async fn list(f: &dyn Host, c: &Caller, _: Empty) -> Result<serde_json::Value, Error> {
    Ok(f.agent_hub().list(c))
}

pub async fn start(f: &dyn Host, c: &Caller, p: StartParams) -> Result<Started, Error> {
    let hub = f.agent_hub();
    let request = p.request.as_ref().map(|r| r.0.clone());
    let message = p.message.as_ref().map(|m| m.as_str().to_string());
    // a start asked twice (its answer was lost) makes one session and sends its message once
    let _claim = match &request {
        Some(r) => Some(hub.list.claim_start(r).await),
        None => None,
    };
    if let (Some(r), Some(db)) = (&request, hub.db())
        && let Some((id, name)) = store::by_start_request(db, r).await.map_err(internal)?
    {
        first_message(f, &id, message, request.as_deref()).await;
        return Ok(Started { id, name });
    }
    let started = hub.start(f, p, c).await?;
    first_message(f, &started.id, message, request.as_deref()).await;
    Ok(started)
}

/// The first message of the session ID that a start asked with REQUEST: the session takes it, or its row keeps it as a
/// message that was not sent ([`life::Event::NotTaken`]); a session that has it already takes none.
async fn first_message(f: &dyn Host, id: &str, message: Option<String>, request: Option<&str>) {
    let Some(text) = message else { return };
    let request = format!("start:{}", request.unwrap_or(id));
    let item = Queued::new(Out::user(text), Origin::User).requested_as(Some(request.clone()));
    let hub = f.agent_hub();
    let sent = match hub.cell(f, id).await {
        Ok(cell) => {
            let sent = cell.send(f, item.clone(), false).await;
            // a session that could not be brought back for it has it in its queue
            if cell.took(&request) {
                if let Err(e) = sent {
                    tracing::warn!(sid = id, "the first message waits: {}", e.message);
                }
                return;
            }
            sent.map(drop)
        }
        Err(e) => Err(e),
    };
    if let Err(e) = sent {
        tracing::warn!(sid = id, "the first message not sent: {}", e.message);
    }
    if let Err(e) = keep_unsent(hub, id, item).await {
        tracing::error!(sid = id, "the first message not kept: {e}");
    }
    hub.list.changed([id.to_owned()]);
}

/// ITEM, which no process of session ID took, in the session's row: through its cell, else (an ended session has none)
/// in the stored row.
async fn keep_unsent(hub: &super::Hub, id: &str, item: Queued) -> Result<(), urdr::Error> {
    let ev = life::Event::NotTaken { item };
    if let Ok(cell) = hub.find_cell(id) {
        cell.apply(ev);
        cell.commit(None).await;
        return Ok(());
    }
    let Some(db) = hub.db() else { return Ok(()) };
    let Some(mut row) = store::read(db, id).await? else {
        return Ok(());
    };
    let before = row.rev;
    let mut core = life::core_of(&row);
    life::transition(&mut row, &mut core, ev, now_ms(), &life::Policy::default());
    if row.rev != before {
        store::write(db, id, &row, None).await?;
    }
    Ok(())
}

pub async fn get(
    f: &dyn Host,
    _: &Caller,
    p: runstav::methods::agents::GetParams,
) -> Result<Transcript, Error> {
    f.agent_hub()
        .get_page(p.id.as_str(), p.limit, p.cursor.as_ref())
}

/// The user's prompt: a turn while idle, else queued (or steered); it never cancels.  With `if_free` it is a turn or
/// nothing: a session that is busy, paused, holding a queue or closed on a job answers `false` and is left as it was.
/// What the agent is told for an `ask` (`agents/send` with `intent: "ask"`): answer only.
const ASK_INSTRUCTION: &str = "This message is a question. Answer it only: do not change your plan, and do not create, edit or delete any file or run anything that changes state.";

/// TEXT as the provider gets it for INTENT: the instruction before an ask, the text itself for a steer.
pub fn text_for_intent(text: &str, intent: Option<SendIntent>) -> String {
    match intent {
        Some(SendIntent::Ask) => format!("{ASK_INSTRUCTION}\n\n{text}"),
        _ => text.to_string(),
    }
}

#[cfg(test)]
mod intent_tests {
    use super::*;

    #[test]
    fn an_ask_carries_the_answer_only_instruction_and_a_steer_does_not() {
        let ask = text_for_intent("why this file?", Some(SendIntent::Ask));
        assert!(ask.starts_with(ASK_INSTRUCTION), "{ask}");
        assert!(ask.ends_with("\n\nwhy this file?"), "{ask}");
        assert!(ask.contains("do not change your plan"), "{ask}");
        for intent in [None, Some(SendIntent::Steer)] {
            assert_eq!(text_for_intent("go on", intent), "go on");
        }
    }
}

pub async fn send(f: &dyn Host, c: &Caller, p: SendParams) -> Result<bool, Error> {
    if c.class != Class::User {
        return Err(refuse("only the user sends a message here"));
    }
    let mut text = text_for_intent(p.text.as_str(), p.intent);
    let cell = f.agent_hub().cell(f, p.id.as_str()).await?;
    // what the user undid since the last message goes before it; told once, and only when the message is taken
    let operations = f.edit_history().and_then(|h| h.operations());
    let mut telling = Vec::new();
    if let Some(operations) = &operations {
        // what a message told is written with it: an entry that a stop left behind goes now
        operations.sent(p.id.as_str(), cell.told_entries()).await;
        if let Some((entries, note)) = operations.note(f, p.id.as_str()).await {
            telling = entries;
            text = format!("{note}\n\n{text}");
        }
    }
    // the one door: a process that runs takes it (queued or steered as its mode says); else the row keeps it and the
    // session is resumed for it (one launch, however many doors ask); with `if_free` only a free session takes it
    let item = Queued::new(Out::user(text), Origin::User)
        .requested_as(p.request.map(|r| r.into_inner()))
        .telling(telling.clone());
    let taken = cell.send(f, item, p.if_free == Some(true)).await?;
    if let Some(operations) = operations
        && taken
        && !telling.is_empty()
    {
        operations.sent(p.id.as_str(), telling).await;
    }
    Ok(taken)
}

pub async fn stop(f: &dyn Host, _: &Caller, p: StopParams) -> Result<bool, Error> {
    // of one turn: nothing else is stopped or ended, also when that turn is over
    if let Some(turn) = p.turn {
        let stopped = f.agent_hub().stop_one_turn(p.id.as_str(), turn)?;
        if stopped {
            f.say().stopped(p.id.as_str());
        }
        return Ok(stopped);
    }
    // a planning session's planning stops with it (Say it)
    f.say().stopped(p.id.as_str());
    // a turn running is cancelled (the session stays); any other session ends, with what is bound to it
    f.agent_hub().stop(p.id.as_str()).await
}

/// `agents/resume`: a session whose agent exited (or that was closed on a job) starts its agent again on the same
/// transcript; so does one that ended; one whose process runs is left as it is.
pub async fn resume(f: &dyn Host, c: &Caller, p: ById) -> Result<bool, Error> {
    if c.class != Class::User {
        return Err(refuse("only the user resumes a session here"));
    }
    crate::agents_list::reopen(f, p.id.as_str()).await?;
    resume_closed(f.agent_hub(), f, p.id.as_str()).await?;
    Ok(true)
}

/// `agents/entries/subscribe`: the caller's connection gets the session's entries from now on.
pub fn entries_subscribe(
    f: &dyn Host,
    c: &Caller,
    p: runstav::methods::agents::SessionRef,
) -> Result<runstav::methods::agents::EntriesSubscribed, Error> {
    let s = f.agent_hub().find_process(p.session.as_str())?;
    Ok(runstav::methods::agents::EntriesSubscribed {
        seq: s.subscribe_entries(c.conn_id),
    })
}

/// `agents/entries/unsubscribe`.
pub fn entries_unsubscribe(
    f: &dyn Host,
    c: &Caller,
    p: runstav::methods::agents::SessionRef,
) -> Result<bool, Error> {
    f.editors()
        .unsubscribe_entries(p.session.as_str(), c.conn_id);
    Ok(true)
}

/// `agents/tool-input`: a tool call's raw input, capped.
pub fn tool_input(
    f: &dyn Host,
    _: &Caller,
    p: runstav::methods::agents::ToolInputParams,
) -> Result<runstav::methods::agents::ToolInput, Error> {
    let s = f.agent_hub().find_process(p.session.as_str())?;
    let (raw_input, truncated) = s
        .tool_input(&p.tool_call)
        .ok_or_else(|| invalid("tool_call", "a tool call of this session with a raw input"))?;
    Ok(runstav::methods::agents::ToolInput {
        raw_input,
        truncated,
    })
}

/// `agents/wheel/take`: the user takes the session's wheel.
pub async fn wheel_take(f: &dyn Host, c: &Caller, p: ById) -> Result<bool, Error> {
    if c.class != Class::User {
        return Err(refuse("only the user takes an agent's wheel"));
    }
    f.agent_hub()
        .find_cell(p.id.as_str())?
        .serving()
        .await?
        .wheel_take()
        .await?;
    Ok(true)
}

/// `agents/wheel/give`: the user gives the session's wheel back.
pub async fn wheel_give(f: &dyn Host, c: &Caller, p: ById) -> Result<bool, Error> {
    if c.class != Class::User {
        return Err(refuse("only the user gives an agent's wheel back"));
    }
    // a restarted session is held before its process is up: the give waits for the resume under way
    f.agent_hub()
        .find_cell(p.id.as_str())?
        .serving()
        .await?
        .wheel_give()
        .await?;
    Ok(true)
}

/// `agents/wheel/saved`: the editor's answer to `wheel-save`.
pub fn wheel_saved(f: &dyn Host, _: &Caller, p: WheelSaved) -> Result<bool, Error> {
    let unsaved = p.unsaved.iter().map(|a| a.as_str().to_string()).collect();
    Ok(f.editors().wheel_saved(p.req, unsaved))
}

/// `agents/pair`: the user turns pair mode on or off for a chat in a project.
pub async fn pair(
    f: &dyn Host,
    c: &Caller,
    p: runstav::methods::pair::PairToggle,
) -> Result<bool, Error> {
    if c.class != Class::User {
        return Err(refuse("only the user turns pair mode on or off"));
    }
    f.agent_hub()
        .find_process(p.id.as_str())?
        .pair_toggle(p.on)
        .await?;
    Ok(true)
}

/// `agents/tool-output`: a range of a tool call's output, at most a page.
pub fn tool_output(
    f: &dyn Host,
    _: &Caller,
    p: runstav::methods::agents::ToolOutputParams,
) -> Result<runstav::methods::agents::ToolOutput, Error> {
    let s = f.agent_hub().find_process(p.id.as_str())?;
    let page = s
        .tool_output(&p.tool_call, p.from, p.to)
        .ok_or_else(|| invalid("tool_call", "a tool call of this session"))?;
    Ok(runstav::methods::agents::ToolOutput {
        text: page.text,
        total_bytes: page.total_bytes,
        truncated: page.truncated,
    })
}

/// `agents/pause`: the turn is cancelled once the tool call running now completes.
pub fn pause(f: &dyn Host, _: &Caller, p: ById) -> Result<bool, Error> {
    f.agent_hub()
        .cancel_after_tool(p.id.as_str(), HoldSource::User)?;
    Ok(true)
}

pub async fn kill(f: &dyn Host, _: &Caller, p: ById) -> Result<bool, Error> {
    f.say().stopped(p.id.as_str());
    f.agent_hub().kill(p.id.as_str()).await
}

/// Session SID's process is gone: it has no current ask any more (the workers it started keep theirs), and it is in no
/// file now.
async fn asks_gone(f: &dyn Host, sid: &str) {
    f.asks()
        .handle()
        .send(crate::work::asks::AskEv::SessionGone {
            session: sid.to_string(),
        });
    f.presence()
        .apply(crate::work::presence::PresenceEv::SessionEnd {
            session: sid.to_string(),
        });
    f.traces().end_async(sid).await;
}

/// The sessions the hub recorded, with their folders (the presence model's rebuild at start).
pub async fn recorded(hub: &super::Hub) -> Vec<(String, PathBuf)> {
    read_rows(hub, None)
        .await
        .into_iter()
        .map(|r| (r.0, PathBuf::from(r.4)))
        .collect()
}

pub async fn permission(f: &dyn Host, c: &Caller, p: PermissionParams) -> Result<bool, Error> {
    f.agent_hub()
        .permission(
            c,
            p.id.as_str(),
            &p.request,
            p.option.as_ref().map(|o| o.as_str()),
        )
        .await
}

pub async fn do_op(f: &dyn Host, c: &Caller, p: DoParams) -> Result<bool, Error> {
    f.agent_hub().do_op(c, p).await
}

/// How long a move waits for the tool running now to finish before it cancels the turn.
const MOVE_WAIT: Duration = Duration::from_secs(60);

pub async fn move_to(f: &dyn Host, c: &Caller, p: MoveParams) -> Result<Started, Error> {
    if c.class != Class::User {
        return Err(refuse("only the user moves a session here"));
    }
    move_session(f, c, p.id.as_str(), p.profile.as_str()).await
}

/// What is keyed by a worker's session id follows it to NEW: the runner's scope (plan, project) for timeline steps, the
/// budget chain and the gateway's job binding, and the task claim (so the runner sees a live agent on the task and
/// starts no second worker).  The gateway registration itself is made by the new session's launch (an `:ai` profile).
/// Called with both sessions running, before the old one stops.
pub async fn rekey(front: &dyn Host, old: &Session, new: &str) {
    let scope = front.runs().scope_of(&old.id);
    if let Some((plan, project)) = &scope {
        front.runs().set_scope(new, plan.clone(), project.clone());
    }
    // the new session counts toward what the old one did (its task, run, plan and up), and the gateway books its
    // job under it
    front
        .budgets()
        .rekey(&scope_of(old.role(), &old.id), &scope_of(old.role(), new));
    if let Some(task) = old.task.clone() {
        let (tid, new) = (task, new.to_owned());
        let r = front
            .writer()
            .write(&crate::runner::service(), "agents/move", move |tx| {
                use norn::write::tasks::{entity_id, force_status};
                let missing =
                    |e: urdr::SqliteError| norn::store::CoordError::Refused(e.to_string());
                let status = urdr::graph::entity::by_id(tx.sql(), &entity_id(&tid))
                    .map_err(missing)?
                    .and_then(|e| e.status);
                match status.as_deref() {
                    Some(st @ ("claimed" | "running" | "needs-input")) => {
                        force_status(tx, &tid, st, Some(&new), now()).map(|_| ())
                    }
                    _ => Ok(()),
                }
            })
            .await;
        if let Err(e) = r {
            tracing::warn!(sid = old.id, "task claim not moved: {e}");
        }
    }
}

/// Run REKEY to its end, then FIRST: a moved worker's first prompt waits for its re-keying (grants, claim, scope).
async fn rekey_then<T>(
    rekey: impl std::future::Future<Output = ()>,
    first: impl FnOnce() -> T,
) -> T {
    rekey.await;
    first()
}

/// Waits up to WITHIN for OLD's turn to end, on the session's own changes (LIFE): `Elapsed` when we stopped waiting
/// (the turn may still run; the caller asks it to stop).
async fn turn_ends(
    old: &Session,
    life: &mut tokio::sync::watch::Receiver<u64>,
    within: Duration,
) -> Result<(), stund::Elapsed> {
    crate::clock::timeout(within, async {
        while old.status() == SessionStatus::Busy {
            if life.changed().await.is_err() {
                break;
            }
        }
    })
    .await
}

/// Session ID continues on PROFILE (Task 26): the old one stops after the tool running now, a new one starts in the
/// same worktree and is prompted with the summary handoff, the old one's entity `relates` to the new one and the
/// old one ends.  Who may call it is the caller's to decide (the user's `agents/move`; a manager's `agent_move`
/// through the matrix).
pub async fn move_session(
    front: &dyn Host,
    caller: &Caller,
    id: &str,
    profile: &str,
) -> Result<Started, Error> {
    let hub = &front.agent_hub();
    let old = hub.find_process(id)?;
    front.refresh_settings().await;
    if find_profile(front, profile).is_none() {
        return Err(invalid("profile", format!("no agent profile {profile:?}")));
    }
    if old.role() == Role::Manager {
        return Err(refuse("a manager is not moved; it is rotated"));
    }
    // stop after the current tool, then wait for the turn to end (a turn that will not is cancelled)
    hub.cancel_after_tool(id, HoldSource::Move)?;
    // (waiting on the session's own changes, not looking again on a timer)
    let mut life = old.cell().watch();
    if turn_ends(&old, &mut life, MOVE_WAIT).await.is_err() {
        old.stop_turn();
        if turn_ends(&old, &mut life, Duration::from_millis(500))
            .await
            .is_err()
        {
            tracing::debug!(id, "the stopped turn is still ending");
        }
    }
    let (text, records) =
        super::handoff::summary(front, id, &old.cwd, old.task.as_deref(), None).await;
    let start: StartParams = serde_json::from_value(json!({
        "profile": profile,
        "cwd": old.cwd,
        "task": old.task,
        "job": old.job,
        "role": old.role(),
    }))
    .map_err(|e| invalid("profile", e.to_string()))?;
    let user = Caller {
        class: Class::User,
        ..caller.clone()
    };
    // the new session keeps the old one's manager: its budget chain, and its delegation, which is on the new id
    // before the new session starts (a manager's worker stays under it, whatever the new profile's defaults are)
    let new = new_sid()?;
    if old.parent().is_some() {
        crate::manager::move_delegation(front, &old.id, &new).await;
    }
    let parent = old.parent().map(str::to_owned);
    let started = match open_as(hub, front, start, &user, parent, Some(new.clone())).await {
        Ok(s) => s,
        Err(e) => {
            front.matrix().drop_delegation(&new);
            if let Some(db) = hub.db() {
                delete_row(db, &new).await;
            }
            return Err(e);
        }
    };
    // nothing prompts the new session before everything keyed by the old sid is on the new one
    let facts = stjorn::cleared::Facts {
        records,
        ..Default::default()
    };
    let out = stjorn::cleared::judged(front, facts, text).await;
    if out.is_none() {
        stjorn::cleared::held_card(front, &started.id).await;
    }
    rekey_then(rekey(front, &old, &started.id), || match out {
        Some(out) => hub.prompt(&started.id, out, Origin::Hub),
        None => Ok(()),
    })
    .await?;
    let (from, to) = (format!("session:{id}"), format!("session:{}", started.id));
    let linked = front
        .writer()
        .write(caller, "agents/move", move |tx| {
            use urdr::graph::entity;
            let refused =
                |e: urdr::graph::WriteError| norn::store::CoordError::Refused(e.to_string());
            let missing = |e: urdr::SqliteError| norn::store::CoordError::Refused(e.to_string());
            let a = entity::by_id(tx.sql(), &from).map_err(missing)?;
            let b = entity::by_id(tx.sql(), &to).map_err(missing)?;
            if let (Some(a), Some(b)) = (a, b) {
                norn::recorded::link(tx, a.n, "relates", b.n, entity::Origin::Recorded, None)
                    .map_err(refused)?;
            }
            Ok(())
        })
        .await;
    if let Err(e) = linked {
        tracing::warn!(id, "moved session not linked: {e}");
    }
    stop(
        front,
        caller,
        StopParams {
            id: runstav::types::Id::new(id).map_err(|_| invalid("id", "bad id"))?,
            turn: None,
        },
    )
    .await?;
    Ok(started)
}

/// The fuzz target `acp_update`'s entry (feature `fuzzing`): every one of UPDATES, in order, through the session's
/// reducer as the agent's `session/update` JSON; each counts once, and nothing may panic.
#[cfg(feature = "fuzzing")]
pub fn fuzz_apply(updates: &[Value]) {
    let mut st = State::with_core(Arc::new(Mutex::new(TurnCore::new())));
    for u in updates {
        st.apply(u);
    }
    assert_eq!(st.seq, updates.len() as u64);
}

/// The fuzz target `drgnx_context`'s entry (feature `fuzzing`): PARAMS as an agent's `_drgnx/context` notification
/// and as its `_drgnx/before_tool` request, from a session `s1` that offers both features. Nothing may panic; a
/// breakdown that is taken respects the bounds (at most 8 parts, 200 items each, a message within 256 KiB) and
/// survives a round trip; a message from another session is never taken.
#[cfg(feature = "fuzzing")]
pub fn fuzz_context(params: &Value) {
    let features = ["context".to_owned(), "before-tool".to_owned()];
    if let Ok(ctx) = panel::check_context(&features, "s1", "_drgnx/context", params.clone()) {
        assert!(params.to_string().len() <= 256 * 1024);
        assert_eq!(params.get("sessionId"), Some(&Value::from("s1")));
        assert!(ctx.parts.len() <= 8);
        let again = serde_json::to_value(&ctx).expect("a taken breakdown encodes");
        let mut back = again.clone();
        back["sessionId"] = Value::from("s1");
        assert_eq!(
            panel::check_context(&features, "s1", "_drgnx/context", back).ok(),
            Some(ctx)
        );
    }
    if let Ok(call) =
        panel::check_before_tool(&features, "s1", "_drgnx/before_tool", params.clone())
    {
        assert_eq!(params.get("sessionId"), Some(&Value::from("s1")));
        assert!(call.is_object());
    }
    if params.get("sessionId") != Some(&Value::from("s2")) {
        assert!(panel::check_context(&features, "s2", "_drgnx/context", params.clone()).is_err());
    }
}

#[cfg(test)]
mod tests;
