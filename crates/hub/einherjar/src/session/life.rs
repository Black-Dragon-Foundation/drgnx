//! A session's life (docs/develop/hub.md, "A session's life"): one state type, [`Life`], whose states carry their data,
//! a typed reason and their exits, and one writer, [`transition`], a pure step over the session's [`Row`] and its
//! process's [`TurnCore`].  The shell ([`super::Session::apply`]) writes the row to `asession` in one transaction and
//! runs the effects after the commit; a restart reads the row back and goes on by [`restart`].
//!
//! - `Starting`, `Resuming` and `Detached` have a deadline or a bounded retry; `Live` (idle), `Exited`, `LaunchFailed`
//!   and the holds the user put wait on the user, with no deadline, and say so ([`waiting_on`]).
//! - Every process that ends runs [`Effect::ProcessGone`] once; the session's own end runs [`Effect::SessionEnd`] once.
//! - A resume is single-flight: a second one while `Resuming` launches nothing ([`Effect::Join`]).
//! - Every prompt is one event, [`Event::Prompt`], through the cell's one door.

use super::super::queue::{Origin, Queue, Queued};
use super::super::wheel::Taken;
use super::Attach;
use super::turn_core::{HoldSource, KillWhy, TurnCore, TurnEffect, TurnEvent};
use runstav::methods::agents::SessionStatus;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use stjorn::cleared::Draft;

/// The hub's clock, in milliseconds.
pub type Stamp = u64;

/// Where a session is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum Life {
    /// Its first agent process is launching (EPOCH).
    Starting { epoch: u64 },
    /// Its agent process EPOCH runs: idle, or in a turn ([`Row::turn`]).  Whether it waits on a job it started is not
    /// kept here: it is read from the jobs that run ([`waiting_on`]); the process is closed when it has been idle on a
    /// job for `agents.close-idle-after` ([`Timer::CloseIdle`]).
    Live { epoch: u64 },
    /// No process: it was closed on purpose (WHY), and a wake or a send brings it back.
    Closed { why: CloseWhy },
    /// Its agent process EPOCH is launching again, for CAUSE, HOW; TRIES failed before, the next at RETRY_AT.  HOW is
    /// the launch's own, kept across its retries; a restart resumes the recorded conversation (it is not stored).
    Resuming {
        epoch: u64,
        cause: ResumeCause,
        #[serde(skip)]
        how: How,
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
    /// A resume that will not be tried again (WHY: its profile is gone, or the agent would not come back after TRIES
    /// launches) at AT: no process, the session kept; the user chooses (a send or `agents/resume` launches it again, a
    /// stop ends it).  A job's result waits in its queue.
    LaunchFailed {
        why: LaunchFail,
        tries: u32,
        at: Stamp,
    },
    /// Gone for good, for REASON (a tombstone, out of the list after `agents.ended-days`).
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
    /// A peer's or the hub's prompt to a closed session.
    Prompt,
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

/// How a launch gets its conversation ([`SessionCell::run_launch`] reads it from the row, its one home).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum How {
    /// The recorded conversation (`session/resume`, else `session/load`).
    #[default]
    Resume,
    /// A new conversation, told this first (a manager's restart or rotation; a resume that could not restore its
    /// conversation: the notice and the summary of what the old one left).
    Fresh(Box<Draft>),
    /// A fork (a rewind).
    Fork(Box<ForkHow>),
}

/// What a rewind's fork needs: ATTACH, its new conversation told TOLD first when the fork lands at its own level.  When
/// it lands at Summary instead (the agent cannot fork, or the fork failed), it is told SUMMARY and the user's MESSAGE;
/// with no message the summary waits, held, at the queue's front, so no turn starts unasked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForkHow {
    pub attach: Attach,
    pub told: Option<Draft>,
    pub summary: Draft,
    pub message: Option<String>,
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

impl AgentExit {
    /// The exit as one number: the code, else 128 plus the signal, else -1.
    pub fn status(&self) -> i64 {
        self.code
            .map_or_else(|| self.signal.map_or(-1, |s| 128 + i64::from(s)), i64::from)
    }
}

/// How the agent's process of a session that waits on the user after it, or that ended by it, exited.
pub fn exit_of(life: &Life) -> Option<&AgentExit> {
    match life {
        Life::Exited { exit, .. }
        | Life::Ended {
            reason: EndReason::AgentExit { exit },
            ..
        } => Some(exit),
        _ => None,
    }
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

/// A hold on the queue: no turn starts while any is set.  A source's stop of the turn running is `Pausing` until that
/// turn ends, then `Held`; only the source's owner lifts its `Held` ([`Source::owner`]).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "hold", rename_all = "kebab-case")]
pub enum Hold {
    /// SOURCE stops the turn running after its tool call (a Stop: at once); the turn's end makes it `Held`.  Dropped
    /// by the source ([`TurnEvent::DropPending`]): the turn runs on.
    Pausing { source: Source },
    /// The queue is held for SOURCE since the turn it stopped ended (or no turn ran when it asked).
    Held { source: Source },
    /// A turn that ended in an error, of KIND (the user's: a delivery or a new prompt lifts it).
    Error { kind: ErrorKind },
    /// The user's wheel.
    Wheel { wheel: WheelHold },
}

impl Hold {
    /// Whether only a job's result (its wake) lifts this hold: the hub's own Stop of a turn that waited on a job.
    pub fn lifted_by_wake(&self) -> bool {
        matches!(
            self,
            Hold::Pausing {
                source: Source::Hub
            } | Hold::Held {
                source: Source::Hub
            }
        )
    }
}

/// What kind of turn error holds the queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ErrorKind {
    /// The agent answered the prompt with an error.
    Prompt,
    /// The turn was cancelled (a pause landed, the agent cancelled it).
    Cancelled,
    /// The prompt could not go to the agent ([`TurnEvent::NotSent`]): it is at the front of the queue.
    NotSent,
}

