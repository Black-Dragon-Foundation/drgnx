//! A session's turn, queue, Stop and permission choices, without I/O (docs/develop/hub.md, "A session's turn"): when
//! a prompt starts a turn or waits in the queue, when a turn ends and what follows it, what a Stop, a pause after a
//! tool call or a kill does to the turn, which permission requests the user is asked and when each is answered or
//! cancelled, and when an event pair is sent.  The shell ([`super::Session`]) does the I/O and feeds every event
//! through [`TurnCore::step`]; the entries, steps and transcript stay with `State::apply` and the shell.
//!
//! The edges the shell keeps: a turn's `PromptDone` or `PromptFailed` comes after its `StartTurn`, and after every
//! update the agent sent in that turn (the reader drains them first); a `PermissionAsked` names the turn that was
//! running when the reader received the request; a `Kill` for a stop's deadline names the turn that Stop stopped; a
//! turn's prompt goes to the agent only when its `Sending` step answers `Prompt` (the hub's end, a Stop, the agent's
//! exit or the user's kill may come between the turn's start and its send: the hub's end, the Stop and the exit then
//! put the prompt back at the front of the queue, the user's kill names it with what it discards), and its line is
//! written only while [`TurnCore::writes`] says so, in one step with `Written`.  Each turn whose `Sending` answered
//! `Prompt` gets a `Written` or a `NotSent`, within the shell's limits, unless one of those events came first.

use super::super::queue::{Origin, Out, Queue, Queued};
use super::super::wheel::Taken;
use super::life::{ErrorKind, Hold, Holds, Source, TurnMark, WheelHold, held_after_turn};
use runstav::methods::agents::SessionStatus;

// who holds a running turn: in `stofn`, so the budget, the supervisor and the manager (`stjorn`) name it too
pub use stofn::origin::HoldSource;

/// What happens to a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TurnEvent {
    /// A prompt arrives.  STEER_MODE: the profile's mode is `steer` (the prompt goes ahead of the ordinary queued ones
    /// while a turn runs).  IF_FREE: a turn or nothing (`agents/send` with `if_free`).
    Send {
        item: Queued,
        steer_mode: bool,
        if_free: bool,
    },
    /// The agent answered turn TURN's prompt; CANCELLED: its stop reason is `cancelled`.  JOBS: a job the session
    /// started still runs.  The answer of a turn a [`TurnEvent::Detach`] cut off never gets here: it belongs to a
    /// process the row no longer runs ([`super::life::Event::Proc`]).
    PromptDone {
        turn: u64,
        cancelled: bool,
        jobs: bool,
    },
    /// Turn TURN's prompt failed; CLOSED: the agent's connection closed.
    PromptFailed { turn: u64, closed: bool, jobs: bool },
    /// The session's conversation is being swapped (a rewind): a running turn is cancelled and cut off (its later
    /// answer changes nothing), a prompt that has not reached the agent goes back to the queue's front, and no turn
    /// starts until [`TurnEvent::Reattach`]; a prompt sent meanwhile queues, and a Stop holds the queue.
    #[cfg_attr(not(test), allow(dead_code, reason = "sent by the rewind"))]
    Detach,
    /// The new conversation is live: TOLD (a summary, the user's message) goes ahead of the queue, as
    /// [`TurnCore::resume`]'s does; then, unless the queue is held, the next prompt starts.
    Reattach { told: Option<Out> },
    /// The user's Stop: `Pausing{Stop}`, the user's to lift.
    Stop,
    /// The hub's own Stop (an agent that waited on its running job past `agents.wait-refusals`): `Pausing{Hub}`, as a
    /// Stop otherwise; a job's result (a `wake:` prompt) lifts it, the user's delivery does not.
    HubStop,
    /// The pause, which cancels once the running tool call completes (`Hub::cancel_after_tool`): SOURCE is `Pausing`
    /// the turn, and `Held` once it ends; with no turn running, `Held` at once.  Each source's hold is its own.
    PauseAfterTool { source: HoldSource },
    /// SOURCE no longer pauses the turn running (a budget raise drops the budget's only): a turn that no other source
    /// pauses goes on past its next tool call.  A `Held` stays (see `Lift`).
    DropPending { source: HoldSource },
    /// BY lifts SOURCE's `Held`, FIRST going ahead of the queue (the raise's continue); refused unless BY is the
    /// source's owner ([`Source::owner`]).  The next turn starts only when nothing holds the queue then.
    Lift {
        source: Source,
        by: Source,
        first: Option<Queued>,
    },
    /// The agent's process is to end.
    Kill { why: KillWhy },
    /// The matrix asks the user about permission request REQUEST, which the agent sent during TURN, through matrix
    /// card CARD when the store made one.
    PermissionAsked {
        request: u64,
        turn: u64,
        card: Option<i64>,
    },
    /// The user answered REQUEST (or settled its matrix card).
    PermissionAnswered { request: u64 },
    /// The user's Stop of turn TURN only: nothing when that turn does not run.
    StopTurn { turn: u64 },
    /// A tool call completed or failed.
    ToolCompleted,
    /// The queue was edited (`agents/do`, the freshness gate's notice).
    QueueEdited(QueueEdit),
    /// The agent's process exited.
    Exited,
    /// The shell is about to hand turn TURN's prompt to the agent (`Session::turn`).
    Sending { turn: u64 },
    /// Turn TURN's prompt must not go: the deny list keeps something that it comes from.  It leaves the queue, and the
    /// turn never ran.  Only before `Sending`.
    Withheld { turn: u64 },
    /// Turn TURN's prompt line is on its way to the agent: a `session/cancel` sent from now on reaches it after the
    /// prompt.  A cancel decided between `Sending` and this waited for it.
    Written { turn: u64 },
    /// Turn TURN's prompt cannot go to the agent: its queue was not on the disk within the limit, or the agent takes no
    /// line.  The turn ends, and the prompt waits at the front of the queue, which an error holds.
    NotSent { turn: u64, jobs: bool },
    /// The provider cleared old tool results out of the session's context (the gateway saw an applied clear): one more
    /// clear cycle begins.
    Cleared,
    /// The gateway saw a request of the session carry TOKENS of input, when the clearing trigger is TRIGGER tokens (0:
    /// clearing is off).  At 80 % of the trigger the session is told once for the clear cycle to write down what it
    /// learned ([`CLEAR_STEER`]).
    ContextInput { tokens: u64, trigger: u32 },
}

