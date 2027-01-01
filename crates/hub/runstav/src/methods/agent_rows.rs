//! What the Agents panel reads and does (docs/develop/agents-panel.md): the rows of the agents of a project (live,
//! ended and connected from outside), the profiles that can be started, the removal of a row from the list and the
//! saved conversations.

use super::agents::RpcId;
use super::matrix::Unit;
use super::timeline::BudgetScope;
use super::{invalid, method};
use crate::registry::Method;
use crate::types::{AbsPath, Bounded, Cursor, Id};
use crate::wire::Error;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The bus store of the rows (`bus/subscribe`, event `bus/change` with delta kind `agents`).
pub const STORE: &str = "agents";

/// `agents/rows`: the rows of the project that PROJECT is in (every project when absent); with IDS, of these sessions
/// only (an id with no row is one that left the list).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct RowsParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<AbsPath>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ids: Option<Bounded<Vec<Id>, 256>>,
}

/// The rows and the place of the store they are at.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_1000)]
pub struct Rows {
    /// The run of the hub; a copy of another run is stale.
    pub instance: String,
    /// The version of the store before the rows were read: an older answer than the copy's is dropped.
    pub version: u64,
    /// The project's id (none when `project` was not given).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    pub rows: Vec<AgentRow>,
    /// The other projects where an agent needs you.
    pub others: Vec<Elsewhere>,
    /// A session in a terminal that starts or ends may not show by itself: the hub could not watch a folder.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unwatched: bool,
}

/// Another project where agents need you.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Elsewhere {
    pub project: String,
    /// One of the agents' folders there.
    pub folder: String,
    pub needs_you: u32,
}

/// One agent of the list.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct AgentRow {
    pub id: String,
    /// "Claude", "Claude 2": kept with the session, and not given again while its row is in the list.
    pub name: String,
    /// One or two letters.
    pub sign: String,
    pub number: u32,
    /// The project's id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    pub folder: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    pub life: RowLife,
    /// The holds on its queue, the one that shows first, first.
    pub holds: Vec<RowHold>,
    /// The turn's number (`agents/stop` takes it).
    pub turn: u64,
    /// A turn runs.
    pub working: bool,
    /// When it entered its state (seconds since the epoch).
    pub since: f64,
    /// What the step running does (none between steps).  A private file's path is never in it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doing: Option<String>,
    /// The jobs it waits on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_on: Option<String>,
    /// The files that the last turn changed.
    pub files: u32,
    /// The files of the session that have a change not reviewed (`review/files`): the number of "Review". 0: no line.
    #[serde(default)]
    pub review: u32,
    /// The questions that wait, the oldest first.
    pub requests: Vec<RowRequest>,
    /// The messages that wait, the next one first.
    pub queue: Vec<RowQueued>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// What the conversation of a terminal is about, when its program says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The program, of a conversation that runs in a terminal and that drgnx can read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<super::past::Program>,
    /// A question waits, or the budget is used up.
    pub needs_you: bool,
}

/// Where the session is.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "state", rename_all = "kebab-case")]
#[schemars(transform = crate::cap::lists_256)]
pub enum RowLife {
    Starting,
    Live,
    /// The old program is cut off and the new conversation is not here yet.
    Changes {
        swap: RowSwap,
    },
    /// It starts again: ATTEMPT of OF.
    StartsAgain {
        attempt: u32,
        of: u32,
    },
    /// No program; a message starts it.
    Closed {
        why: RowClosed,
    },
    /// Its program ended; LAST is its last error lines (as many as `agents.panel.last-lines` says, secrets left out).
    ProgramEnded {
        code: i64,
        last: Vec<String>,
    },
    DidNotStart {
        why: String,
    },
    Ended {
        reason: RowEnded,
    },
    /// An agent of another program: it runs in its own terminal or connects from there.
    Outside {
        at: RowWhere,
        now: RowNow,
    },
}

/// Where an agent of another program runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum RowWhere {
    Terminal,
    /// With no terminal, kept by its program.
    Background,
}

/// What an agent of another program does, as its program says.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum RowNow {
    Works,
    Waits,
    Ready,
    Unknown,
}

impl AgentRow {
    /// It is an agent of another program.
    pub fn is_outside(&self) -> bool {
        matches!(self.life, RowLife::Outside { .. })
    }
}

/// Why the conversation is swapped.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum RowSwap {
    Rewind,
    Rotate,
    Move,
}

/// Why a session rests with no program.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum RowClosed {
    IdleOnJob,
    /// The new conversation of a swap did not come.
    Detached,
}

/// Why a session ended.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "why", rename_all = "kebab-case")]
pub enum RowEnded {
    UserStop,
    UserKill,
    LockBroken { detail: String },
    AgentExit { code: i64 },
    ResumeFailed { tries: u32, detail: String },
    ProfileGone { name: String },
    Unreadable { detail: String },
}