/// Who asked a pause (stofn's [`HoldSource`], ordered for the set), or the user's Stop.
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
    /// `agents/stop` of a turn running.
    Stop,
    /// The hub's own Stop: a turn that waited on its running job past `agents.wait-refusals` ([`TurnEvent::HubStop`]).
    Hub,
}

impl Source {
    /// Who lifts this source's `Held` ([`TurnEvent::Lift`]): the budget's raise its own, the wheel's give its own, the
    /// hub's own Stop a job's result (a `wake:` prompt), the user (a delivery, their own prompt) every other source's.
    pub fn owner(self) -> Source {
        match self {
            Source::Budget => Source::Budget,
            Source::Wheel => Source::Wheel,
            Source::Hub => Source::Hub,
            _ => Source::User,
        }
    }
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

/// A turn's end in HOLDS, however it ended (an answer, a cancel, a Stop before its send, a swap, an exit, a restart):
/// each source pausing it holds the queue now, and a wheel being taken is held.  Whether a wheel was.
pub fn held_after_turn(holds: &mut Holds) -> bool {
    let pausing: Vec<Source> = holds
        .iter()
        .filter_map(|h| match h {
            Hold::Pausing { source } => Some(*source),
            _ => None,
        })
        .collect();
    for source in pausing {
        holds.remove(&Hold::Pausing { source });
        holds.insert(Hold::Held { source });
    }
    let wheel = holds.remove(&Hold::Wheel {
        wheel: WheelHold::Taking,
    });
    if wheel {
        holds.insert(Hold::Wheel {
            wheel: WheelHold::Held { base: None },
        });
    }
    wheel
}

/// Whether HOLD stands for the conversation a swap replaces (a revert's, a move's): the swap's `Reattach` lifts it.
fn bound_to_conversation(hold: &Hold) -> bool {
    matches!(
        hold,
        Hold::Pausing {
            source: Source::Revert | Source::Move
        } | Hold::Held {
            source: Source::Revert | Source::Move
        }
    )
}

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
    /// A restart cut a sent turn off: the relaunch writes its `Interrupted` entry (stop `Interrupted`, why
    /// `hub-restarted`) to the transcript before the queue goes on.
    Interrupted,
}

/// What `asession` keeps of a session's life (its identity columns are the launch's, [`super::Row`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Row {
    pub life: Life,
    /// When the session entered `life`'s state (a change of state's data alone keeps it): what the snapshot's `since`
    /// says, the same after a restart that keeps the state.
    pub since: Stamp,
    pub turn: TurnMark,
    /// The number of its last turn, over every process and hub that served it.  A turn's prompt goes to the agent only
    /// after the row with its number is on the disk, so no number names two turns that an agent worked on.
    pub turns: u64,
    /// A prompt of the session reached an agent ([`TurnCore::was_ever_told`]); it never goes back to false.
    pub told: bool,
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
            turns: 0,
            told: false,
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
    /// The copy that the conversation went on in is gone (WHY): no retry, and nothing new in its place.
    CopyGone { why: String },
    /// The agent did not start or would not resume (WHY): retried.
    Refused { why: String },
    /// The recorded conversation cannot be restored (WHY): the next attempt starts a new one, told NOTICE first.  Of a
    /// launch that was not a plain resume it is a refusal.
    Unrestorable {
        why: String,
        /// Not stored: the next attempt takes it at once.
        #[serde(skip)]
        notice: Option<Box<Draft>>,
    },
}