/// What a session is told, once for each clear cycle, when its context nears the clearing trigger.
pub const CLEAR_STEER: &str = "Context clears soon: write what you learned with `memory op=write`.";

/// Why the agent's process ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KillWhy {
    /// `agents/kill`, or `agents/stop` with no turn running.
    User,
    /// The hub ends: nothing is held for a Stop, and the queue stays on disk for the next start.
    HubEnding,
    /// A Stop's deadline for TURN: the process ends only if that turn still runs.
    StopDue { turn: u64 },
}

/// An edit of the queue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QueueEdit {
    /// The held queue is released and the next prompt sent.
    Deliver,
    /// The waiting prompt of this number is removed.
    Unqueue(u64),
    /// The text of the waiting prompt of this number is replaced; an empty text removes it.
    Requeue(u64, String),
    /// TEXT goes ahead of the ordinary queued prompts, without starting a turn (the freshness gate's notice).
    SteerIn(Out),
    /// The user gave the wheel back: ITEM goes first, the hold lifts and the next prompt starts.
    Resume(Queued),
}

/// What the shell does about a step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TurnEffect {
    /// Refused: the session has exited, or its process is ending for good (the user's kill, a Stop's deadline; the
    /// hub's end is not: a prompt sent then waits on disk for the next start).
    Exited,
    /// Refused: `if_free`, and the session is not free.
    NotFree,
    /// A Stop with no turn running: the hub ends the session.
    NotRunning,
    /// Refused: no such queued prompt.
    NoSuchItem,
    /// Refused: no such permission request waits (answered or cancelled already).
    NoSuchRequest,
    /// Refused: a `Lift` by someone who does not own the hold.
    NotOwner,
    /// Turn TURN starts with ITEM: its prompt is to go to the agent ([`TurnEvent::Sending`] says whether it still
    /// does).
    StartTurn { turn: u64, item: Queued },
    /// Turn TURN's prompt goes to the agent now (with a `Persist`: it leaves the queue on disk).
    Prompt { turn: u64 },
    /// Turn TURN's prompt never reached the agent: it is back at the front of the queue (the hub's end, a Stop, or
    /// the agent's exit), or gone (`Withheld`). What the turn began (its entry, its step) is undone.
    PutBack { turn: u64 },
    /// The user's kill drops these prompts, which never reached the agent (the queue, and a turn not yet sent).
    Discard(Vec<Queued>),
    /// Turn TURN ended.  WAITING: on a job (no model request until the wake); PAUSED: the queue is held.
    EndTurn {
        turn: u64,
        waiting: bool,
        paused: bool,
    },
    /// The agent is told to cancel the turn (`session/cancel`).
    CancelTurn,
    /// The Stop's deadline for TURN: a `Kill` with [`KillWhy::StopDue`] after `STOP_ANSWER`.
    ArmStopDeadline { turn: u64 },
    /// The agent's process group ends.
    KillProcess,
    /// The request waits for the user, in the snapshot.
    Hold { request: u64 },
    /// The user's answer goes to the agent.
    Answer { request: u64 },
    /// The request is answered cancelled.
    Cancel { request: u64 },
    /// Matrix card CARD is withdrawn: every request that waited on it was answered cancelled, so nobody answers it.
    Withdraw { card: i64 },
    /// The queue and the pause are kept on disk ([`TurnCore::kept`]).
    Persist,
    /// The user's wheel is held now (the turn the take stopped no longer runs, or none ran): its boundary is taken
    /// and `agent-wheel held` goes out.
    WheelHeld,
    /// The snapshot changed: its change number goes up and the cell's publisher looks again.
    Announce,
}

