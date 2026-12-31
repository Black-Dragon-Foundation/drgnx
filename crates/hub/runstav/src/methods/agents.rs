//! Agent sessions the hub holds, and their records 2 shapes (`core/drgnx-records.el`: `drgnx-records-session`,
//! `drgnx-records-entry`).

use super::graph::ParsedId;
use super::hub::EnvVar;
use super::matrix::Role;
use super::{Empty, invalid, method};
use crate::registry::Method;
use crate::types::{AbsPath, Bounded, Cursor, Id, Prompt, RequestId, TaskRef, null_as_empty};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SessionStatus {
    Starting,
    Idle,
    Busy,
    /// Waiting on a job it started (no model request until the wake).
    Waiting,
    Exited,
}

/// Whether a session's traffic goes through the gateway.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Via {
    Gateway,
    Direct,
}

/// What a message sent while the session works does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Queue,
    Steer,
    Interrupt,
}

/// A JSON-RPC id, as the agent chose it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(untagged)]
pub enum RpcId {
    Int(i64),
    Str(String),
}

/// A permission request the agent waits on.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Permission {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<RpcId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<Value>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub options: Vec<Value>,
}

/// A write held for the user's review.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Review {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<RpcId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Usage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<Value>,
}

/// What an editor mirrors of a session, everything but its transcript.  A `service` or `agent` caller of
/// `agents/list` gets only `{id, name, job, task}`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Snapshot {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<SessionStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<Via>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<Mode>,
    /// Messages waiting for the turn to end.
    #[serde(default, deserialize_with = "null_as_empty")]
    pub queue: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused: Option<bool>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub permissions: Vec<Permission>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub reviews: Vec<Review>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub commands: Vec<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<Value>,
    /// Who the agent said it is when it initialized: `{name, version, authMethods, proto}` (`authMethods` as the agent
    /// listed them, each with its `id` and `name`).  None for a session with no process.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<Value>,
    /// What the agent reported of the session's setup, in the shape of ACP's answer that opens a session: `modes`
    /// (`currentModeId` as of its last `current_mode_update`, and `availableModes`), `models` (`currentModelId`,
    /// `availableModels`) and `configOptions` (each option with its `currentValue`, as the agent last sent them: a
    /// model, a thinking level).  None when it reported none of them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<Value>,
    /// What the agent said of the session itself in its `session_info_update`s: `title`, `updatedAt` and `_meta`.
    /// None until it sends one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub info: Option<Value>,
    /// The agent process's exit status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr: Option<String>,
    #[serde(
        rename = "entries-count",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub entries_count: Option<u64>,
    /// How many turns this hub process has started for the session: an editor that saw the count rise and no `busy`
    /// knows whole turns went by between two snapshots (a turn can be shorter than the update throttle).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turns: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enforced: Option<bool>,
    /// Why the provider's lock is not enforced (shown "not enforced").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enforced_why: Option<String>,
    /// Why a session whose `browser` cell allows the agent browser started without it, and the fix (a host that
    /// cannot give one: no full sandbox tier, Landlock below ABI 9, no browser found).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_why: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<Role>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// The manager session that started it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// A brainstorm's topic note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    /// The job it waits on.
    #[serde(
        rename = "waiting-on",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub waiting_on: Option<String>,
    /// Which tool kinds the `before-tool` hooks of its plugin set at start see, and how (none: nothing subscribes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hooked: Option<Hooked>,
    /// The plugins that run for the session differ from the ones it started with: abilities are fixed when the agent
    /// starts, so a new set reaches it only through a new session.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub plugins_changed: bool,
    /// What its agent's `_drgnx/panel` extension offers, and the context breakdown it sent last (none: the agent
    /// offers nothing; an editor hides the actions).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel: Option<Panel>,
    /// Its place among its workspace's live agents (1, 2, …; kept for its life): each display's colour and mark come
    /// from it. Absent once it has ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ordinal: Option<u32>,
    /// Its name, unique in its workspace: the model's short name, numbered from the second agent of that model on
    /// ("Opus", "Opus 2").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    /// The handle's short form for badges ("O", "O2").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monogram: Option<String>,
    /// The hub's time of its latest update (seconds since the epoch): which identity a display reuses past its
    /// capacity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_active: Option<f64>,
    /// A paired chat whose writes of one file were refused twice within a minute: it waits for the user (or asks)
    /// until a write of that file applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting: Option<Waiting>,
    /// A chat in a project: whether pair mode is on for it (its edits of your checkout go through the editor).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paired: Option<bool>,
    /// Who holds the session's wheel (`user`, from `agents/wheel/take` until the give): the agent stops after its
    /// step and nothing of it is written until the wheel is given back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_by: Option<String>,
    /// The model it uses, as its agent reported it when the session opened and as each accepted switch changed it
    /// (none: the agent reported none).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The MCP servers the hub gave it at its start: the coordination tools (`drgnx`), the search tool
    /// (`drgnx-search`) and the plugins' abilities (`drgnx-plugins`).
    #[serde(
        default,
        deserialize_with = "null_as_empty",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub mcp: Vec<String>,
    /// What runs in the background of the session now (ACP v2's list: terminals, tool calls that outlive their turn,
    /// child sessions; and the hub's own jobs).  None: the agent does not report it (a v1 agent never does): not "nothing".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background: Option<Vec<BackgroundItem>>,
    /// The last background items that ended (at most 20), the newest last: each with how it ended.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub background_ended: Vec<BackgroundItem>,
    /// The turns the agent started by itself after an item ended (the last 20): the turn's first entry and the item that
    /// woke it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub caused: Vec<BackgroundCause>,
    /// The ACP version its agent speaks (`v1` or `v2`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proto: Option<String>,
    /// Why a profile that asked for ACP v2 got v1: `rejected: MESSAGE` (the agent answered the v2 `initialize` with an
    /// error and was asked again as v1 on the same connection) or `exited: WHY` (it exited at the v2 `initialize` and
    /// was started again as v1).  Absent: no fallback (the agent answered 1, or v2 was not asked).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub v2_fallback: Option<String>,
    /// The writing style the session runs (the one it started with, or its process started with after a resume), and
    /// how it reached the agent.  Absent: no style.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<SessionStyle>,
    /// When it entered its current state (seconds since the epoch), as its row keeps it: the same after a hub restart
    /// that keeps the state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<f64>,
    /// Why it ended, once it has (its row is a tombstone then): the last snapshot an editor gets of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<Ended>,
    /// Why it has no agent process while it lives on: closed on purpose, and a wake or a send brings it back.  Absent
    /// while a process runs (and once it has ended).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed: Option<Closed>,
}