/// What happens to a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// Something for its process's turn core (a prompt, an answer, a Stop of a running turn, a hold …).
    Turn(TurnEvent),
    /// Something the agent process EPOCH did (its answer to a prompt, a permission request, the prompt on its way):
    /// dropped unless EPOCH is the process the row runs now.
    Proc { epoch: u64, ev: TurnEvent },
    /// The launch of EPOCH landed.
    Launched { epoch: u64 },
    /// The launch of EPOCH failed.
    LaunchFailed { epoch: u64, why: LaunchFail },
    /// A job it started ended: its wake (a prompt keyed `wake:JOB`).
    Wake { job: String, item: Queued },
    /// A prompt, ITEM (the user's, a peer's, the hub's; steered when `item.steer`, the profile's mode), through the one
    /// door ([`super::SessionCell::prompt`]); with IF_FREE only when the session is free.  To a session with no process
    /// it is queued, and the session resumed: by the user's from `Closed`, `Exited` or `LaunchFailed`, by any other
    /// from `Closed` (to an exited one it is refused: the user chooses).
    Prompt { item: Queued, if_free: bool },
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
    /// The hub closes its process on purpose, for WHY (idle on a job): a wake or a send brings it back.
    Close(CloseWhy),
    /// The process that just launched finds a job the session started still running (a restart while one ran): it
    /// waits for it, as before.
    JobsRunning,
    /// A timer an [`Effect::Arm`] set is due.
    Due(Timer),
    /// The launch under way is told ITEM first (a fork's summary, a fresh start's notice), the queue held when HOLD
    /// (a summary that waits for the user's message).
    Told { item: Option<Queued>, hold: bool },
    /// The launch waiting to run is done as HOW (a rewind's fork, a manager's fresh start): a launch under way, or one
    /// that has landed, keeps its own.
    Launching { how: How },
    /// The user's wheel ([`WheelOp`]), or the base measured for the wheel held.
    Wheel(WheelOp),
    /// The first message of its start, ITEM, that no process took: the row keeps it and says so, also a row that ended
    /// before an agent heard anything.
    NotTaken { item: Queued },
}

/// What the wheel asks of the session's core.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WheelOp {
    /// The user takes the wheel.
    Take,
    /// The user gives it back: the first prompt of the next turn is ITEM.
    Give(Queued),
    /// The held wheel's base (the step snapshot and history boundary, [`crate::wheel::HeldAt::to_store`]).
    Base(Option<String>),
}

/// What the core answered a [`WheelOp`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WheelAnswer {
    /// Taken (a running turn stops after its tool call, else the wheel is held at once).
    Taken,
    /// Taken already: nothing changed.
    Already,
    /// Given back.
    Given,
    /// Refused (WHY).
    Refused(String),
}

/// The timers a session arms.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Timer {
    /// The process has been idle on a job since turn TURN ended: closed when that still holds at the timer (no turn
    /// since, a job still running).
    CloseIdle { turn: u64 },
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
    /// The core's answer to a [`WheelOp`].
    Wheel(WheelAnswer),
}

/// Why an event was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The session has ended.
    Ended,
    /// Its agent exited (or its resume failed for good): only the user's prompt brings it back.
    Exited,
    /// IF_FREE, and the session is not free.
    NotFree,
}

/// What a session waits on now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WaitsOn {
    /// The user: WHAT they are to do; no deadline.
    User(UserWait),
    /// A job it started: no model request until its wake.
    Job,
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
    /// Its resume failed for good: a send or a resume launches it again, a stop ends it.
    LaunchFailed,
    /// Its queue is held (a Stop, an error, a pause): a delivery.
    Held,
    /// The user holds its wheel: the give.
    Wheel,
    /// A permission request.
    Permission,
}

/// The one writer: EV applied to ROW (and to CORE, its process's turn core, for a turn's events) at NOW under POLICY,
/// with what the shell is to do once the row is written.  Every change moves the row's version; a change of state
/// sets its `since`.  An ended session refuses everything ([`Refusal::Ended`]).
pub fn transition(
    row: &mut Row,
    core: &mut TurnCore,
    ev: Event,
    now: Stamp,
    policy: &Policy,
) -> Vec<Effect> {
    if let Event::NotTaken { item } = ev {
        let taken = item
            .request
            .as_deref()
            .is_some_and(|r| core.queue().took(r));
        // an ended row keeps no queue: that its agent was told says that the first message went
        if !taken && !(matches!(row.life, Life::Ended { .. }) && row.told) {
            core.not_sent(item);
            row.keep(core);
            row.rev += 1;
        }
        return Vec::new();
    }
    if matches!(row.life, Life::Ended { .. }) {
        return vec![Effect::Refused(Refusal::Ended)];
    }
    // a process's event is the running process's or nothing: a late answer of a process that is gone or replaced
    // (a cut-off turn's `cancelled`, a swap's old agent) changes neither the row nor its version
    if let Event::Proc { epoch, .. } = &ev
        && process(&row.life) != Some(*epoch)
    {
        return Vec::new();
    }
    let before = std::mem::discriminant(&row.life);
    let fx = step(row, core, ev, now, policy);
    // write-through: the core is the owner of the queue, the holds and the turn; the row is its copy for the store
    row.keep(core);
    if !matches!(fx.as_slice(), [Effect::Refused(_)]) {
        row.rev += 1;
        if std::mem::discriminant(&row.life) != before {
            row.since = now;
        }
    }
    fx
}

/// The epoch of the launch FX asks for (none: it asks for none).
pub fn launch_epoch(fx: &[Effect]) -> Option<u64> {
    fx.iter().find_map(|e| match e {
        Effect::Launch { epoch, .. } => Some(*epoch),
        _ => None,
    })
}

/// Why LIFE has no process while the session lives on, as the wire says it (none: it has one, or it ended).
pub fn closed_of(life: &Life) -> Option<runstav::methods::agents::Closed> {
    use runstav::methods::agents::Closed;
    match life {
        Life::Closed {
            why: CloseWhy::IdleOnJob,
        } => Some(Closed::IdleOnJob),
        Life::Closed {
            why: CloseWhy::Detached,
        } => Some(Closed::Detached),
        _ => None,
    }
}