/// See the module.
#[derive(Debug)]
#[cfg_attr(test, derive(Clone))]
pub struct TurnCore {
    status: SessionStatus,
    /// Prompts waiting for the turn to end (or held).
    queue: Queue,
    /// What holds the queue: no turn starts while any is set.  A source pausing the turn running (`Pausing`, a wheel
    /// being taken) cancels it once its tool call completes and holds the queue (`Held`) when it ends, whatever came
    /// between; each `Held` is lifted by its owner only (the user's by a delivery or a new prompt, the budget's by its
    /// raise, the wheel's by the give).
    holds: Holds,
    /// The turn running, counting from 1.
    turn: u64,
    /// The prompt of the turn running while the shell has not handed it to the agent.
    unsent: Option<Queued>,
    /// A prompt of this session has reached an agent: its conversation holds something ([`TurnCore::was_ever_told`]).
    told: bool,
    /// The agent was told to cancel this turn.
    cancelling: bool,
    /// The turn whose prompt the shell is handing to the agent (after `Sending`, before `Written`), with its prompt: the
    /// shell awaits in between (the transcript and the row, on the disk), and a `session/cancel` written then would reach
    /// the agent before its prompt.  What ends the turn before its line is written puts the prompt back in the queue
    /// ([`TurnCore::take_unwritten`]).
    unwritten: Option<(u64, Queued)>,
    /// A cancel that waits for that turn's `Written`, and whether a Stop's deadline is armed with it.
    cancel_on_write: Option<(u64, bool)>,
    /// A Stop armed its deadline for this turn.
    stopped: bool,
    /// The process is being ended (a kill, a Stop's deadline): no turn starts, and unless the hub is ending, no prompt
    /// is taken.
    killed: bool,
    /// The hub is ending: a turn's end holds nothing and starts nothing, and no event pair is armed or sent.
    ending: bool,
    /// The requests the user is asked, oldest first, with the matrix card each waits on.
    held: Vec<(u64, Option<i64>)>,
    /// The conversation is being swapped: nothing starts.
    detached: bool,
    /// The clears the provider applied to this session's context: the clear cycle's number.  This core is the one owner
    /// of the count; the gateway only reports ([`TurnEvent::Cleared`]).
    clears: u64,
    /// The clear cycle whose steer ([`CLEAR_STEER`]) was queued: at most one for each cycle.
    steered: Option<u64>,
}

impl Default for TurnCore {
    fn default() -> Self {
        TurnCore {
            status: SessionStatus::Starting,
            queue: Queue::default(),
            holds: Holds::new(),
            turn: 0,
            unsent: None,
            told: false,
            cancelling: false,
            unwritten: None,
            cancel_on_write: None,
            stopped: false,
            killed: false,
            ending: false,
            held: Vec::new(),
            detached: false,
            clears: 0,
            steered: None,
        }
    }
}

impl TurnCore {
    pub fn new() -> TurnCore {
        TurnCore::default()
    }

    /// A new process's core, from what the session's row keeps: QUEUE, HOLDS and TURN, the number of its last turn (the
    /// count goes on, so a stop of a turn from before a restart names no later one).  Nothing starts until it is ready.
    pub fn restored(queue: Queue, holds: Holds, turn: u64) -> TurnCore {
        TurnCore {
            queue,
            holds,
            turn,
            ..TurnCore::default()
        }
    }

    /// Whether a prompt of this session ever reached an agent, over every process and hub that served it.
    pub fn was_ever_told(&self) -> bool {
        self.told
    }

    /// Whether turn TURN is still to send: nothing has put its prompt back or taken it.
    pub fn is_unsent(&self, turn: u64) -> bool {
        turn == self.turn && self.unsent.is_some()
    }

    /// The row of the session says that a prompt of it reached an agent.
    pub fn mark_told(&mut self) {
        self.told = true;
    }

    /// The hub ended the process at a Stop's deadline (not at the hub's end): its exit is no exit of its own.
    pub fn stop_killed(&self) -> bool {
        self.killed && !self.ending
    }

    /// The user is asked about a permission request of the turn running.
    pub fn asking(&self) -> bool {
        !self.held.is_empty()
    }

