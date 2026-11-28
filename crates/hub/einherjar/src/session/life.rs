//! A session's life (docs/develop/hub.md, "A session's life"): one state type, [`Life`], whose states carry their data,
//! a typed reason and their exits, and one writer, [`transition`], a pure step over the session's [`Row`] and its
//! process's [`TurnCore`].  The shell ([`super::Session::apply`]) writes the row to `asession` in one transaction and
//! runs the effects after the commit; a restart reads the row back and goes on by [`restart`].
//!
//! - `Starting`, `Resuming` and `Detached` have a deadline or a bounded retry; `Live` (idle), `Exited` and the holds the
//!   user put wait on the user, with no deadline, and say so ([`waiting_on`]).
//! - Every process that ends runs [`Effect::ProcessGone`] once; the session's own end runs [`Effect::SessionEnd`] once.
//! - A resume is single-flight: a second one while `Resuming` launches nothing ([`Effect::Join`]).

use super::super::queue::{Queue, Queued};
use super::turn_core::{HoldSource, TurnCore, TurnEffect, TurnEvent};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// The hub's clock, in milliseconds.
pub type Stamp = u64;

/// Where a session is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum Life {
    /// Its first agent process is launching (EPOCH).
    Starting { epoch: u64 },
    /// Its agent process EPOCH runs: idle, or in a turn ([`Row::turn`]).
    Live { epoch: u64 },
    /// Its agent process EPOCH runs and waits on a job the session started: no model request until the wake.  Its
    /// process is closed at CLOSE_AT (`agents.close-idle-after`; none: never).
    Waiting { epoch: u64, close_at: Option<Stamp> },
    /// No process: it was closed on purpose (WHY), and a wake or a send brings it back.
    Closed { why: CloseWhy },
    /// Its agent process EPOCH is launching again, for CAUSE; TRIES failed before, the next at RETRY_AT.
    Resuming {
        epoch: u64,
        cause: ResumeCause,
        tries: u32,
        retry_at: Option<Stamp>,
    },
    /// Its conversation is being swapped (SWAP): the old process EPOCH is cut off; closed at DEADLINE when no new one
    /// comes.
    Detached {
        epoch: u64,
        swap: SwapKind,
        deadline: Stamp,
    },
    /// Its agent's process ended on its own (EXIT) at AT: the user chooses (a send resumes, a stop ends).
    Exited { exit: AgentExit, at: Stamp },
    /// Gone for good, for REASON (a tombstone, pruned after `agents.ended-days`).
    Ended { reason: EndReason, at: Stamp },
}

/// Why a session has no process and waits for a wake or a send.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CloseWhy {
    /// Idle on a job past `agents.close-idle-after`.
    IdleOnJob,
    /// A swap's new conversation never came (its deadline passed, or the hub restarted during it).
    Detached,
}

/// What a resume is for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cause", content = "job", rename_all = "kebab-case")]
pub enum ResumeCause {
    /// A job it started ended.
    Wake(String),
    /// The user sent it something, or asked for the resume (`agents/resume`).
    UserSend,
    /// The hub started again.
    Restart,
    /// A manager's rotation.
    Rotate,
    /// A rewind's fork.
    Rewind,
    /// A move to another profile.
    Move,
    /// Its agent exited and `agents.after-exit` is `relaunch`.
    Exit,
}

/// A conversation swap.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SwapKind {
    Rewind,
    Rotate,
    Move,
}

/// How an agent's process ended on its own.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentExit {
    pub code: Option<i32>,
    pub signal: Option<i32>,
    /// The last lines it wrote to stderr (empty: none).
    pub stderr_tail: String,
    /// The hub ended it at a Stop's deadline: never relaunched, never ended by `agents.after-exit`.
    #[serde(default)]
    pub stop_due: bool,
}

/// Why a session ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "kebab-case")]
pub enum EndReason {
    /// `agents/stop` with no turn running.
    UserStop,
    /// `agents/kill`.
    UserKill,
    /// Its agent switched to a mode its lock refuses.
    LockBroken { why: String },
    /// Its agent exited (and `agents.after-exit` is `end`, or the user ended it from `Exited`).
    AgentExit { exit: AgentExit },
    /// Its agent would not come back after TRIES launches.
    ResumeFailed { tries: u32, why: String },
    /// Its agent profile is gone.
    ProfileGone { name: String },
    /// Its row could not be read back.
    Unreadable { why: String },
}