/// One hold on the queue.  The order of the variants is the order in which they show: first what only you can end.
/// PAUSING: the turn running stops after its step.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "hold", rename_all = "kebab-case")]
#[schemars(transform = crate::cap::lists_256)]
pub enum RowHold {
    /// You took the wheel over.
    TookOver { pausing: bool },
    /// The budget is used up.  LIMITS: the limits that are, each with the open card that raises it (none while the
    /// card is not made yet).
    Budget {
        pausing: bool,
        limits: Vec<RowLimit>,
    },
    /// The message was not sent, or the turn was cut.
    Failed { kind: RowFail },
    /// You stopped it.
    Stopped { pausing: bool },
    /// Its manager or the supervisor paused it.
    Paused { by: RowPauser, pausing: bool },
    /// drgnx moves it, or puts files back.
    Moves { why: RowMoves, pausing: bool },
    /// Only a job's result lifts it.
    WaitsForJob { pausing: bool },
}

/// A limit that is used up, as it is now.  `budget/raise` takes CARD, and LIMIT as `seen`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RowLimit {
    pub card: u64,
    /// What the limit is set on: the agent itself, or something above it (its task, its plan, …).
    pub scope: BudgetScope,
    pub unit: Unit,
    pub limit: f64,
    pub spent: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum RowFail {
    NotSent,
    Cut,
    Refused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum RowPauser {
    Manager,
    Supervisor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum RowMoves {
    Move,
    Revert,
}

/// A question that waits.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct RowRequest {
    /// `agents/permission`'s `request`.
    pub id: RpcId,
    pub title: String,
    /// What kind of act it is, in the agent's word (`execute`, `edit`, `delete`, `move`, `read`, `fetch`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// The files or the command it names, secrets left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// The answers the agent offers.
    pub options: Vec<RowOption>,
    /// The change that it asks for: what goes starts with `−`, what comes with `+`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub change: Vec<String>,
    /// What the user should know before the answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The values of the request that title, detail and change do not show, each as `name: value`, secrets masked.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unshown: Vec<String>,
    /// The request asks to run outside its sandbox (none: it does not). The card says so at once, with these values.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outside_sandbox: Option<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RowOption {
    pub id: String,
    pub name: String,
    /// The agent's word: `allow_once`, `allow_always`, `reject_once`, `reject_always`, or its own.
    pub kind: String,
}

/// A message that waits; ITEM is `agents/do`'s `item`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RowQueued {
    pub item: u64,
    pub text: String,
}

/// `agents/profiles`: with PROJECT, a folder, also where an agent of it can work, and what its last start chose.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct ProfilesParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<AbsPath>,
}

/// A folder that an agent can work in: the project's own, or a worktree of its repository.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StartFolder {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The last start of the project was in it; the project's own when that one is gone, or when there was none.
    pub last: bool,
}

/// `agents/profiles`: what can be started.  No program is started.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_1000)]
pub struct Profiles {
    pub profiles: Vec<ProfileRow>,
    /// Of the project that was asked about: its own folder first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folders: Vec<StartFolder>,
    /// The hub reads the login shell for the first time: a program can be there that this answer does not see.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reading: bool,
    /// Why the login shell gave no variables; none: it did, or no read has ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unread: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProfileRow {
    pub name: String,
    /// Whose program it is, as the row of its agent will say ("Claude"), and its one or two letters.
    pub word: String,
    pub sign: String,
    /// Whose program it starts (`claude`, `codex`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The profile a new agent gets when none is chosen: that of the project's last start, else `claude`.
    pub default: bool,
    /// The program is on this machine.  Whether it can work is known only at a start.
    pub installed: bool,
    /// The program that the profile starts, when it is not there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    /// The agent's own program is there, and only `program`, which drgnx talks to it with, is not.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bridged: bool,
    /// The providers whose key the hub does not hold, when the agent can use no other: it does not start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_key: Option<String>,
    /// Why the agent cannot sign in, as one sentence with what the user can do: its keyring cannot serve its sign-in, or
    /// its profile gives no key that it signs in with.  It does not start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_sign_in: Option<String>,
}

/// `agents/forget`: the row leaves the list; its conversation stays.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct ForgetParams {
    pub session: Id,
}