    pub fn step(&mut self, ev: TurnEvent) -> Vec<TurnEffect> {
        use TurnEffect as E;
        match ev {
            TurnEvent::Send {
                item,
                steer_mode,
                if_free,
            } => {
                // the same message again: it was taken, and nothing changes
                if item.request.as_deref().is_some_and(|r| self.queue.took(r)) {
                    return Vec::new();
                }
                // a process ending for good runs nothing more: the sender keeps what it sent (the hub's end keeps the
                // queue on disk instead)
                if self.status == SessionStatus::Exited || (self.killed && !self.ending) {
                    return vec![E::Exited];
                }
                if if_free && !self.is_free() {
                    return vec![E::NotFree];
                }
                let idle = self.idle();
                // only the user's own prompt lifts the user's holds; a peer's or a job's result queues behind them.  A
                // job's result lifts the hub's own (the cancel of a turn that waited on it)
                let users = item.origin == Origin::User;
                if item.key.as_deref().is_some_and(|k| k.starts_with("wake:")) {
                    self.lift_for_wake();
                }
                let mut item = item;
                item.steer = !idle && steer_mode;
                if let Some(request) = &item.request {
                    self.queue.note_request(request);
                }
                self.queue.note_told(&item.told);
                self.queue.put(item);
                if idle && users {
                    self.lift_held();
                }
                let mut fx = vec![E::Persist];
                if idle {
                    fx.extend(self.start_next());
                }
                fx.push(E::Announce);
                fx
            }
            TurnEvent::PromptDone {
                cancelled, jobs, ..
            } => {
                // a cancel the hub asked for (a Stop, a pause) holds the queue by its own hold already
                let error =
                    (cancelled && !self.ending && !self.cancelling).then_some(ErrorKind::Cancelled);
                self.finish(error, jobs)
            }
            TurnEvent::PromptFailed { closed, jobs, .. } => {
                self.finish((!closed && !self.ending).then_some(ErrorKind::Prompt), jobs)
            }
            TurnEvent::Detach => {
                if self.status == SessionStatus::Exited {
                    return vec![E::Exited];
                }
                self.detached = true;
                let mut fx = Vec::new();
                if let Some(item) = self.unsent.take() {
                    // its prompt never reached the old conversation: it goes to the new one
                    self.queue.push_front(item);
                    self.status = SessionStatus::Idle;
                    fx.push(E::PutBack { turn: self.turn });
                } else if let Some(item) = self.take_unwritten() {
                    // the same, once the turn's entry is written: it stays
                    fx.extend(self.cancel_held());
                    self.queue.push_front(item);
                    self.status = SessionStatus::Idle;
                } else if self.status == SessionStatus::Busy {
                    if !self.cancelling {
                        fx.extend(self.cancel());
                    }
                    self.status = SessionStatus::Idle;
                }
                // the turn is over: what paused it holds the queue now
                fx.extend(self.turn_stopped());
                fx.extend([E::Persist, E::Announce]);
                fx
            }
            TurnEvent::Reattach { told } => {
                self.detached = false;
                if let Some(out) = told {
                    self.queue.push_front(Queued::new(out, Origin::Hub));
                }
                let mut fx = vec![E::Persist];
                fx.extend(self.start_next());
                fx.push(E::Announce);
                fx
            }
            TurnEvent::Stop => self.stop(Source::Stop),
            TurnEvent::HubStop => self.stop(Source::Hub),
            TurnEvent::PauseAfterTool { source } => {
                if self.status == SessionStatus::Exited && !self.detached {
                    return vec![E::Exited];
                }
                // a turn running is cancelled after its tool call, and the queue held when it ends; with none (or
                // detached), the queue is held now
                let source = source.into();
                self.holds.insert(if self.status == SessionStatus::Busy {
                    Hold::Pausing { source }
                } else {
                    Hold::Held { source }
                });
                vec![E::Persist, E::Announce]
            }
            TurnEvent::DropPending { source } => {
                let hold = Hold::Pausing {
                    source: source.into(),
                };
                if !self.holds.remove(&hold) {
                    return Vec::new();
                }
                vec![E::Persist, E::Announce]
            }
            TurnEvent::Lift { source, by, first } => {
                if by != source.owner() {
                    return vec![E::NotOwner];
                }
                if !self.holds.remove(&Hold::Held { source }) {
                    return Vec::new();
                }
                if let Some(item) = first {
                    self.queue.push_front(item);
                }
                let mut fx = vec![E::Persist];
                fx.extend(self.start_next());
                fx.push(E::Announce);
                fx
            }
            TurnEvent::Kill {
                why: KillWhy::StopDue { turn },
            } => {
                if self.status == SessionStatus::Busy && self.turn == turn {
                    // nothing starts on the process that ends now (a queued prompt, a wake)
                    self.killed = true;
                    vec![E::KillProcess]
                } else {
                    Vec::new()
                }
            }
            TurnEvent::Kill { why } => {
                self.killed = true;
                let mut fx = self.cancel_held();
                let unsent = self.unsent.take();
                let unwritten = self.take_unwritten();
                if why == KillWhy::HubEnding {
                    self.ending = true;
                    // a turn whose prompt has not reached the agent never ran: the prompt waits on disk for the next
                    // start, at the front of the queue, where it was
                    let undone = unsent.is_some();
                    if let Some(item) = unsent.or(unwritten) {
                        self.queue.push_front(item);
                        self.status = SessionStatus::Idle;
                        if undone {
                            fx.push(E::PutBack { turn: self.turn });
                        }
                        fx.extend(self.turn_stopped());
                        fx.push(E::Persist);
                    }
                } else {
                    // the session ends for good: what never reached the agent goes with it
                    let mut dropped: Vec<Queued> = unsent.into_iter().chain(unwritten).collect();
                    dropped.extend(self.queue.items().cloned());
                    if !dropped.is_empty() {
                        fx.push(E::Discard(dropped));
                    }
                }
                fx
            }
            TurnEvent::Sending { turn } => {
                // the turn is still to send: not put back by the hub's end, not on a process being ended; from now on
                // its prompt is the agent's, and no longer on disk
                if turn != self.turn || self.killed {
                    return Vec::new();
                }
                let Some(item) = self.unsent.take() else {
                    return Vec::new();
                };
                self.unwritten = Some((turn, item));
                vec![E::Prompt { turn }, E::Persist]
            }
            TurnEvent::Withheld { turn } => {
                if turn != self.turn || self.unsent.take().is_none() {
                    return Vec::new();
                }
                self.status = SessionStatus::Idle;
                let mut fx = vec![E::PutBack { turn }];
                fx.extend(self.turn_stopped());
                fx.extend([E::Persist, E::Announce]);
                fx.extend(self.start_next());
                fx
            }
            TurnEvent::Written { turn } => {
                if self.writes(turn) {
                    self.unwritten = None;
                    self.told = true;
                }
                match self.cancel_on_write {
                    Some((t, deadline)) if t == turn => {
                        self.cancel_on_write = None;
                        // a kill since ends the process anyway; a later turn has its own cancel
                        if self.killed || turn != self.turn {
                            return Vec::new();
                        }
                        let mut fx = vec![E::CancelTurn];
                        if deadline {
                            fx.push(E::ArmStopDeadline { turn });
                        }
                        fx
                    }
                    _ => Vec::new(),
                }
            }
            TurnEvent::NotSent { turn, jobs } => {
                if !self.writes(turn) {
                    return Vec::new();
                }
                // a Stop that waited for the line has nothing to cancel: its hold comes with the turn's end
                if let Some(item) = self.take_unwritten() {
                    self.queue.push_front(item);
                }
                self.finish(Some(ErrorKind::NotSent), jobs)
            }
            TurnEvent::PermissionAsked {
                request,
                turn,
                card,
            } => {
                let asked = self.status == SessionStatus::Busy
                    && turn == self.turn
                    && !self.cancelling
                    && !self.killed;
                if asked {
                    self.held.push((request, card));
                    vec![E::Hold { request }]
                } else {
                    // its turn is cancelled or over: nobody will answer it, nor its card unless another request waits
                    // on that
                    let mut fx = vec![E::Cancel { request }];
                    if let Some(card) =
                        card.filter(|c| !self.held.iter().any(|(_, h)| *h == Some(*c)))
                    {
                        fx.push(E::Withdraw { card });
                    }
                    fx
                }
            }
            TurnEvent::PermissionAnswered { request } => {
                if self.take_held(request) {
                    vec![E::Answer { request }]
                } else {
                    vec![E::NoSuchRequest]
                }
            }
            TurnEvent::ToolCompleted => {
                if self.status != SessionStatus::Busy || self.cancelling || !self.pausing() {
                    return Vec::new();
                }
                // the pause after a tool call: the turn ends here, the queue waits (its holds stay)
                let mut fx = self.cancel();
                fx.push(E::Persist);
                fx
            }
            TurnEvent::StopTurn { turn } => {
                if turn != self.turn || self.status != SessionStatus::Busy {
                    return vec![E::NotRunning];
                }
                self.stop(Source::Stop)
            }
            TurnEvent::QueueEdited(edit) => {
                match edit {
                    QueueEdit::Deliver => {
                        self.lift_held();
                        let mut fx = vec![E::Persist];
                        fx.extend(self.start_next());
                        fx.push(E::Announce);
                        return fx;
                    }
                    QueueEdit::Unqueue(id) => {
                        if self.queue.remove(id).is_none() {
                            return vec![E::NoSuchItem];
                        }
                    }
                    QueueEdit::Requeue(id, text) => {
                        let done = if text.trim().is_empty() {
                            self.queue.remove(id).is_some()
                        } else {
                            self.queue.replace(id, text)
                        };
                        if !done {
                            return vec![E::NoSuchItem];
                        }
                    }
                    QueueEdit::SteerIn(out) => {
                        let mut item = Queued::new(out, Origin::Hub);
                        item.steer = true;
                        self.queue.put(item);
                        // an idle, unheld session starts the steer's own turn: nothing else would (a hook that ends
                        // after the turn did has no turn to join); a running or held one keeps it queued
                        let mut fx = vec![E::Persist];
                        fx.extend(self.start_next());
                        fx.push(E::Announce);
                        return fx;
                    }
                    QueueEdit::Resume(item) => {
                        // the user's give: the wheel's hold and the user's go (a budget's stays for its raise)
                        self.holds.retain(|h| !matches!(h, Hold::Wheel { .. }));
                        self.lift_held();
                        self.queue.push_front(item);
                        let mut fx = vec![E::Persist];
                        fx.extend(self.start_next());
                        fx.push(E::Announce);
                        return fx;
                    }
                }
                vec![E::Persist, E::Announce]
            }
            TurnEvent::Cleared => {
                self.clears += 1;
                vec![]
            }
            TurnEvent::ContextInput { tokens, trigger } => {
                // 80 % of the trigger, once for each clear cycle; a trigger of 0 is clearing off
                if trigger == 0
                    || tokens.saturating_mul(10) < u64::from(trigger) * 8
                    || self.steered == Some(self.clears)
                {
                    return vec![];
                }
                self.steered = Some(self.clears);
                self.step(TurnEvent::QueueEdited(QueueEdit::SteerIn(Out::fixed(
                    CLEAR_STEER,
                    &[],
                ))))
            }
            TurnEvent::Exited => {
                self.status = SessionStatus::Exited;
                let mut fx = self.cancel_held();
                fx.extend(self.turn_stopped());
                // a turn whose prompt never reached the agent never ran: the prompt waits at the front of the queue,
                // on disk too, for the next start or resume
                if let Some(item) = self.unsent.take() {
                    self.queue.push_front(item);
                    fx.extend([E::PutBack { turn: self.turn }, E::Persist]);
                } else if let Some(item) = self.take_unwritten() {
                    // the same, once the turn's entry is written: it stays
                    self.queue.push_front(item);
                    fx.push(E::Persist);
                }
                // the exit says why a prompt could not go, and the next process can take it
                let not_sent = Hold::Error {
                    kind: ErrorKind::NotSent,
                };
                if self.holds.remove(&not_sent) {
                    fx.push(E::Persist);
                }
                fx
            }
        }
    }