/// Why LIFE ended, as the wire says it (none: it has not).
pub fn ended_of(life: &Life) -> Option<runstav::methods::agents::Ended> {
    use runstav::methods::agents::{Ended, EndedReason as R};
    let Life::Ended { reason, .. } = life else {
        return None;
    };
    let (reason, why) = match reason {
        EndReason::UserStop => (R::UserStop, None),
        EndReason::UserKill => (R::UserKill, None),
        EndReason::LockBroken { why } => (R::LockBroken, Some(why.clone())),
        EndReason::AgentExit { exit } => (
            R::AgentExit,
            Some(exit.stderr_tail.clone()).filter(|s| !s.is_empty()),
        ),
        EndReason::ResumeFailed { tries, why } => {
            (R::ResumeFailed, Some(format!("{tries} tries: {why}")))
        }
        EndReason::ProfileGone { name } => (R::ProfileGone, Some(name.clone())),
        EndReason::Unreadable { why } => (R::Unreadable, Some(why.clone())),
    };
    Some(Ended { reason, why })
}

/// The epoch of the process a live or waiting session runs (none: no process of the session's runs).
pub fn process(life: &Life) -> Option<u64> {
    match life {
        Life::Live { epoch } => Some(*epoch),
        _ => None,
    }
}

/// A new launch's epoch: above every earlier one (the last one's plus one, or past the row's version where the state
/// keeps none: each transition moves the version and starts at most one epoch).
fn next_epoch(row: &Row) -> u64 {
    match &row.life {
        Life::Starting { epoch }
        | Life::Live { epoch }
        | Life::Resuming { epoch, .. }
        | Life::Detached { epoch, .. } => epoch + 1,
        _ => row.rev + 1,
    }
}

/// ROW resuming for CAUSE: a new epoch and its launch.
fn resume(row: &mut Row, cause: ResumeCause) -> Vec<Effect> {
    let epoch = next_epoch(row);
    row.life = Life::Resuming {
        epoch,
        cause: cause.clone(),
        how: How::Resume,
        tries: 0,
        retry_at: None,
    };
    row.turn = TurnMark::Idle;
    vec![Effect::Launch { epoch, cause }]
}

/// ROW ended for REASON at NOW: its process's list first when it has one (with what CORE does about its process
/// ending), then the session's.  The prompts that never ran are dropped ([`TurnEffect::Discard`]: the core's, or the
/// row's when no process holds them), so a tombstone keeps no queue.
fn end(row: &mut Row, core: &mut TurnCore, reason: EndReason, now: Stamp) -> Vec<Effect> {
    let mut fx: Vec<Effect> = core
        .step(TurnEvent::Kill { why: KillWhy::User })
        .into_iter()
        .map(Effect::Turn)
        .collect();
    if process(&row.life).is_some() {
        fx.push(Effect::ProcessGone);
    }
    core.drop_queue();
    row.turn = TurnMark::Idle;
    row.life = Life::Ended {
        reason: reason.clone(),
        at: now,
    };
    fx.push(Effect::SessionEnd(reason));
    fx
}

/// ROW's process closed on purpose for WHY: the core stays, with its queue and holds, and nothing starts on it until the
/// next process launches.
fn close(row: &mut Row, core: &mut TurnCore, why: CloseWhy) -> Vec<Effect> {
    if process(&row.life).is_none() {
        return Vec::new();
    }
    row.turn = TurnMark::Idle;
    row.life = Life::Closed { why };
    core.no_process();
    vec![Effect::CloseProcess, Effect::ProcessGone]
}

impl Row {
    /// The row as CORE keeps the queue (with a turn's prompt that has not reached the agent at its front), the holds and,
    /// while a process runs, the turn.  The one way these three get into the row: at the end of every transition, and
    /// at the commit.
    pub fn keep(&mut self, core: &TurnCore) {
        if process(&self.life).is_some() {
            self.turn = core.mark();
        }
        self.turns = self.turns.max(core.turn());
        self.told |= core.was_ever_told();
        self.holds = core.holds();
        self.queue = core.kept();
    }
}

/// A turn that ended with a job running arms the process's close.
fn sync(core: &TurnCore, now: Stamp, policy: &Policy, fx: &mut Vec<Effect>, live: bool) {
    let idle_on_job = fx
        .iter()
        .any(|e| matches!(e, Effect::Turn(TurnEffect::EndTurn { waiting: true, .. })));
    if idle_on_job && live {
        arm_close(core, now, policy, fx);
    }
}

/// The process is idle on a job from NOW: its close is due after `agents.close-idle-after` (none: never).
fn arm_close(core: &TurnCore, now: Stamp, policy: &Policy, fx: &mut Vec<Effect>) {
    if let Some(after) = policy.close_idle {
        fx.push(Effect::Arm {
            at: now + after,
            timer: Timer::CloseIdle { turn: core.turn() },
        });
    }
}