/// A hold on the queue: no turn starts while any is set.  Each is lifted by its own source only.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "hold", rename_all = "kebab-case")]
pub enum Hold {
    /// The user's Stop.
    UserStop,
    /// A turn that ended in an error, of KIND.
    Error { kind: ErrorKind },
    /// A pause after the tool call (`agents/pause`), and its other sources.
    Pause { source: Source },
    /// The user's wheel.
    Wheel { wheel: WheelHold },
}

/// What kind of turn error holds the queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ErrorKind {
    /// The agent answered the prompt with an error.
    Prompt,
    /// The turn was cancelled (a pause landed, the agent cancelled it).
    Cancelled,
    /// The hub restarted during it.
    Interrupted,
}

/// Who asked a pause (stofn's [`HoldSource`], ordered for the set).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Source {
    Budget,
    Supervisor,
    Manager,
    Revert,
    Wheel,
    User,
    Move,
}

impl From<HoldSource> for Source {
    fn from(s: HoldSource) -> Source {
        match s {
            HoldSource::Budget => Source::Budget,
            HoldSource::Supervisor => Source::Supervisor,
            HoldSource::Manager => Source::Manager,
            HoldSource::Revert => Source::Revert,
            HoldSource::Wheel => Source::Wheel,
            HoldSource::User => Source::User,
            HoldSource::Move => Source::Move,
        }
    }
}

/// Where the user's wheel is, when they took it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "at", rename_all = "kebab-case")]
pub enum WheelHold {
    /// Taken while a turn ran: held when it ends.
    Taking,
    /// Held, measured from BASE (the step snapshot and history boundary, [`crate::wheel::HeldAt::to_store`]).
    Held { base: Option<String> },
}

/// The holds on a session's queue.
pub type Holds = BTreeSet<Hold>;

/// Where its process's turn is, as the row keeps it for a restart.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TurnMark {
    #[default]
    Idle,
    /// A turn began and its prompt has not reached the agent: it is at the front of [`Row::queue`].
    Unsent,
    /// A turn's prompt reached the agent.
    Sent,
    /// The agent was told to cancel it.
    Cancelling,
}

/// What `asession` keeps of a session's life (its identity columns are the launch's, [`super::Row`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Row {
    pub life: Life,
    /// When the session entered `life`'s state (a change of state's data alone keeps it): what the snapshot's `since`
    /// says, the same after a restart that keeps the state.
    pub since: Stamp,
    pub turn: TurnMark,
    pub holds: Holds,
    /// The waiting prompts, behind an unsent turn's ([`TurnCore::kept`]).
    pub queue: Queue,
    /// When `agents.after-exit = relaunch` relaunched it, inside the window.
    pub relaunches: Vec<Stamp>,
    /// The row's version: a write of an older one never lands.
    pub rev: u64,
}

impl Row {
    /// A new session's row, its first launch EPOCH 1 under way.
    pub fn new() -> Row {
        Row {
            life: Life::Starting { epoch: 1 },
            since: 0,
            turn: TurnMark::Idle,
            holds: Holds::new(),
            queue: Queue::default(),
            relaunches: Vec::new(),
            rev: 0,
        }
    }
}

impl Default for Row {
    fn default() -> Row {
        Row::new()
    }
}

/// What a session does when its agent exits on its own (`agents.after-exit`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AfterExit {
    /// `Exited`: the user chooses.
    #[default]
    Wait,
    /// `Ended(AgentExit)`.
    End,
    /// Launched again on the same transcript, at most `agents.relaunch-limit` times in [`RELAUNCH_WINDOW`].
    Relaunch,
}

/// The window `agents.relaunch-limit` counts relaunches in.
pub const RELAUNCH_WINDOW: Stamp = 10 * 60 * 1000;

/// A failed resume is tried again after these, then the session ends (`ResumeFailed`).
pub const RESUME_BACKOFF: [Stamp; 3] = [1000, 4000, 16_000];

/// How long a swap waits for its new conversation.
pub const DETACH_DEADLINE: Stamp = 5 * 60 * 1000;

/// The settings a transition reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Policy {
    pub after_exit: AfterExit,
    pub relaunch_limit: u32,
    /// `agents.close-idle-after` (none: never).
    pub close_idle: Option<Stamp>,
}