    /// The prompt of the turn whose line the shell has not written, when there is one: the line does not go any more
    /// ([`TurnCore::writes`]), nor the cancel that waited for it.
    fn take_unwritten(&mut self) -> Option<Queued> {
        let (_, item) = self.unwritten.take()?;
        self.cancel_on_write = None;
        Some(item)
    }

    /// The session is up and idle.  Nothing starts here ([`TurnCore::start_next`] does); whether it waits on a job it
    /// started is not the core's to know (it is read from the running jobs).
    pub fn ready(&mut self) {
        self.status = SessionStatus::Idle;
    }

    /// A session back after a restart, not yet shared: QUEUE and PAUSED as kept on disk (a held queue is the user's to
    /// deliver), and TOLD (a fresh start's notice, a manager's brief) at the queue's front, so its agent reads it first
    /// and the queue stays as it was.
    pub fn resume(&mut self, queue: Queue, paused: bool, told: Option<Out>) {
        self.queue = queue;
        if paused {
            self.holds.insert(Hold::Held {
                source: Source::User,
            });
        }
        if let Some(out) = told {
            self.queue.push_front(Queued::new(out, Origin::Hub));
        }
    }

    #[cfg(test)]
    pub fn queue_mut(&mut self) -> &mut Queue {
        &mut self.queue
    }