/// The writing style a session runs (`ai.writing-style`, docs/guide/writing-style.md).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionStyle {
    /// The style's name.
    pub name: String,
    /// How the style reached the agent: `system-prompt` (the ACP field), `meta` (`_meta.systemPrompt`, an adapter with no
    /// `systemPrompt`), `file` (a read-only instruction file the CLI reads), `overlay` (the CLI's boot overlay) or
    /// `first-prompt` (a block before the session's first prompt: the CLI has no standing instruction the hub can set).
    pub via: String,
    /// Claude Code's subagents got the style too (`extraArgs`, as the adapter forwards it).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub subagents: bool,
}

/// Why a live session has no agent process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Closed {
    /// Idle on a job it started, past `agents.close-idle-after`: the job's end wakes it.
    IdleOnJob,
    /// A conversation swap whose new conversation never came.
    Detached,
}

/// Why a session ended.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Ended {
    pub reason: EndedReason,
    /// What the reason names: the lock's refusal, the last launch's failure, the profile that is gone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum EndedReason {
    /// `agents/stop` with no turn running.
    UserStop,
    /// `agents/kill`.
    UserKill,
    /// Its agent switched to a mode its lock refuses.
    LockBroken,
    /// Its agent exited (`agents.after-exit = end`, or the user ended it after the exit).
    AgentExit,
    /// Its agent would not come back after its retries.
    ResumeFailed,
    /// Its agent profile is gone.
    ProfileGone,
    /// Its row could not be read back.
    Unreadable,
}

/// What woke the agent: the background item whose end came before a turn nobody asked for.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BackgroundCause {
    /// The first entry of the turn.
    pub entry: u64,
    /// The item's id and its description (the item may have left the ended list by the time the turn is shown).
    pub item: String,
    pub description: String,
}

/// What kind of background work an item is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BackgroundKind {
    /// A process: a display terminal of the agent, or one of the hub's own jobs.
    Terminal,
    /// Work without a process of its own that keeps reporting status on its tool call (a watcher, a workflow).
    ToolCall,
    /// A child session.
    Subagent,
}

/// Whether a listed item runs.  `unknown`: the agent cannot tell (never shown as running or done).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BackgroundStatus {
    Running,
    Pending,
    Paused,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BackgroundEndStatus {
    Completed,
    Failed,
    Stopped,
}

/// How a background item ended.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BackgroundEnd {
    pub status: BackgroundEndStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
}

/// One item of a session's background work.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BackgroundItem {
    pub kind: BackgroundKind,
    /// The agent's id of it (terminal id, tool call id, child session id), or the hub's job id.
    pub id: String,
    /// What it is: the command, the tool call's title, the child's title.
    pub description: String,
    /// When the hub first saw it (milliseconds since the epoch).
    pub started_ms: u64,
    /// Its last output line or progress.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<String>,
    pub status: BackgroundStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<BackgroundEnd>,
    /// The agent lets a client stop this item on its own (`capabilities.cancel`), or the hub can (its own job).
    pub can_cancel: bool,
}

/// The file (and the user's lines in it) a paired chat waits on.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Waiting {
    pub file: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<[u64; 2]>,
}

/// Where a session's wheel is: `held` once the turn the take stopped has ended, `free` once it is given back.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum WheelState {
    Held,
    Free,
}

/// `agent-wheel`: session ID's wheel is now in STATE.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentWheel {
    pub id: String,
    pub state: WheelState,
}

/// Where a huddle is: `asked` while its card waits for the user's yes (the matrix's `huddles` is ask), `open` while
/// the two agents state their positions, `agreed` or `split` once they are done (a card for the user either way),
/// `decided` once the user decided, `closed` when it ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum HuddleState {
    Asked,
    Open,
    Agreed,
    Split,
    Decided,
    Closed,
}

/// One agent's reply in a huddle: its position (agent text, quoted to the other side, never an instruction) and the
/// decision it proposes, if any.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HuddleReply {
    pub from: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposal: Option<String>,
}

/// A huddle's record (Urdr kind `huddle`, written by the hub), as `agents/huddle/get` answers it and the `huddle`
/// event carries it: the clash it is about (none: the user started it on two sessions), the two sessions, its state,
/// the replies, the proposed decision of an agreement, the user's decision, and its card.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Huddle {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    pub participants: Vec<String>,
    pub state: HuddleState,
    #[serde(default)]
    pub replies: Vec<HuddleReply>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposal: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<i64>,
}

/// `agents/huddle/start`: a huddle between two SESSIONS, or about the clash whose card has key CLASH (one of the two).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HuddleStart {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sessions: Option<Vec<Id>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clash: Option<String>,
}

/// One "Always" the user gave a session, as the hub's ledger keeps it (Urdr kind `always`, written by the hub):
/// the tool step it covers (the kind of tool call and a key made of its title), the card it was answered on, when, and
/// whether the user took it back.  A revoked grant makes the hub ask again for a matching request.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Grant {
    /// `always:SESSION:KEY`.
    pub id: String,
    pub session: String,
    /// The tool call's kind (`edit`, `execute`, …).
    pub tool: String,
    /// What the grant matches: the kind and a hash of the tool call's title.
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<i64>,
    /// Seconds since the epoch.
    pub at: f64,
    pub revoked: bool,
}

/// `agents/grants`: a session's Always grants, revoked ones included, oldest first.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Grants {
    pub grants: Vec<Grant>,
}

/// `agents/grants/revoke`: take back grant GRANT (its id) of session ID.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GrantRevoke {
    pub id: Id,
    pub grant: String,
}