/// EV through the session's turn core (the one core: with no process nothing starts on it, what reaches it waits in its
/// queue).
fn through_core(
    row: &Row,
    core: &mut TurnCore,
    ev: TurnEvent,
    now: Stamp,
    policy: &Policy,
) -> Vec<Effect> {
    let mut fx: Vec<Effect> = core.step(ev).into_iter().map(Effect::Turn).collect();
    sync(core, now, policy, &mut fx, process(&row.life).is_some());
    fx
}

/// What a prompt does to a session with no process (closed, exited, its resume failed for good).
enum Back {
    /// It waits in the core's queue and CAUSE resumes the session.
    Resume(ResumeCause),
    /// It waits in the core's queue for the user's choice (a wake to an exited session).
    Queue,
    /// Refused: the user chooses (a peer's prompt to an exited session).
    Refuse,
}

/// A prompt (a send or a wake, ITEM; steered when `item.steer`; with IF_FREE only to a free session) for the session
/// as it stands; with no process, BACK says what it does.
fn prompt(
    row: &mut Row,
    core: &mut TurnCore,
    (item, if_free): (Queued, bool),
    back: Back,
    now: Stamp,
    policy: &Policy,
) -> Vec<Effect> {
    if if_free && process(&row.life).is_none() {
        // a session with no process running is not free
        return vec![Effect::Refused(Refusal::NotFree)];
    }
    match &row.life {
        Life::Live { .. } => {
            let steer_mode = item.steer;
            through_core(
                row,
                core,
                TurnEvent::Send {
                    item,
                    steer_mode,
                    if_free,
                },
                now,
                policy,
            )
        }
        Life::Starting { epoch } | Life::Resuming { epoch, .. } => {
            let epoch = *epoch;
            core.enqueue(item);
            vec![Effect::Join { epoch }]
        }
        Life::Detached { .. } => {
            core.enqueue(item);
            Vec::new()
        }
        Life::Closed { .. } | Life::Exited { .. } | Life::LaunchFailed { .. } => match back {
            Back::Resume(cause) => {
                core.enqueue(item);
                resume(row, cause)
            }
            Back::Queue => {
                core.enqueue(item);
                Vec::new()
            }
            Back::Refuse => vec![Effect::Refused(Refusal::Exited)],
        },
        Life::Ended { .. } => vec![Effect::Refused(Refusal::Ended)],
    }
}