    /// Its process was closed on purpose: nothing starts on this core until the next process launches ([`launched`]);
    /// what reaches it waits in the queue.
    ///
    /// [`launched`]: TurnCore::launched
    pub fn no_process(&mut self) {
        self.detached = true;
    }

    /// A new process of the session launched: the core is the same one (the queue, the holds and the turn count carry
    /// on), and what belonged to the process before it (the turn running, the requests it held, a kill under way, a swap,
    /// the event pair's timer) is reset.  The session is idle.
    pub fn launched(&mut self) {
        let mut queue = std::mem::take(&mut self.queue);
        // a turn's prompt that reached no agent is the queue's again
        if let Some(item) = self.unsent.take() {
            queue.push_front(item);
        }
        *self = TurnCore {
            queue,
            holds: std::mem::take(&mut self.holds),
            turn: self.turn,
            told: self.told,
            status: SessionStatus::Idle,
            ..TurnCore::default()
        };
    }

    /// A job's result arrived: the holds only it lifts (the hub's own Stop of a turn that waited on the job) are gone, in
    /// whatever life the session is.
    pub fn lift_for_wake(&mut self) {
        self.holds.retain(|h| !h.lifted_by_wake());
    }

    /// ITEM waits in the queue (a prompt for a session whose process is gone or not yet there): the core takes nothing
    /// else of it.
    pub fn enqueue(&mut self, item: Queued) {
        if let Some(request) = &item.request {
            self.queue.note_request(request);
        }
        self.queue.note_told(&item.told);
        self.queue.put(item);
    }

    /// ITEM could not be sent: it waits in the queue, which the error holds, until the user sends it, changes it or
    /// removes it.
    pub fn not_sent(&mut self, item: Queued) {
        self.enqueue(item);
        self.holds.insert(Hold::Error {
            kind: ErrorKind::NotSent,
        });
    }

    /// A launch under way is told ITEM first (a fork's summary, a fresh start's notice), the queue held when HOLD (a
    /// summary that waits for the user's message).
    pub fn told(&mut self, item: Option<Queued>, hold: bool) {
        if let Some(item) = item {
            self.queue.push_front(item);
        }
        if hold {
            self.holds.insert(Hold::Held {
                source: Source::User,
            });
        }
    }

    /// The holds that satisfy KEEP stay; the others are lifted.
    pub fn retain_holds(&mut self, keep: impl Fn(&Hold) -> bool) {
        self.holds.retain(keep);
    }

    /// The session ended: what never ran is dropped with it.
    pub fn drop_queue(&mut self) {
        self.queue = Queue::default();
        self.unsent = None;
        self.unwritten = None;
    }

    /// The user held the wheel when the hub ended, measured from BASE: still held.
    pub fn restore_wheel(&mut self, base: Option<String>) {
        self.holds.retain(|h| !matches!(h, Hold::Wheel { .. }));
        self.holds.insert(Hold::Wheel {
            wheel: WheelHold::Held { base },
        });
    }

    /// The next queued prompt starts when the session is idle, not held, and not ending.
    pub fn start_next(&mut self) -> Vec<TurnEffect> {
        if !self.idle() || !self.holds.is_empty() || self.killed || self.ending || self.detached {
            return Vec::new();
        }
        let Some(item) = self.queue.pop() else {
            return Vec::new();
        };
        self.status = SessionStatus::Busy;
        self.turn += 1;
        self.cancelling = false;
        self.stopped = false;
        self.unsent = Some(item.clone());
        vec![TurnEffect::StartTurn {
            turn: self.turn,
            item,
        }]
    }