/// `agents/rules/propose` and `agents/rules/try`: a command as an agent would ask it, run in FOLDER.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RuleCommand {
    pub folder: AbsPath,
    pub command: Bounded<String, 32768>,
}

/// `agents/rules/add`: the user's yes to a command. The hub derives the rules itself; ONLY_THIS keeps the exact words.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RuleAdd {
    pub folder: AbsPath,
    /// The command that the rule answers; or `files`.
    #[serde(default)]
    pub command: Option<Bounded<String, 32768>>,
    /// A file or a folder whose changes the rule answers, empty for the whole project; or `command`.
    #[serde(default)]
    pub files: Option<Bounded<String, 4096>>,
    #[serde(default)]
    pub only_this: bool,
    /// The rule also answers an agent that writes its own copy of the project.
    #[serde(default)]
    pub writes: bool,
    /// [`RuleReading::seen`] as the card showed it: a yes to files that changed since is refused.
    #[serde(default)]
    pub seen: Option<Bounded<String, 64>>,
    /// The id of a rule of this checkout that the new one takes the place of; then without `files` and `command`
    /// the hub derives the new rule from the old one.
    #[serde(default)]
    pub replace: Option<Id>,
}

/// `agents/rules/list`: the rules of the checkout that FOLDER is in.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RuleFolder {
    pub folder: AbsPath,
}

/// One part of a command, as the rules see it.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct RulePart {
    pub words: Vec<String>,
    /// It reads only the text of the part before it: it needs no rule.
    pub free: bool,
    /// The id of the rule that covers it.
    pub covered_by: Option<String>,
    /// The rule that the user can give for it, in one line.
    pub proposal: Option<String>,
    /// The proposal is these words only.
    pub exact: bool,
    /// Why it can have no rule.
    pub why: Option<String>,
}

/// The answer of `agents/rules/propose` and `agents/rules/try`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct RuleReading {
    /// Whether drgnx reads the text; false: it always asks.
    pub readable: bool,
    pub parts: Vec<RulePart>,
    /// A mark of the files behind the command now.
    pub seen: String,
    /// The command is a program with no subcommand: no rule, and the kinds that can have one.
    pub too_wide: Option<RuleWide>,
}

/// A program that is too wide for a rule, and what can have one.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct RuleWide {
    pub program: String,
    /// What a rule for the program alone would also allow.
    pub why: String,
    pub kinds: Vec<RuleKind>,
}

/// One kind of command that can have a rule.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct RuleKind {
    /// The fixed words of the rule.
    pub chips: Vec<String>,
    /// What can change, in words.
    pub holes: Vec<String>,
    /// What `agents/rules/add` takes as `command`.
    pub command: String,
}

/// `agents/rules/card`: what the card of the question REQUEST of session ID can give for more than once.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RuleAsk {
    pub id: Id,
    pub request: RequestId,
}

/// A rule that a yes on a card would give.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct RuleOffer {
    /// The rule in one line.
    pub title: String,
    /// What it covers, one sentence a line.
    pub covers: Vec<String>,
    /// Commands that it runs too, and commands that still ask.
    pub also_runs: Vec<String>,
    pub still_asks: Vec<String>,
}

/// A file or a folder that a rule of changes can be for.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct RulePlace {
    /// What `agents/rules/add` takes as `files`; empty for the whole project.
    pub path: String,
    /// The words of its button.
    pub label: String,
    /// What it covers, one sentence a line.
    pub covers: Vec<String>,
}

/// The answer of `agents/rules/card`. Nothing is stored.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct RuleCard {
    /// The name of the project's folder.
    pub project: String,
    /// The folder that `agents/rules/add` takes.
    pub folder: String,
    /// The command that `agents/rules/add` takes; none for a change of files.
    pub command: Option<String>,
    /// The rules that a yes to the command gives.
    pub rules: Vec<RuleOffer>,
    /// What the rule of only this command covers; empty when the rules cover no more than it.
    pub only_this: Vec<String>,
    /// The places of a change that a rule can be for, the narrowest first.
    pub places: Vec<RulePlace>,
    /// The place that is chosen when the card opens.
    pub place: u32,
    /// What the sandbox of the session holds; empty for a change of files.
    pub sandbox: String,
    /// Whether drgnx knows that the command runs code of the project.
    pub runs: bool,
    /// What the user has to know of the rule.
    pub notes: Vec<String>,
    /// Why no rule of the project is possible; then no rule, no place and no note.
    pub off: Option<String>,
    /// What the user allowed before, and why the question still comes.
    pub before: Option<String>,
    /// What `agents/rules/add` takes as `seen`.
    pub seen: String,
    /// How many questions about a command the user answered in this checkout in the last 7 days, and how many of them
    /// the rules of this card would have answered; and those commands, the newest first.
    #[serde(default)]
    pub asked: u32,
    #[serde(default)]
    pub covered: u32,
    #[serde(default)]
    pub commands: Vec<String>,
}

/// A rule of a project.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct ProjectRule {
    pub id: String,
    /// The rule in one line.
    pub title: String,
    /// It covers these words only.
    pub exact: bool,
    /// The checkout where the user said yes.
    pub path: String,
    /// Seconds since the epoch.
    pub at: f64,
    /// The fixed words of the rule, and what can change in words.
    pub chips: Vec<String>,
    pub holes: Vec<String>,
    /// A rule of changes of files.
    pub files: bool,
    /// Commands that it runs too, and commands that still ask.
    pub also_runs: Vec<String>,
    pub still_asks: Vec<String>,
    /// What it can do, one sentence a line.
    pub can: Vec<String>,
    /// The files that are not as at the yes: the command asks again.
    pub changed: Vec<String>,
    /// What it can be changed to; empty when there is no other choice.
    pub changes: Vec<RuleChange>,
}

/// A rule that can take the place of another: `agents/rules/add` with `replace`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct RuleChange {
    /// The words of its row.
    pub label: String,
    /// What `agents/rules/add` takes as `files`; none for a rule of commands.
    pub files: Option<String>,
    pub only_this: bool,
    /// What it covers, one sentence a line.
    pub covers: Vec<String>,
    /// It is the rule as it is now.
    pub current: bool,
}