fn step(row: &mut Row, core: &mut TurnCore, ev: Event, now: Stamp, policy: &Policy) -> Vec<Effect> {
    match ev {
        // the session's one core takes it, with a process or without (nothing starts on a core with none)
        Event::Turn(ev) => through_core(row, core, ev, now, policy),
        // the epoch was checked by `transition`: this is the running process's
        Event::Proc { ev, .. } => through_core(row, core, ev, now, policy),
        Event::JobsRunning => {
            if process(&row.life).is_none() || core.status() != SessionStatus::Idle {
                return Vec::new();
            }
            // it waits on that job now: the close is due after `agents.close-idle-after`
            let mut fx = Vec::new();
            arm_close(core, now, policy, &mut fx);
            fx
        }
        Event::Launched { epoch } => {
            let landed = matches!(
                row.life,
                Life::Starting { epoch: e } | Life::Resuming { epoch: e, .. } if e == epoch
            );
            if !landed {
                // a launch of an older epoch that lands late: not this session's process
                return Vec::new();
            }
            row.life = Life::Live { epoch };
            // the same core, its per-process fields reset
            core.launched();
            let mut fx = vec![Effect::Install { epoch }];
            fx.extend(core.start_next().into_iter().map(Effect::Turn));
            sync(core, now, policy, &mut fx, true);
            fx
        }
        Event::LaunchFailed { epoch, why } => {
            let (cause, how, tries) = match &row.life {
                Life::Starting { epoch: e } if *e == epoch => (None, How::Resume, 0),
                Life::Resuming {
                    epoch: e,
                    cause,
                    how,
                    tries,
                    ..
                } if *e == epoch => (Some(cause.clone()), how.clone(), *tries),
                _ => return Vec::new(),
            };
            let tries = tries + 1;
            // the recorded conversation cannot be restored: the next attempt, at once and under a new epoch, starts a
            // new one told what happened; of any other launch it is a refusal
            let why = match (why, &how, &cause) {
                (
                    LaunchFail::Unrestorable {
                        notice: Some(notice),
                        ..
                    },
                    How::Resume,
                    Some(cause),
                ) => {
                    let epoch = epoch + 1;
                    // the fallback is not a failed try: the budget counts the launches that are refused
                    row.life = Life::Resuming {
                        epoch,
                        cause: cause.clone(),
                        how: How::Fresh(notice),
                        tries: tries - 1,
                        retry_at: None,
                    };
                    return vec![Effect::Launch {
                        epoch,
                        cause: cause.clone(),
                    }];
                }
                (LaunchFail::Unrestorable { why, .. }, ..) => LaunchFail::Refused { why },
                (why, ..) => why,
            };
            // a first start that fails is the start's failure (the caller is told; no session was made)
            let Some(cause) = cause else {
                return match why {
                    LaunchFail::ProfileGone { name } => {
                        end(row, core, EndReason::ProfileGone { name }, now)
                    }
                    LaunchFail::Refused { why }
                    | LaunchFail::CopyGone { why }
                    | LaunchFail::Unrestorable { why, .. } => {
                        end(row, core, EndReason::ResumeFailed { tries, why }, now)
                    }
                };
            };
            // a resume is tried again at its backoff; one whose profile is gone, or past the last try, waits for the
            // user, the session kept
            let wait = match &why {
                LaunchFail::ProfileGone { .. } | LaunchFail::CopyGone { .. } => None,
                _ => RESUME_BACKOFF.get(tries as usize - 1),
            };
            let Some(wait) = wait else {
                row.turn = TurnMark::Idle;
                row.life = Life::LaunchFailed {
                    why,
                    tries,
                    at: now,
                };
                return Vec::new();
            };
            let at = now + wait;
            row.life = Life::Resuming {
                epoch,
                cause,
                how,
                tries,
                retry_at: Some(at),
            };
            vec![Effect::Arm {
                at,
                timer: Timer::Retry,
            }]
        }
        Event::Wake { job, item } => {
            // one that waits in the queue already is not queued twice; a closed session is brought back for it
            let queued = item.key.as_deref().is_some_and(|k| core.queue().has_key(k));
            if queued && !matches!(row.life, Life::Closed { .. }) {
                return Vec::new();
            }
            // a job's result lifts the hub's own hold on the queue whatever the session's life is (the core of a session
            // with no process takes it too), unless the session has ended
            if !matches!(row.life, Life::Ended { .. }) {
                core.lift_for_wake();
            }
            if queued {
                return resume(row, ResumeCause::Wake(job));
            }
            // a wake brings a closed session back; an exited one waits for the user, its wake queued
            let back = if matches!(row.life, Life::Closed { .. }) {
                Back::Resume(ResumeCause::Wake(job))
            } else {
                Back::Queue
            };
            prompt(row, core, (item, false), back, now, policy)
        }
        Event::Prompt { item, if_free } => {
            // the user's prompt brings back any session with no process; another's only a closed one
            let back = if item.origin == Origin::User {
                Back::Resume(ResumeCause::UserSend)
            } else if matches!(row.life, Life::Closed { .. }) {
                Back::Resume(ResumeCause::Prompt)
            } else {
                Back::Refuse
            };
            prompt(row, core, (item, if_free), back, now, policy)
        }
        Event::Resume => match &row.life {
            Life::Closed { .. } | Life::Exited { .. } | Life::LaunchFailed { .. } => {
                resume(row, ResumeCause::UserSend)
            }
            Life::Starting { epoch } | Life::Resuming { epoch, .. } => {
                vec![Effect::Join { epoch: *epoch }]
            }
            _ => Vec::new(),
        },
        Event::Detach(swap) => {
            let Some(epoch) = process(&row.life) else {
                return Vec::new();
            };
            let mut fx = through_core(row, core, TurnEvent::Detach, now, policy);
            fx.push(Effect::ProcessGone);
            let deadline = now + DETACH_DEADLINE;
            row.turn = TurnMark::Idle;
            row.life = Life::Detached {
                epoch,
                swap,
                deadline,
            };
            fx.push(Effect::Arm {
                at: deadline,
                timer: Timer::DetachDue,
            });
            fx
        }
        Event::Reattach => {
            let Life::Detached { swap, .. } = &row.life else {
                return Vec::new();
            };
            let cause = match swap {
                SwapKind::Rewind => ResumeCause::Rewind,
                SwapKind::Rotate => ResumeCause::Rotate,
                SwapKind::Move => ResumeCause::Move,
            };
            // the old conversation is gone, and with it the holds bound to it (a revert's own, a move's); a hold the
            // user set stays until they lift it
            core.retain_holds(|h| !bound_to_conversation(h));
            resume(row, cause)
        }
        Event::Exited(exit) => {
            if process(&row.life).is_none() {
                // no process of this session's runs: a launch's own failure comes as `LaunchFailed`
                return Vec::new();
            }
            let mut fx: Vec<Effect> = core
                .step(TurnEvent::Exited)
                .into_iter()
                .map(Effect::Turn)
                .collect();
            row.turn = TurnMark::Idle;
            fx.push(Effect::ProcessGone);
            row.life = Life::Exited {
                exit: exit.clone(),
                at: now,
            };
            if exit.stop_due {
                // the hub ended it at a Stop's deadline: the user chooses
                return fx;
            }
            match policy.after_exit {
                AfterExit::Wait => {}
                AfterExit::End => {
                    row.life = Life::Ended {
                        reason: EndReason::AgentExit { exit: exit.clone() },
                        at: now,
                    };
                    fx.push(Effect::SessionEnd(EndReason::AgentExit { exit }));
                }
                AfterExit::Relaunch => {
                    row.relaunches
                        .retain(|at| now.saturating_sub(*at) < RELAUNCH_WINDOW);
                    if row.relaunches.len() < policy.relaunch_limit as usize {
                        row.relaunches.push(now);
                        fx.extend(resume(row, ResumeCause::Exit));
                    }
                }
            }
            fx
        }
        Event::LockBroken(why) => end(row, core, EndReason::LockBroken { why }, now),
        Event::Kill => end(row, core, EndReason::UserKill, now),
        Event::Stop => match &row.life {
            Life::Live { .. } if core.status() == SessionStatus::Busy => {
                through_core(row, core, TurnEvent::Stop, now, policy)
            }
            Life::Exited { exit, .. } => {
                let exit = exit.clone();
                end(row, core, EndReason::AgentExit { exit }, now)
            }
            _ => end(row, core, EndReason::UserStop, now),
        },
        // a close timer of an idle that ended since (a turn ran) changes nothing; the shell checked that a job still
        // runs.  A hold on the queue does not stop it: the holds stay in the row
        Event::Due(Timer::CloseIdle { turn }) => {
            let idle = matches!(row.life, Life::Live { .. })
                && core.status() == SessionStatus::Idle
                && core.turn() == turn;
            if idle {
                close(row, core, CloseWhy::IdleOnJob)
            } else {
                Vec::new()
            }
        }
        Event::Close(why) => close(row, core, why),
        Event::Due(Timer::Retry) => match &row.life {
            Life::Resuming {
                epoch,
                cause,
                how,
                tries,
                retry_at: Some(_),
            } => {
                let (epoch, cause, how, tries) = (epoch + 1, cause.clone(), how.clone(), *tries);
                row.life = Life::Resuming {
                    epoch,
                    cause: cause.clone(),
                    how,
                    tries,
                    retry_at: None,
                };
                vec![Effect::Launch { epoch, cause }]
            }
            _ => Vec::new(),
        },
        Event::Due(Timer::DetachDue) => {
            if !matches!(row.life, Life::Detached { .. }) {
                return Vec::new();
            }
            row.life = Life::Closed {
                why: CloseWhy::Detached,
            };
            Vec::new()
        }
        Event::Told { item, hold } => {
            if !matches!(row.life, Life::Starting { .. } | Life::Resuming { .. }) {
                return Vec::new();
            }
            core.told(item, hold);
            Vec::new()
        }
        Event::Wheel(op) => {
            let turn = |fx: Vec<TurnEffect>, answer| {
                let mut out: Vec<Effect> = fx.into_iter().map(Effect::Turn).collect();
                out.push(Effect::Wheel(answer));
                out
            };
            match op {
                WheelOp::Take => match core.take_wheel() {
                    Ok((Taken::Already, _)) => vec![Effect::Wheel(WheelAnswer::Already)],
                    Ok((_, fx)) => turn(fx, WheelAnswer::Taken),
                    Err(e) => vec![Effect::Wheel(WheelAnswer::Refused(e.message().to_string()))],
                },
                WheelOp::Give(item) => match core.give_wheel(item) {
                    Ok(fx) => turn(fx, WheelAnswer::Given),
                    Err(e) => vec![Effect::Wheel(WheelAnswer::Refused(e.message().to_string()))],
                },
                WheelOp::Base(base) => {
                    core.set_wheel_base(base);
                    Vec::new()
                }
            }
        }
        Event::Launching { how } => {
            if let Life::Resuming {
                how: kept,
                retry_at: None,
                ..
            } = &mut row.life
            {
                *kept = how;
            }
            Vec::new()
        }
        // `transition` took it before the step
        Event::NotTaken { .. } => Vec::new(),
    }
}