    /// The turn's end.  ERROR: its end holds the queue (an error, or a cancel the hub did not ask for).
    fn finish(&mut self, error: Option<ErrorKind>, jobs: bool) -> Vec<TurnEffect> {
        // a pause asked for during the turn (a budget limit) holds the queue though no tool call ended it (see
        // `turn_stopped`)
        if let Some(kind) = error {
            self.holds.insert(Hold::Error { kind });
        }
        // the turn is over: nobody answers what it still asked
        let mut fx = self.cancel_held();
        if self.status == SessionStatus::Busy {
            self.status = SessionStatus::Idle;
            fx.push(TurnEffect::EndTurn {
                turn: self.turn,
                waiting: jobs,
                paused: self.paused(),
            });
            fx.extend(self.turn_stopped());
        }
        // a job's result queued meanwhile lifts nothing: it waits behind the holds like a peer's prompt
        if self.ending {
            return fx;
        }
        fx.extend([TurnEffect::Persist, TurnEffect::Announce]);
        fx.extend(self.start_next());
        fx
    }

    /// A Stop by SOURCE (the user's `Stop`, the hub's `Hub`): the turn running is cancelled and its end holds the queue
    /// for SOURCE; detached (no turn runs) it holds what waits at once.
    fn stop(&mut self, source: Source) -> Vec<TurnEffect> {
        use TurnEffect as E;
        if self.detached {
            self.holds.insert(Hold::Held { source });
            return vec![E::Persist, E::Announce];
        }
        if self.status != SessionStatus::Busy {
            return vec![E::NotRunning];
        }
        if let Some(item) = self.unsent.take() {
            // the turn's prompt has not reached the agent: Stop wins, the turn never ran (no cancel, no deadline), and
            // its prompt waits at the front of the held queue
            self.queue.push_front(item);
            self.status = SessionStatus::Idle;
            self.holds.insert(Hold::Pausing { source });
            let mut fx = vec![E::PutBack { turn: self.turn }];
            fx.extend(self.turn_stopped());
            fx.extend([E::Persist, E::Announce]);
            return fx;
        }
        if self.stopped {
            // stopped already: the turn ends once, at the agent's answer or the first deadline.  The user's Stop after
            // the hub's own still holds the queue for the user
            if source == Source::Stop && self.holds.insert(Hold::Pausing { source }) {
                return vec![E::Persist, E::Announce];
            }
            return Vec::new();
        }
        // the Stop pauses the turn now; its end holds the queue, whatever the user does meanwhile
        self.holds.insert(Hold::Pausing { source });
        self.stopped = true;
        let mut fx = self.cancel();
        fx.extend([E::Persist, E::Announce]);
        // the deadline runs from the cancel: one still waiting for the prompt's line arms it at `Written`
        match &mut self.cancel_on_write {
            Some((turn, deadline)) if *turn == self.turn => *deadline = true,
            _ => fx.push(E::ArmStopDeadline { turn: self.turn }),
        }
        fx
    }

    /// The agent is told to cancel the turn; what it asked is answered cancelled first.
    fn cancel(&mut self) -> Vec<TurnEffect> {
        self.cancelling = true;
        let mut fx = self.cancel_held();
        if self.writes(self.turn) {
            // the prompt's line is not out yet: the cancel goes after it, at `Written`
            self.cancel_on_write = Some((self.turn, false));
        } else {
            fx.push(TurnEffect::CancelTurn);
        }
        fx
    }

    /// Every held request answered cancelled, then each card they waited on withdrawn (none waits on it now).
    fn cancel_held(&mut self) -> Vec<TurnEffect> {
        let held = std::mem::take(&mut self.held);
        let mut cards: Vec<i64> = held.iter().filter_map(|(_, c)| *c).collect();
        cards.sort_unstable();
        cards.dedup();
        held.into_iter()
            .map(|(request, _)| TurnEffect::Cancel { request })
            .chain(cards.into_iter().map(|card| TurnEffect::Withdraw { card }))
            .collect()
    }

    fn take_held(&mut self, request: u64) -> bool {
        let at = self.held.iter().position(|(r, _)| *r == request);
        at.map(|i| self.held.remove(i)).is_some()
    }

    fn idle(&self) -> bool {
        self.status == SessionStatus::Idle
    }

    /// Can a new turn start now without joining anything: idle (not busy), not held, nothing queued, and its process
    /// not being ended.  A session waiting on a job is not free: [`super::Session::is_free`] adds that.
    pub fn is_free(&self) -> bool {
        self.status == SessionStatus::Idle
            && self.holds.is_empty()
            && self.queue.is_empty()
            && !self.killed
            && !self.detached
    }

    pub fn status(&self) -> SessionStatus {
        self.status
    }

    /// Whether a permission request of TURN would still be held now (the turn runs, and is not being cancelled):
    /// what `PermissionAsked` checks.
    pub fn asks_in(&self, turn: u64) -> bool {
        self.status == SessionStatus::Busy && turn == self.turn && !self.cancelling && !self.killed
    }

    /// Whether TURN's prompt may still go to the agent: the turn is between its `Sending` and its `Written`, and nothing
    /// (the hub's end, a kill, an exit, a swap) has taken the prompt back since.
    pub fn writes(&self, turn: u64) -> bool {
        self.unwritten.as_ref().is_some_and(|(t, _)| *t == turn)
    }

    /// Whether the prompt keyed KEY is the running turn's and has not reached the agent yet.
    pub fn carries(&self, key: &str) -> bool {
        let unwritten = self.unwritten.as_ref().map(|(_, item)| item);
        self.unsent
            .iter()
            .chain(unwritten)
            .any(|item| item.key.as_deref() == Some(key))
    }