/// The answer of `agents/rules/list` and `agents/rules/add`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct RuleList {
    pub rules: Vec<ProjectRule>,
    /// The ids of the rules that this call made.
    pub added: Vec<String>,
    /// Commands that the user said yes to again and again, which no rule answers.
    #[serde(default)]
    pub again: Vec<RuleAgain>,
    /// How many answers of the last 30 days the hub holds for this checkout (`agents/rules/forget` empties them).
    #[serde(default)]
    pub answers: u32,
    /// The days that the hub keeps them (`retention.answer-days`, 30 or more).
    #[serde(default)]
    pub days: u32,
}

/// A command that the user said yes to at least 5 times, and never no, in the last 7 days.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct RuleAgain {
    /// What `agents/rules/add` takes as `command`.
    pub command: String,
    pub times: u32,
    /// The fixed words of the rule that a yes would give, and what can change in words.
    pub chips: Vec<String>,
    pub holes: Vec<String>,
}

/// Whether the agent has a rule of its own left after a revoke. `cleared`: none, which is so of each grant now, as the
/// agent only ever gets "allow once". `kept` (an agent that goes on without asking until it starts again) is not sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum AgentRule {
    Cleared,
    Kept,
}

/// The answer of `agents/grants/revoke`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Revoked {
    pub grant: String,
    pub agent_rule: AgentRule,
    /// Whether a restart at the current step is needed to clear the agent's rule: false, as it has none.
    pub restart: bool,
}

/// `wheel-save`: the user gives back the wheel of session ID, which works in WORKTREE (a worktree of its own): the
/// editor saves its buffers there and answers `agents/wheel/saved` with the same REQ.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WheelSave {
    pub req: u64,
    pub id: String,
    pub worktree: String,
}

/// `agents/wheel/saved` (the editor): the answer to `wheel-save` REQ, with the files whose buffers stayed unsaved
/// (empty: everything there is on disk).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct WheelSaved {
    pub req: u64,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub unsaved: Vec<AbsPath>,
}

/// `agents/trust-folder`: PATH trusted, or with `trusted: false` no longer; with no PATH nothing changes.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TrustFolder {
    #[serde(default)]
    pub path: Option<AbsPath>,
    #[serde(default = "trust_yes")]
    pub trusted: bool,
}

fn trust_yes() -> bool {
    true
}

/// The answer of `agents/trust-folder`: the file and the names it holds after the call.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct TrustedFolders {
    pub file: String,
    pub folders: Vec<String>,
    pub untrusted: Vec<String>,
}

/// The agent's `_drgnx/panel` extension: the features it advertised in `initialize` (`context`, `drop`, `pin`,
/// `compact-preview`, `before-tool`) and its last `_drgnx/context`.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Panel {
    #[serde(default, deserialize_with = "null_as_empty")]
    pub features: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<Context>,
}

/// What a part of the context window holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ContextKind {
    System,
    Tools,
    Files,
    ToolOutput,
    Conversation,
}

/// One thing in a part (a file, a tool output) that the agent can drop or pin by its `id`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ContextItem {
    pub id: Bounded<String, 256>,
    pub label: Bounded<String, 256>,
    pub tokens: u64,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ContextPart {
    pub kind: ContextKind,
    pub tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items: Option<Bounded<Vec<ContextItem>, 200>>,
}

/// The agent's context breakdown (`_drgnx/context`, as the agent counts it): tokens used of the window's size, by
/// part, and what a compaction would free.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Context {
    pub used: u64,
    pub size: u64,
    pub parts: Bounded<Vec<ContextPart>, 8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_frees: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct ContextDropParams {
    pub id: Id,
    /// The item's `id` in the session's context breakdown.
    pub item: Bounded<String, 256>,
}

/// `agents/background-output`: the output of one item of the session's background list.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct BackgroundOutputParams {
    pub id: Id,
    /// The item's `id` in the session's `background` list.
    pub item: Bounded<String, 256>,
}

/// `agents/background-cancel`: stop one item of the session's background list.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct BackgroundCancelParams {
    pub id: Id,
    /// The item's `id` in the session's `background` list.
    pub item: Bounded<String, 256>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct ContextPinParams {
    pub id: Id,
    pub item: Bounded<String, 256>,
    /// True pins it (a compaction keeps it), false unpins it.
    pub pinned: bool,
}

/// What a compaction would do now, as the agent says (nothing is compacted): the tokens it would free, the items it
/// keeps and the ones it summarises, and a note (e.g. "costs one model call").
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CompactPreview {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frees: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept: Option<Bounded<Vec<ContextItem>, 200>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summarised: Option<Bounded<Vec<ContextItem>, 200>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<Bounded<String, 1024>>,
}

/// The user's switch of a session's mode or model.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct ConfigParams {
    pub id: Id,
    /// `mode` or `model`.
    pub option: Bounded<String, 32>,
    /// The mode id or model id; a mode must be on the provider's lock allow-list.
    pub value: Bounded<String, 256>,
}

/// What `agents/explain` explains: a chip of the agent panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ExplainItem {
    Context,
    Cost,
    Mode,
    Model,
    Waiting,
    Mcp,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct ExplainParams {
    pub id: Id,
    pub item: ExplainItem,
}

/// One fact behind a chip: a name and what it is, in words.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Fact {
    pub name: String,
    pub value: String,
}

/// The facts behind a chip, as the hub knows them (nothing is guessed; an unknown value is not listed).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Explained {
    pub item: ExplainItem,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub facts: Vec<Fact>,
}

/// The tool kinds a session's `before-tool` hooks and rules subscribe to, by how each reaches them: through the
/// permission seam (the lock makes the agent ask), through the adapter's `_drgnx/before_tool`, or not at all (the
/// agent runs them without asking). Fixed at the session's start; never faked.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Hooked {
    #[serde(default, deserialize_with = "null_as_empty")]
    pub before_tool: Vec<String>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub by_adapter: Vec<String>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub unhooked: Vec<String>,
    /// Why the unhooked kinds are (shown as "not hooked: KINDS (WHY)").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