/// ROW after a restart at NOW, and what the hub does to bring it back ([`Row`]'s restart story), read from the row
/// alone.  A second restart changes nothing more.
///
/// - A process that ran is gone: `Starting` and `Live` resume (a new epoch); a resume waiting on its retry
///   is retried now under a new epoch, its tries kept, and a launch under way is launched again under its own (none
///   of it ran); a swap that never got its new conversation is `Closed`; `Closed`, `Exited`, `LaunchFailed` and
///   `Ended` stay.
/// - A turn whose prompt never reached the agent is at the queue's front already; one that reached it is over: the
///   row marks it [`TurnMark::Interrupted`], the relaunch writes its `Interrupted` entry and orphans its running tool
///   calls as the transcript is read back, and the queue goes on after it.
/// - The holds held already stay.  Of the sources pausing the turn the restart cut off, the user's (a Stop,
///   `agents/pause`) hold the queue now and the others (a budget, the supervisor, a manager, a revert, a move) drop
///   with the turn; a wheel being taken is held.
pub fn restart(row: &Row, now: Stamp) -> (Row, Vec<Effect>) {
    let mut r = row.clone();
    r.rev += 1;
    let before = std::mem::discriminant(&r.life);
    // a sent turn's end is written at the relaunch (an `Interrupted` entry), once: a second restart keeps the mark
    let cut = matches!(
        r.turn,
        TurnMark::Sent | TurnMark::Cancelling | TurnMark::Interrupted
    );
    r.turn = TurnMark::Idle;
    r.holds.retain(|h| match h {
        Hold::Pausing { source } => matches!(source, Source::Stop | Source::User),
        _ => true,
    });
    held_after_turn(&mut r.holds);
    let mut fx = Vec::new();
    match r.life.clone() {
        Life::Starting { .. } | Life::Live { .. } => {
            fx = resume(&mut r, ResumeCause::Restart);
        }
        Life::Resuming {
            epoch,
            cause,
            tries,
            retry_at,
            ..
        } => {
            // one waiting on its retry is retried now, under a new epoch; a launch under way (none of it ran) is
            // launched again under its own, so a second restart changes nothing; the recorded conversation resumes
            let epoch = if retry_at.is_some() { epoch + 1 } else { epoch };
            r.life = Life::Resuming {
                epoch,
                cause: cause.clone(),
                how: How::Resume,
                tries,
                retry_at: None,
            };
            fx.push(Effect::Launch { epoch, cause });
        }
        Life::Detached { .. } => {
            r.life = Life::Closed {
                why: CloseWhy::Detached,
            };
        }
        Life::Closed { .. }
        | Life::Exited { .. }
        | Life::LaunchFailed { .. }
        | Life::Ended { .. } => {}
    }
    if cut && matches!(r.life, Life::Resuming { .. }) {
        r.turn = TurnMark::Interrupted;
    }
    if std::mem::discriminant(&r.life) != before {
        r.since = now;
    }
    (r, fx)
}