    pub fn queue(&self) -> &Queue {
        &self.queue
    }

    /// What the queue on disk holds: the waiting prompts, behind the prompt of a turn that has not reached the agent
    /// yet (a hub that dies before the send finds it there at the next start).
    pub fn kept(&self) -> Queue {
        let mut q = self.queue.clone();
        if let Some(item) = &self.unsent {
            q.push_front(item.clone());
        }
        q
    }

    /// The queue is held: by any hold once no turn runs; while one runs, by a `Held` or an error, or by a source
    /// pausing it once its cancel is under way (a Stop at once, a pause from its tool call's end; a take waits for the
    /// turn's end).
    pub fn paused(&self) -> bool {
        if self.status == SessionStatus::Busy {
            self.holds.iter().any(|h| match h {
                Hold::Held { .. } | Hold::Error { .. } => true,
                Hold::Pausing { .. } => self.cancelling,
                Hold::Wheel { .. } => false,
            })
        } else {
            !self.holds.is_empty()
        }
    }

    pub fn turn(&self) -> u64 {
        self.turn
    }

    pub fn ending(&self) -> bool {
        self.ending
    }

    #[cfg(test)]
    pub fn held(&self) -> Vec<u64> {
        self.held.iter().map(|(r, _)| *r).collect()
    }

    /// The holds on the queue.
    pub fn holds(&self) -> Holds {
        self.holds.clone()
    }

    /// Where the turn is, as the row keeps it.
    pub fn mark(&self) -> TurnMark {
        if self.status != SessionStatus::Busy {
            TurnMark::Idle
        } else if self.unsent.is_some() {
            TurnMark::Unsent
        } else if self.cancelling {
            TurnMark::Cancelling
        } else {
            TurnMark::Sent
        }
    }

    /// Where the user's wheel is (none: the agent drives).
    pub fn wheel(&self) -> Option<WheelHold> {
        self.holds.iter().find_map(|h| match h {
            Hold::Wheel { wheel } => Some(wheel.clone()),
            _ => None,
        })
    }

    /// The user takes the wheel: the turn running is paused after its tool call and no turn starts until the give;
    /// with none running it is held at once ([`TurnEffect::WheelHeld`]).  Refused when the session has exited.
    pub fn take_wheel(&mut self) -> villa::Result<(Taken, Vec<TurnEffect>)> {
        if self.status == SessionStatus::Exited {
            return Err(villa::Error::conflict("the session has exited"));
        }
        if self.wheel().is_some() {
            return Ok((Taken::Already, Vec::new()));
        }
        let (taken, wheel) = if self.status == SessionStatus::Busy {
            (Taken::Taking, WheelHold::Taking)
        } else {
            (Taken::Held, WheelHold::Held { base: None })
        };
        self.holds.insert(Hold::Wheel { wheel });
        let mut fx = Vec::new();
        if taken == Taken::Held {
            fx.push(TurnEffect::WheelHeld);
        }
        fx.extend([TurnEffect::Persist, TurnEffect::Announce]);
        Ok((taken, fx))
    }

    /// The held wheel's BASE, measured when it became held (the step snapshot and the history's boundary).
    pub fn set_wheel_base(&mut self, base: Option<String>) {
        if matches!(self.wheel(), Some(WheelHold::Held { .. })) {
            self.restore_wheel(base);
        }
    }

    /// The user gives the wheel back: ITEM goes first, the hold lifts and the next turn starts.  Refused until held.
    pub fn give_wheel(&mut self, item: Queued) -> villa::Result<Vec<TurnEffect>> {
        match self.wheel() {
            Some(WheelHold::Held { .. }) => {
                Ok(self.step(TurnEvent::QueueEdited(QueueEdit::Resume(item))))
            }
            Some(WheelHold::Taking) => Err(villa::Error::conflict(crate::wheel::NOT_YET)),
            None => Err(villa::Error::conflict(crate::wheel::NOT_HELD)),
        }
    }

    /// What the user's delivery, own new prompt or give lifts: every `Held` the user owns, and an error's hold.  A source
    /// still pausing the turn running, the wheel's and the budget's stay.
    fn lift_held(&mut self) {
        self.holds.retain(|h| match h {
            Hold::Held { source } => source.owner() != Source::User,
            Hold::Error { .. } => false,
            Hold::Pausing { .. } | Hold::Wheel { .. } => true,
        });
    }

    /// A pause or a take waits for the turn running to stop after its tool call.
    fn pausing(&self) -> bool {
        self.holds.iter().any(|h| {
            matches!(
                h,
                Hold::Pausing { .. }
                    | Hold::Wheel {
                        wheel: WheelHold::Taking
                    }
            )
        })
    }

    /// No turn runs now: each source pausing it holds the queue, and a wheel being taken is held
    /// ([`TurnEffect::WheelHeld`], once).
    fn turn_stopped(&mut self) -> Vec<TurnEffect> {
        if self.status == SessionStatus::Busy || !held_after_turn(&mut self.holds) {
            return Vec::new();
        }
        vec![TurnEffect::WheelHeld]
    }
}

#[cfg(test)]
mod holds_tests;
#[cfg(test)]
mod tests;