/// What a transcript entry is (`usage`, `notice` and `compaction` are reserved; a `note` is a hook's annotation under
/// its step).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum EntryType {
    User,
    Agent,
    Thought,
    Tool,
    Plan,
    Stop,
    Error,
    Usage,
    Notice,
    Compaction,
    Note,
    /// A question that the user or a rule answered: `title`, `answer`, `by`.
    Answered,
    /// A step back: the conversation went back to the time `at`; the part above stays to read.
    Cut,
    /// An entry that could not be read from the file; it keeps the place, so the later numbers do not move.
    Lost,
}

/// One transcript entry: its `type`, and the rest as the backend sent it (ACP's fields; phase 5 types them).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct Entry {
    #[serde(rename = "type")]
    pub kind: EntryType,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct ById {
    pub id: Id,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct StartParams {
    /// The agent profile's name.
    pub profile: Bounded<String, 128>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<AbsPath>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<TaskRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<Id>,
    /// Its matrix column (default: `worker` with a task or job, else `chat`); `manager` only through `agents/role`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<Role>,
    /// A brainstorm session: its topic note (the project read-only, only `document` writable).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<ParsedId>,
    /// A brainstorm's design document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document: Option<AbsPath>,
    /// Variables an editor module adds to the agent's environment, after the profile's and the lock's.  A name must be
    /// on `agents.start-env-names` and must not look like a credential, else `invalid-params` at `env[i].name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<Bounded<Vec<EnvVar>, 8>>,
    /// The writing style of this session: a style's name, or `""` for none.  Absent: the setting `ai.writing-style`
    /// (the project's, else the user's).  A name that no style has is `invalid-params` at `style`, naming the styles
    /// that exist.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<Bounded<String, 64>>,
    /// An id the editor makes for this start: a start sent again with it answers the same session, and its first
    /// message is sent once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<Bounded<String, 64>>,
    /// The first message.  Nothing is kept of it when the start fails.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<Prompt>,
}

/// `agents/stop`: with `turn` (of the session's row), only that turn is stopped, and nothing happens when it has
/// ended; without it, the running turn is stopped, else the session ends.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct StopParams {
    pub id: Id,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Started {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Sessions {
    #[serde(default, deserialize_with = "null_as_empty")]
    pub sessions: Vec<Snapshot>,
}

/// A session, a page of its transcript and its change number.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Transcript {
    pub session: Snapshot,
    /// A page of the entries, oldest first.
    #[serde(default, deserialize_with = "null_as_empty")]
    #[schemars(length(max = 1000))]
    pub entries: Vec<Entry>,
    pub seq: u64,
    /// The `cursor` of the next page of entries; missing at the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Cursor>,
    /// How many entries follow this page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<u64>,
}

/// `agents/get`: the session ID, with a page of its entries.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct GetParams {
    pub id: Id,
    /// How many entries at most: 1 to [`TRANSCRIPT_MAX_LIMIT`]; [`TRANSCRIPT_DEFAULT_LIMIT`] when not given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// The `next` of the page before; the same `id` must come with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Cursor>,
}

/// How many entries `agents/get` answers in a page when `limit` is not given.
pub const TRANSCRIPT_DEFAULT_LIMIT: u32 = 200;

/// The most entries that `limit` of `agents/get` may ask for.
pub const TRANSCRIPT_MAX_LIMIT: u32 = 1000;

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct SendParams {
    pub id: Id,
    pub text: Prompt,
    /// Only when the session is free (idle, not paused by a Stop, nothing queued): else nothing is queued, steered or
    /// sent and the answer is `false` (busy).  For the editor's own deliveries, which never join a running turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub if_free: Option<bool>,
    /// What the message asks of the agent: `steer` (the default: queued, or steering, as the mode says) or `ask`
    /// (answer only: the agent answers the question without changing its plan or touching a file).  Neither cancels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<SendIntent>,
    /// An id the editor makes for this message: the same id again changes nothing and answers as the first did (the
    /// session keeps the last 64).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<Bounded<String, 64>>,
}

/// What a message asks of the agent (`agents/send`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum SendIntent {
    Steer,
    Ask,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct PermissionParams {
    pub id: Id,
    pub request: RequestId,
    /// The option chosen; none rejects.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub option: Option<Bounded<String, 256>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum AgentOp {
    DeliverQueue,
    Unqueue,
    Requeue,
    Review,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct DoParams {
    pub id: Id,
    pub op: AgentOp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<Prompt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<RequestId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reject: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct MoveParams {
    pub id: Id,
    /// The profile it moves to (same worktree, from its last step snapshot, with a summary handoff).
    pub profile: Bounded<String, 128>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct RoleParams {
    pub id: Id,
    pub role: Role,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct SliceParams {
    pub id: Id,
    /// The first step (its `seq`).
    pub from_step: u64,
    /// At most 50 steps (default 20).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(max = 50))]
    pub n: Option<u64>,
}

/// A session, for the entry subscription.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct SessionRef {
    pub session: Id,
}

/// `agents/panel/look`: what the user chose for an agent panel (docs/develop/hub.md, "The agent panel's rows").  Each
/// field given replaces the one before; none given builds the rows again.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PanelLook {
    /// The panel's view, `agent-panel/SESSION`.
    pub view: Bounded<String, 256>,
    /// The step types whose detail is open (`thinking`, `read`, `search`, `edit`, `execute`, `fetch`, `other`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open: Option<Vec<Bounded<String, 16>>>,
    /// Rows opened or folded by hand: `[entry index, open]` each.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rows: Option<Vec<(u64, bool)>>,
    /// The rows go back one window further (the editor scrolled to their top).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub older: Option<bool>,
    /// The header's lens: the presets' names, in order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lens: Option<Vec<Bounded<String, 32>>>,
    /// The preset in force, from 1 (0: none).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lens_on: Option<u32>,
    /// The background item selected in the pinned list (its actions show on its row); the empty string: none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bg_selected: Option<Bounded<String, 256>>,
    /// The pinned cards' texts, oldest first: each is a card under the strip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pins: Option<Vec<Bounded<String, 512>>>,
    /// Whether the edits ledger lists its files; opening it sets the mark the "new since you looked" counts from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ledger_open: Option<bool>,
    /// A step that took longer than this many seconds shows its time in the warning face
    /// (`drgnx-agent-panel-slow-seconds`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slow_secs: Option<f64>,
    /// A step that cost more than this shows its cost in the warning face (`drgnx-agent-panel-expensive-cost`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dear_cost: Option<f64>,
}

/// The change number a subscription to a session's entries continues from.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EntriesSubscribed {
    pub seq: u64,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct ToolInputParams {
    pub session: Id,
    /// The tool call's id (the `id` of its `tool` entry).
    pub tool_call: Bounded<String, 256>,
}

/// A tool call's raw input: the input, or (when `truncated`) its JSON text cut at 256 KiB.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ToolInput {
    pub raw_input: Value,
    pub truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct ToolOutputParams {
    /// The session.
    pub id: Id,
    /// The tool call's id (the `id` of its `tool` entry).
    pub tool_call: Bounded<String, 256>,
    /// The first byte of the output wanted.
    pub from: u64,
    /// The byte after the last one wanted.
    pub to: u64,
}

/// A range of a tool call's output: bytes `from..to` of it (cut at character boundaries), the size of the whole, and
/// whether the answer holds less than was asked (the page cap, or output the hub did not keep).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ToolOutput {
    pub text: String,
    pub total_bytes: u64,
    pub truncated: bool,
}

/// A slice of a session's transcript by steps (never a whole transcript): the steps and their entries.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Slice {
    pub id: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    #[schemars(length(max = 50))]
    pub steps: Vec<super::timeline::Step>,
    #[serde(default, deserialize_with = "null_as_empty")]
    #[schemars(length(max = 2000))]
    pub entries: Vec<(u64, Entry)>,
    /// The step after the slice, when there is more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<u64>,
}