/// ROW, which ended, as one with no process at NOW: its user goes on with the conversation, and any door brings a process
/// back. None for a session that has not ended.
pub fn reopened(row: &Row, now: Stamp) -> Option<Row> {
    matches!(row.life, Life::Ended { .. }).then(|| Row {
        life: Life::Closed {
            why: CloseWhy::Detached,
        },
        since: now,
        rev: row.rev + 1,
        ..row.clone()
    })
}

/// The session's turn core as the store has it, made once when its cell is made (a new session's, or one read back at
/// the hub's start): its queue, its holds and its turns' count.  The core then lives as long as the cell, across
/// launches ([`TurnCore::launched`]).
pub fn core_of(row: &Row) -> TurnCore {
    let mut core = TurnCore::restored(row.queue.clone(), row.holds.clone(), row.turns);
    if row.told {
        core.mark_told();
    }
    core
}

/// What ROW (with CORE) waits on, derived, never stored; none while a turn runs and asks nothing.  JOBS: a job the
/// session started runs now (the exec registry's, read by the caller).  In this order: a hold on the queue is the
/// user's to lift (`Held`), else a running job is waited on, else the next message.
pub fn waiting_on(row: &Row, core: &TurnCore, jobs: bool) -> Option<WaitsOn> {
    // a hold the user lifts is theirs to lift; one only a job's result lifts waits on the job while it runs
    let idle = |holds: &Holds| {
        if holds.iter().any(|h| !h.lifted_by_wake()) {
            Some(WaitsOn::User(UserWait::Held))
        } else if jobs {
            Some(WaitsOn::Job)
        } else if !holds.is_empty() {
            Some(WaitsOn::User(UserWait::Held))
        } else {
            Some(WaitsOn::User(UserWait::Message))
        }
    };
    match &row.life {
        Life::Live { .. } => {
            if core.status() == SessionStatus::Busy {
                return core.asking().then_some(WaitsOn::User(UserWait::Permission));
            }
            if core.wheel().is_some() {
                return Some(WaitsOn::User(UserWait::Wheel));
            }
            idle(&row.holds)
        }
        Life::Closed { .. } => idle(&row.holds),
        Life::Starting { .. } => Some(WaitsOn::Hub { at: None }),
        Life::Resuming { retry_at, .. } => Some(WaitsOn::Hub { at: *retry_at }),
        Life::Detached { deadline, .. } => Some(WaitsOn::Hub {
            at: Some(*deadline),
        }),
        Life::Exited { .. } => Some(WaitsOn::User(UserWait::Exited)),
        Life::LaunchFailed { .. } => Some(WaitsOn::User(UserWait::LaunchFailed)),
        Life::Ended { .. } => None,
    }
}

/// The status a session shows, derived the one way for the process's snapshot, the processless cell's and `status_of`:
/// the core's while a process runs (an idle one that waits on a job running is `Waiting`), else what the life says.
pub fn status_of(row: &Row, core: &TurnCore, jobs: bool) -> SessionStatus {
    let waits = || waiting_on(row, core, jobs) == Some(WaitsOn::Job);
    match &row.life {
        Life::Live { .. } => match core.status() {
            SessionStatus::Idle if waits() => SessionStatus::Waiting,
            s => s,
        },
        Life::Closed { .. } if waits() => SessionStatus::Waiting,
        Life::Closed { .. } | Life::Detached { .. } => SessionStatus::Idle,
        Life::Starting { .. } | Life::Resuming { .. } => SessionStatus::Starting,
        Life::Exited { .. } | Life::LaunchFailed { .. } | Life::Ended { .. } => {
            SessionStatus::Exited
        }
    }
}

/// What a publish tells editors of a session: the row's version, its status and what it waits on.  Derived from the row,
/// the core and the running jobs, never stored; a publish never moves the version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Publication {
    pub rev: u64,
    pub status: SessionStatus,
    pub waiting: Option<WaitsOn>,
}

/// What a publish of ROW (with CORE and the running JOBS) tells.
pub fn publication(row: &Row, core: &TurnCore, jobs: bool) -> Publication {
    Publication {
        rev: row.rev,
        status: status_of(row, core, jobs),
        waiting: waiting_on(row, core, jobs),
    }
}