impl Default for Policy {
    fn default() -> Policy {
        Policy {
            after_exit: AfterExit::Wait,
            relaunch_limit: 3,
            close_idle: Some(1800 * 1000),
        }
    }
}

/// Why a launch failed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "fail", rename_all = "kebab-case")]
pub enum LaunchFail {
    /// Its profile is gone: no retry.
    ProfileGone { name: String },
    /// The agent did not start or would not resume (WHY): retried.
    Refused { why: String },
}

/// What happens to a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// Something for its process's turn core (a prompt, an answer, a Stop of a running turn, a hold …).
    Turn(TurnEvent),
    /// The launch of EPOCH landed.
    Launched { epoch: u64 },
    /// The launch of EPOCH failed.
    LaunchFailed { epoch: u64, why: LaunchFail },
    /// A job it started ended: its wake (a prompt keyed `wake:JOB`).
    Wake { job: String, item: Queued },
    /// The user's prompt.  To a session with no process it is queued and the session resumed.
    UserSend(Queued),
    /// `agents/resume`.
    Resume,
    /// A manager's rotation, a rewind or a move swaps its conversation.
    Detach(SwapKind),
    /// The swap's new conversation launches (EPOCH comes as `Launched`).
    Reattach,
    /// Its agent's process ended.
    Exited(AgentExit),
    /// Its agent switched to a mode its lock refuses.
    LockBroken(String),
    /// `agents/stop`: a turn running is cancelled; with none, the session ends.
    Stop,
    /// `agents/kill`.
    Kill,
    /// A timer an [`Effect::Arm`] set is due.
    Due(Timer),
}

/// The timers a session arms.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Timer {
    /// `Waiting.close_at`.
    CloseIdle,
    /// `Resuming.retry_at`.
    Retry,
    /// `Detached.deadline`.
    DetachDue,
}

/// What the shell does about a transition, after the row's commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// The turn core's.
    Turn(TurnEffect),
    /// Launch the agent for EPOCH (CAUSE says how: resume, fresh, fork).
    Launch { epoch: u64, cause: ResumeCause },
    /// The launched process EPOCH becomes the session the hub serves.
    Install { epoch: u64 },
    /// Wait for the resume of EPOCH under way (a second resume).
    Join { epoch: u64 },
    /// Close its process on purpose (`session/close`, then the group).
    CloseProcess,
    /// Its process is gone: what is bound to it goes (once per process).
    ProcessGone,
    /// The session ends: what is bound to it goes (once per session).
    SessionEnd(EndReason),
    /// TIMER is due at AT.
    Arm { at: Stamp, timer: Timer },
    /// Refused: why.
    Refused(Refusal),
}

/// Why an event was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The session has ended.
    Ended,
    /// A turn's event for a process that is not running.
    NoProcess,
}

/// What a session waits on now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WaitsOn {
    /// The user: WHAT they are to do; no deadline.
    User(UserWait),
    /// A job it started (and its close at CLOSE_AT).
    Job { close_at: Option<Stamp> },
    /// The hub, until AT (a launch, a retry, a swap).
    Hub { at: Option<Stamp> },
}

/// What the user is waited on for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UserWait {
    /// An idle session: a message.
    Message,
    /// Its agent exited: a send resumes it, a stop ends it.
    Exited,
    /// Its queue is held (a Stop, an error, a pause): a delivery.
    Held,
    /// The user holds its wheel: the give.
    Wheel,
    /// A permission request.
    Permission,
}

/// The one writer: EV applied to ROW (and to CORE, its process's turn core, for a turn's events) at NOW under POLICY,
/// with what the shell is to do once the row is written.
pub fn transition(
    _row: &mut Row,
    _core: &mut TurnCore,
    _ev: Event,
    _now: Stamp,
    _policy: &Policy,
) -> Vec<Effect> {
    Vec::new()
}

/// ROW after a restart at NOW, and what the hub does to bring it back ([`Row`]'s restart story).
pub fn restart(row: &Row, _now: Stamp) -> (Row, Vec<Effect>) {
    let mut r = row.clone();
    r.rev += 1;
    (r, Vec::new())
}

/// A turn core for ROW's process, as the row keeps it: its queue and holds.
pub fn core_of(_row: &Row) -> TurnCore {
    TurnCore::new()
}

/// What ROW (with CORE) waits on; none while a turn runs.
pub fn waiting_on(_row: &Row, _core: &TurnCore) -> Option<WaitsOn> {
    None
}