/// Check that the agent of PROFILE starts and answers `initialize`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct ProbeParams {
    /// The agent profile's name.
    pub profile: Bounded<String, 128>,
    /// Seconds the agent has to answer (1 to 60; default 15).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_s: Option<u64>,
}

/// What an agent called itself in its `initialize` answer.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentInfo {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// The check's answer: the agent answered (`ok`, with `agent`), or why not (`why`, and the end of its stderr when it
/// ended first).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProbeResult {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// At most 2 KiB, secrets redacted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr_tail: Option<String>,
}

/// How an agent CLI's hook session came or went: `SessionStart`'s `source`, or `end` for `SessionEnd`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HookSource {
    Startup,
    Resume,
    /// `/clear`: a new hook session in the same agent process.
    Clear,
    Compact,
    End,
}

/// A hook session of an outside agent CLI starts or ends (the hook's `session-start` and `session-end`).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HookSessionParams {
    /// The agent CLI's kind (`claude`, `codex`, …).
    pub kind: Bounded<String, 32>,
    /// The CLI's own session id.
    pub session: Bounded<String, 128>,
    pub source: HookSource,
    /// The folder the hook ran in.
    pub cwd: Bounded<String, 4096>,
    /// The hook's process and its ancestors, nearest first (at most 8): the hub joins the first that is the agent process
    /// of a live bridge of this kind.
    pub pids: Vec<u32>,
    /// A helper's id, when a helper's session starts (its compaction).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<Bounded<String, 128>>,
    /// The `agent_type` of the session's start (`--agent`, or a helper's).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_type: Option<Bounded<String, 128>>,
}

/// Which agent makes a drgnx call: the hook `pre-mcp`, before the call starts.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HookCallParams {
    /// The agent CLI's kind (`claude`, `codex`, …).
    pub kind: Bounded<String, 32>,
    /// The hook's process and its ancestors, nearest first (at most 8).
    pub pids: Vec<u32>,
    /// The CLI's own session id (empty when the hook has none).
    pub session: Bounded<String, 128>,
    /// The id of the helper that makes the call; none for the main agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<Bounded<String, 128>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_type: Option<Bounded<String, 128>>,
    /// The number of the call, which the MCP request carries in its `_meta`.
    pub tool_use_id: Bounded<String, 128>,
}

/// The bridge whose call the mark is for.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HookCallAnswer {
    /// The bridge identity (`ext:KIND:PID-HASH`); none when no ancestor is the agent process of a live bridge, and
    /// then the mark is dropped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bridge: Option<String>,
}

/// What is wrong with the records of the agents outside drgnx.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IdCheckAnswer {
    /// One line for each fault: a name at two ids, an id with two live processes, a helper with two ids. Empty is right.
    pub faults: crate::types::Capped<String, 256>,
    /// The faults left out beyond the first 256.
    #[serde(default, skip_serializing_if = "none_left")]
    pub omitted: u64,
}

fn none_left(n: &u64) -> bool {
    *n == 0
}

/// The agent session the hook session joined.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HookSessionAnswer {
    /// The bridge identity (`ext:KIND:PID-HASH`); none when no ancestor is the agent process of a live bridge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

fn check_hook_session(p: &HookSessionParams) -> Result<(), crate::wire::Error> {
    check_pids(&p.pids)
}

fn check_hook_call(p: &HookCallParams) -> Result<(), crate::wire::Error> {
    if p.tool_use_id.0.is_empty() {
        return Err(invalid("tool_use_id", "the call's number"));
    }
    check_pids(&p.pids)
}

fn check_pids(pids: &[u32]) -> Result<(), crate::wire::Error> {
    if pids.is_empty() || pids.len() > 8 {
        return Err(invalid("pids", "1 to 8 process ids"));
    }
    Ok(())
}

fn check_probe(p: &ProbeParams) -> Result<(), crate::wire::Error> {
    match p.wait_s {
        Some(n) if !(1..=60).contains(&n) => Err(invalid("wait_s", "1 to 60 seconds")),
        _ => Ok(()),
    }
}

fn check_slice(p: &SliceParams) -> Result<(), crate::wire::Error> {
    match p.n {
        Some(n) if !(1..=50).contains(&n) => Err(invalid("n", "1 to 50 steps")),
        _ => Ok(()),
    }
}