/// `agents/conversation/list`: the saved conversations of a project, of no project (`none`), or all.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct ConversationsParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<AbsPath>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub none: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_1000)]
pub struct Conversations {
    /// The newest first.
    pub conversations: Vec<Conversation>,
    /// How many there are; the list holds at most 1000.
    pub count: u32,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Conversation {
    pub session: String,
    /// Its first message.
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Its agent's one or two letters and number, as its row in the list has them; none with no `name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<u32>,
    /// The project's id; none for a conversation with no stored row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// When it was last written (seconds since the epoch).
    pub at: f64,
    /// Its session has not ended: it cannot be deleted.
    pub lives: bool,
}

/// `agents/ended`: the ended conversations of a project (none given: all), of drgnx and of the other programs in one
/// order, the newest first and those of which nobody knows the agent after all others.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct EndedParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<AbsPath>,
    /// Only conversations that hold every word of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<Bounded<String, 512>>,
    /// How many at most: 1 to 200; 50 when not given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// The `next` of the page before; the same `project` and `query` come with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Cursor>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct EndedList {
    #[schemars(length(max = 200))]
    pub conversations: Vec<EndedOne>,
    /// How many there are, without those that a program started.
    pub count: u32,
    /// How many of them a program started.
    pub by_program: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Cursor>,
    /// Saved conversations of other programs are off (`agents.history`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub off: bool,
    /// The programs whose conversations were not all read.
    pub unread: Vec<Unread>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EndedOne {
    /// A session of drgnx, or `WORD:ID`.
    pub id: String,
    /// The program that wrote it; none for one of drgnx.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<super::past::Program>,
    pub sign: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<u32>,
    /// The agent; empty when nobody knows it.
    pub name: String,
    pub title: String,
    /// When it was last written (seconds since the epoch).
    pub at: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub by_program: bool,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Unread {
    pub program: super::past::Program,
    pub why: String,
    /// The program's own command that lists its conversations.
    pub command: String,
}

/// `agents/conversation/delete`: exactly one of SESSIONS, PROJECT and ALL.  COUNT is the number of conversations the
/// question showed; with another number nothing is deleted.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct DeleteParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sessions: Option<Bounded<Vec<Id>, 1000>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<AbsPath>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub all: Option<bool>,
    pub count: u32,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Deleted {
    pub deleted: u32,
}

/// `agents/conversation/clean`: without APPLY nothing is written. With it, COUNT is the number of files that the
/// answer without it gave; with another number nothing is written.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct CleanParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apply: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<u32>,
}

/// One saved conversation that is written again.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_1000)]
pub struct CleanFile {
    pub session: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The steps whose text changes.
    pub steps: u32,
    /// The names of the private files that its steps name.
    pub private: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_1000)]
pub struct Cleaned {
    /// At most 1000 of them.
    pub files: Vec<CleanFile>,
    /// The files that are written again.
    pub count: u32,
    /// The conversations that could not be read or written: each is left as it is.
    pub unreadable: Vec<String>,
    pub applied: bool,
}

/// The `data` of a refusal that says how the thing is now.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum RefusalData {
    /// `agents/conversation/delete`: the count was another.
    CountChanged { count: u32 },
    /// `budget/raise`: the limit is not the one that the user saw (none: there is no such limit now).
    LimitChanged {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<f64>,
    },
    /// The question was answered already, or ended.
    AlreadyAnswered { by: AnsweredBy, what: AnsweredWhat },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum AnsweredBy {
    /// You, in this window or another.
    You,
    /// A card of the matrix, answered elsewhere.
    Rules,
    /// The turn ended.
    Turn,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum AnsweredWhat {
    AllowedOnce,
    AllowedAlways,
    Denied,
    Ended,
}

fn check_delete(p: &DeleteParams) -> Result<(), Error> {
    let chosen = usize::from(p.sessions.is_some())
        + usize::from(p.project.is_some())
        + usize::from(p.all == Some(true));
    if chosen != 1 {
        return Err(invalid("sessions", "one of sessions, project and all"));
    }
    Ok(())
}

pub(crate) fn methods() -> Vec<Method> {
    vec![
        method!(
            "agents/rows", AgentsRows(RowsParams) -> Rows,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "the rows of the agents of a project (live, ended and connected from outside), with the bus place they are at and the other projects that need you; a change is `bus/change` of the store `agents`",
        ),
        method!(
            "agents/profiles", AgentsProfiles(ProfilesParams) -> Profiles,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "the profiles that can be started, and whether each program is on this machine; with a project, also its folders and the choice of its last start; no program is started",
        ),
        method!(
            "agents/forget", AgentsForget(ForgetParams) -> bool,
            size: Small,
            classes: [User], writes: true, program: Never,
            doc: "an ended session's row leaves the list; its conversation stays; refused for a session that has not ended",
        ),
        method!(
            "agents/conversation/list", AgentsConversationList(ConversationsParams) -> Conversations,
            size: Small,
            classes: [User], writes: false, program: Never at "the Agents panel, \"Earlier conversations\"",
            doc: "the saved conversations of a project, of no project (none) or all, the newest first",
        ),
        method!(
            "agents/ended", AgentsEnded(EndedParams) -> EndedList,
            size: Small,
            classes: [User], writes: false, program: Never at "the Agents panel, \"All conversations\"",
            doc: "the ended conversations of a project or of all, of drgnx and of the other programs, the newest first, in pages",
        ),
        method!(
            "agents/conversation/delete", AgentsConversationDelete(DeleteParams) -> Deleted,
            size: Small,
            classes: [User], writes: true, program: Never,
            doc: "conversations deleted for good (sessions, a project's or all); refused when their number is not count",
            check: check_delete,
        ),
        method!(
            "agents/conversation/clean", AgentsConversationClean(CleanParams) -> Cleaned,
            size: Small,
            classes: [User], writes: true, program: Never,
            doc: "the text of private files taken out of the conversations saved before the hub did this; without apply only counted and named; no file is deleted; refused when the number of files is not count",
        ),
    ]
}