pub(crate) fn methods() -> Vec<Method> {
    vec![
        method!(
            "agents/list", AgentsList(Empty) -> Sessions,
            size: Small,
            classes: [User, Agent, Service], writes: false, program: Free,
            doc: "the sessions: snapshots for the user, {id, name, job, task} for the others (an agent: its own job's)",
        ),
        method!(
            "agents/start", AgentsStart(StartParams) -> Started,
            size: Small,
            classes: [User], writes: true, program: Asks,
            doc: "a session the hub holds",
        ),
        method!(
            "agents/get", AgentsGet(GetParams) -> Transcript,
            size: Paged { default: TRANSCRIPT_DEFAULT_LIMIT, max: TRANSCRIPT_MAX_LIMIT },
            classes: [User], writes: false, program: Free,
            doc: "a session's snapshot, a page of its transcript (limit, cursor; next and remaining in the answer) and change number; a session with no process (exited, closed, ended and not yet out of the table) answers its snapshot with `exit`, `closed` or `ended` and no entries",
        ),
        method!(
            "agents/send", AgentsSend(SendParams) -> bool,
            size: Small,
            classes: [User], writes: true, program: Asks,
            doc: "a prompt to the session (queued or steering as its mode says; intent ask: answer only, no plan change and no file touched; with if_free, only when it is free, else false)",
        ),
        method!(
            "agents/stop", AgentsStop(StopParams) -> bool,
            size: Small,
            classes: [User], writes: true, program: Asks,
            doc: "the session's turn stops (with `turn`: only that turn; false when it has ended)",
        ),
        method!(
            "agents/kill", AgentsKill(ById) -> bool,
            size: Small,
            classes: [User], writes: true, program: Asks,
            doc: "the session ends",
        ),
        method!(
            "agents/resume", AgentsResume(ById) -> bool,
            size: Small,
            classes: [User], writes: true, program: Asks,
            doc: "a session whose agent exited (or that was closed on a job) starts its agent again on the same transcript",
        ),
        method!(
            "agents/permission", AgentsPermission(PermissionParams) -> bool,
            size: Small,
            classes: [User], writes: true, program: Answer at "Agents, the question of the session",
            doc: "the user's answer to a permission request: the only way one is answered",
        ),
        method!(
            "agents/do", AgentsDo(DoParams) -> bool,
            size: Small,
            classes: [User], writes: true, program: Asks,
            doc: "the user's other actions on a session: deliver-queue, unqueue, requeue, review",
        ),
        method!(
            "agents/move", AgentsMove(MoveParams) -> Started,
            size: Small,
            classes: [User], writes: true, program: Never,
            doc: "a session moved to another profile: stopped after its tool call, the new one started in the same worktree with a summary handoff",
        ),
        method!(
            "agents/role", AgentsRole(RoleParams) -> bool,
            size: Small,
            classes: [User], writes: true, program: Never,
            doc: "a session's role (its matrix column): the user's only, the one way to make a manager",
        ),
        method!(
            "agents/slice", AgentsSlice(SliceParams) -> Slice,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "steps of a session's transcript with their entries (at most 50; never a whole transcript)",
            check: check_slice,
        ),
        method!(
            "agents/entries/subscribe", AgentsEntriesSubscribe(SessionRef) -> EntriesSubscribed,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "this connection gets the session's `agent-entries` events from now on (they go to no one else); the change number to continue from",
        ),
        method!(
            "agents/entries/unsubscribe", AgentsEntriesUnsubscribe(SessionRef) -> bool,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "this connection no longer gets the session's `agent-entries` events",
        ),
        method!(
            "agents/tool-input", AgentsToolInput(ToolInputParams) -> ToolInput,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "a tool call's raw input, which no event carries (at most 256 KiB, else its JSON text cut and `truncated`)",
        ),
        method!(
            "agents/tool-output", AgentsToolOutput(ToolOutputParams) -> ToolOutput,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "bytes `from`..`to` of a tool call's output, at most 256 KiB an answer (beyond what the hub kept: its head and tail, `truncated`), with the whole size",
        ),
        method!(
            "agents/pause", AgentsPause(ById) -> bool,
            size: Small,
            classes: [User], writes: true, program: Never,
            doc: "the session's turn is cancelled once the tool call running now completes, and its queue is held",
        ),
        method!(
            "agents/grants", AgentsGrants(ById) -> Grants,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "the Always grants the user gave a session, as the hub's ledger keeps them (revoked ones included)",
        ),
        method!(
            "agents/grants/revoke", AgentsGrantsRevoke(GrantRevoke) -> Revoked,
            size: Small,
            classes: [User], writes: true, program: Never,
            doc: "the user takes back an Always: the ledger marks it revoked, so the hub asks again for a matching request; the agent has no rule of its own (it only ever got allow once), so the answer says cleared and no restart",
        ),
        method!(
            "agents/rules/propose", AgentsRulesPropose(RuleCommand) -> RuleReading,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "what a command is to the rules of the project, and the rules that a yes would give; nothing is stored",
        ),
        method!(
            "agents/rules/card", AgentsRulesCard(RuleAsk) -> RuleCard,
            size: Small,
            classes: [User], writes: false, program: AsAgent,
            doc: "what the card of a question that waits can give for more than once, and in which words; nothing is stored",
        ),
        method!(
            "agents/rules/add", AgentsRulesAdd(RuleAdd) -> RuleList,
            size: Small,
            classes: [User], writes: true, program: Never at "the rules of the project",
            doc: "the user's yes to a command: the hub derives the rules of its parts that ask and keeps them for this checkout; only the user writes a rule",
        ),
        method!(
            "agents/rules/list", AgentsRulesList(RuleFolder) -> RuleList,
            size: Small,
            classes: [User], writes: false, program: Never at "the rules of the project",
            doc: "the rules that the user gave in this checkout; only the user reads them",
        ),
        method!(
            "agents/rules/forget", AgentsRulesForget(RuleFolder) -> RuleList,
            size: Small,
            classes: [User], writes: true, program: Never at "the rules of the project",
            doc: "the answers that the hub holds of the project keep no command; the rules stay; only the user forgets them",
        ),
        method!(
            "agents/rules/remove", AgentsRulesRemove(ById) -> bool,
            size: Small,
            classes: [User], writes: true, program: Never at "the rules of the project",
            doc: "the user takes a rule back; false when it was no active rule",
        ),
        method!(
            "agents/rules/restore", AgentsRulesRestore(ById) -> bool,
            size: Small,
            classes: [User], writes: true, program: Never at "the rules of the project",
            doc: "the user takes back the removal of a rule; false when it was no removed rule",
        ),
        method!(
            "agents/rules/try", AgentsRulesTry(RuleCommand) -> RuleReading,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "whether a command would run without a question by the rules of the project; nothing runs",
        ),
        method!(
            "agents/huddle/get", AgentsHuddleGet(ById) -> Huddle,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "a huddle's record: its clash, the two sessions, its state, the replies (agent text), the agreement's proposal and the user's decision",
        ),
        method!(
            "agents/huddle/start", AgentsHuddleStart(HuddleStart) -> Huddle,
            size: Small,
            classes: [User], writes: true, program: Asks,
            doc: "the user opens a huddle between two sessions, or about a clash card's key (never a clash against a decision): each gets a brief of the facts and states its position with huddle_reply",
        ),
        method!(
            "agents/wheel/take", AgentsWheelTake(ById) -> bool,
            size: Small,
            classes: [User], writes: true, program: Never at "the window of the conversation",
            doc: "the user takes the session's wheel: it stops after its current step, and once that turn has ended (agent-wheel held) nothing of it is written until the give",
        ),
        method!(
            "agents/wheel/give", AgentsWheelGive(ById) -> bool,
            size: Small,
            classes: [User], writes: true, program: Never at "the window of the conversation",
            doc: "the user gives the wheel back (refused until held, and while the editor has unsaved buffers in the session's own worktree): the user's changes since the take go to the agent first, then its queue",
        ),
        method!(
            "agents/wheel/saved", AgentsWheelSaved(WheelSaved) -> bool,
            size: Small,
            classes: [User], writes: false, program: Never at "the window of the conversation",
            doc: "the editor's answer to wheel-save: the files it left unsaved (true when a give was waiting for it)",
        ),
        method!(
            "agents/probe", AgentsProbe(ProbeParams) -> ProbeResult,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "whether a profile's agent starts and answers initialize (it is started in its sandbox, asked, and ended; no session is made)",
            check: check_probe,
        ),
        method!(
            "agents/hook-session", AgentsHookSession(HookSessionParams) -> HookSessionAnswer,
            size: Small,
            classes: [User], writes: true, program: Free,
            doc: "an outside agent CLI's hook session starts or ends (a hook's session-start and session-end): the hub joins it to the bridge of the agent process, the first of the hook's ancestors that is the agent of a live bridge of that kind; the answer is the bridge identity, or none",
            check: check_hook_session,
        ),
        method!(
            "agents/hook-call", AgentsHookCall(HookCallParams) -> HookCallAnswer,
            size: Small,
            classes: [User], writes: true, program: Free,
            doc: "the agent hook says which agent makes the drgnx call with this number (`pre-mcp`, before the call starts): the hub keeps it in memory for the bridge of the agent process until the call takes it; with no such bridge it is dropped",
            check: check_hook_call,
        ),
        method!(
            "agents/id-check", AgentsIdCheck(Empty) -> IdCheckAnswer,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "reads the records of the agents outside drgnx and names each fault: a name at two ids, an id with two live processes, a helper with two ids (`drgnx agents hook stats`)",
        ),
        method!(
            "agents/background-cancel", AgentsBackgroundCancel(BackgroundCancelParams) -> bool,
            size: Small,
            classes: [User], writes: false, program: Never,
            doc: "stop one item of the session's background list by its own request (`terminal/cancel`, `tool_call/cancel`, `session/cancel` of the child session; a job of the hub's own: its stop); an item that does not advertise cancel is refused with nothing sent (not-allowed), an item that is not listed: invalid-params",
        ),
        method!(
            "agents/background-output", AgentsBackgroundOutput(BackgroundOutputParams) -> ToolOutput,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "the output of one item of the session's background list: a terminal's newest bytes as the hub kept them (at most 256 KiB, `truncated` when older ones were left out), a tool call's output; an item that is not listed or has no output: invalid-params",
        ),
        method!(
            "agents/context-drop", AgentsContextDrop(ContextDropParams) -> bool,
            size: Small,
            classes: [User], writes: false, program: Never,
            doc: "the agent drops an item of its context (`_drgnx/context/drop`, 10 s); an agent without the `drop` feature: invalid-params",
        ),
        method!(
            "agents/context-pin", AgentsContextPin(ContextPinParams) -> bool,
            size: Small,
            classes: [User], writes: false, program: Never,
            doc: "the agent pins or unpins an item of its context (`_drgnx/context/pin`, 10 s); an agent without the `pin` feature: invalid-params",
        ),
        method!(
            "agents/config", AgentsConfig(ConfigParams) -> bool,
            size: Small,
            classes: [User], writes: true, program: Never,
            doc: "the user switches a session's mode or model (`option` mode|model): a mode only to one on the provider's lock allow-list, else refused with the reason; the agent is asked by `session/set_config_option`, falling back to `session/set_mode` / `session/set_model` when it lacks the method",
        ),
        method!(
            "agents/explain", AgentsExplain(ExplainParams) -> Explained,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "the facts behind a chip (context, cost, mode, model, waiting, mcp): facts only, from the hub's own state and the adapter's last report",
        ),
        method!(
            "agents/trust-folder", AgentsTrustFolder(TrustFolder) -> TrustedFolders,
            size: Small,
            classes: [User], writes: false, program: Never,
            doc: "the user trusts a folder (`trusted: false`: no longer) in `<state>/trusted-folders.toml`, whose one writer is `fylgja::trust`; `/`, the home folder, a temp dir and their ancestors are refused, and so is a change to a file the hub cannot read; with no `path` nothing changes; the answer is the file and its names",
        ),
        method!(
            "agents/compact-preview", AgentsCompactPreview(ById) -> CompactPreview,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "what a compaction would free, keep and summarise now, as the agent says (`_drgnx/compact/preview`, 10 s; nothing is compacted); an agent without the `compact-preview` feature: invalid-params",
        ),
    ]
}
