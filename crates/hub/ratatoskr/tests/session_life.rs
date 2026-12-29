//! test-pattern: property (proptest over random event sequences, restarts included)
//!
//! A session's life (`einherjar::session::life`) over random sequences of what happens to a session: the user's sends,
//! stops, kills and pauses, the agent's answers and exits, launches that land or fail, wakes, swaps, broken locks,
//! timers and hub restarts, under every `agents.after-exit`; whatever reaches the session while a launch is under way
//! (the resume window: a send, a stop, a kill, what the launch is told) lands in its one row.  The invariants of the state rule (every non-terminal
//! state has a reason, everything settles at an end or a user wait, stop works from every state, restart is
//! idempotent, each cleanup list runs once) hold after every step.  Here, not in einherjar, so that the property test
//! uses the workspace's proptest without a new dependency.

use einherjar::session::life::{
    AfterExit, AgentExit, Effect, EndReason, Event, Hold, Holds, How, LaunchFail, Life, Policy,
    RELAUNCH_WINDOW, ResumeCause, Row, Source, Stamp, SwapKind, WaitsOn, core_of, process, restart,
    transition, waiting_on,
};
use einherjar::session::life::{Publication, publication, status_of};
use einherjar::session::turn_core::{
    HoldSource, KillWhy, QueueEdit, TurnCore, TurnEffect, TurnEvent,
};
use fylgja::queue::{Origin, Out, Queued};
use proptest::prelude::*;
use runstav::methods::agents::SessionStatus;

/// One thing that happens, before it is made an event of the session as it stands.
#[derive(Clone, Debug)]
enum Op {
    Send,
    Stop,
    Kill,
    Pause(u8),
    /// A source no longer pauses the turn running.
    DropPending(u8),
    /// BY lifts SOURCE's hold on the queue.
    Lift {
        source: u8,
        by: u8,
    },
    /// The user delivers the held queue.
    Deliver,
    Sending,
    Written,
    /// The prompt cannot go to the agent (a disk that does not answer).
    NotSent,
    ToolCompleted,
    Answer {
        cancelled: bool,
        jobs: bool,
    },
    PromptFailed,
    Exit {
        code: Option<i32>,
        signal: Option<i32>,
    },
    Wake,
    Resume,
    LaunchOk,
    /// The launch under way fails: 0 refused (retried), 1 its profile gone, 2 the recorded conversation cannot be
    /// restored (the next attempt is a fresh one).
    LaunchFail {
        kind: u8,
    },
    Detach,
    Reattach,
    /// A rewind: the swap's cut and the new conversation's launch.
    Rewind,
    /// A job the session started runs.
    JobStart,
    /// A late event of the process of a past epoch (WHICH of them, EV kind): the cut turn's answer, a tool call's end.
    Late {
        which: u8,
        ev: u8,
    },
    LockBroken,
    /// A launch under way is told something first (a fork's summary, held when HOLD).
    Told {
        hold: bool,
    },
    /// A late event of a process that is gone (an older epoch): it changes nothing.
    Stale,
    Tick(u32),
    FireTimers,
    Restart,
    /// The hub stops a turn that waited on a job past `agents.wait-refusals`: its hold is the wake's to lift.
    HubStop,
    /// The cell's publisher runs (it also runs after every step: see [`run`]).
    Publish,
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        4 => Just(Op::Send),
        2 => Just(Op::Stop),
        1 => Just(Op::Kill),
        1 => (0u8..3).prop_map(Op::Pause),
        1 => (0u8..3).prop_map(Op::DropPending),
        1 => (0u8..4, 0u8..4).prop_map(|(source, by)| Op::Lift { source, by }),
        1 => Just(Op::Deliver),
        3 => Just(Op::Sending),
        2 => Just(Op::Written),
        1 => Just(Op::NotSent),
        1 => Just(Op::ToolCompleted),
        3 => (any::<bool>(), any::<bool>()).prop_map(|(cancelled, jobs)| Op::Answer { cancelled, jobs }),
        1 => Just(Op::PromptFailed),
        1 => (proptest::option::of(0i32..4), proptest::option::of(Just(9)))
            .prop_map(|(code, signal)| Op::Exit { code, signal }),
        2 => Just(Op::Wake),
        1 => Just(Op::Resume),
        3 => Just(Op::LaunchOk),
        1 => (0u8..3).prop_map(|kind| Op::LaunchFail { kind }),
        1 => Just(Op::Detach),
        1 => Just(Op::Reattach),
        2 => Just(Op::Rewind),
        2 => Just(Op::JobStart),
        3 => (any::<u8>(), 0u8..4).prop_map(|(which, ev)| Op::Late { which, ev }),
        1 => Just(Op::LockBroken),
        1 => any::<bool>().prop_map(|hold| Op::Told { hold }),
        1 => Just(Op::Stale),
        2 => (0u32..2_000_000).prop_map(Op::Tick),
        2 => Just(Op::FireTimers),
        1 => Just(Op::Restart),
        2 => Just(Op::HubStop),
        2 => Just(Op::Publish),
    ]
}

fn policy() -> impl Strategy<Value = Policy> {
    (
        prop_oneof![
            Just(AfterExit::Wait),
            Just(AfterExit::End),
            Just(AfterExit::Relaunch)
        ],
        0u32..4,
        proptest::option::of(1u64..3_600_000),
    )
        .prop_map(|(after_exit, relaunch_limit, close_idle)| Policy {
            after_exit,
            relaunch_limit,
            close_idle,
        })
}

/// What the holds rule is about: pauses, stops, tool calls, turn ends, deliveries, drops, lifts and restarts (no wake
/// and nothing told: a job's result lifts the user's holds by the hub's own rule).
fn hold_op() -> impl Strategy<Value = Op> {
    prop_oneof![
        3 => Just(Op::Send),
        2 => Just(Op::Stop),
        3 => (0u8..3).prop_map(Op::Pause),
        2 => (0u8..3).prop_map(Op::DropPending),
        3 => (0u8..4, 0u8..4).prop_map(|(source, by)| Op::Lift { source, by }),
        2 => Just(Op::Deliver),
        3 => Just(Op::Sending),
        2 => Just(Op::Written),
        2 => Just(Op::ToolCompleted),
        3 => any::<bool>().prop_map(|cancelled| Op::Answer { cancelled, jobs: false }),
        3 => Just(Op::LaunchOk),
        1 => Just(Op::Restart),
    ]
}

/// What the delivery rule is about: the user's sends, the agent's exits, hub restarts, launches that land or fail
/// (for good too), turns that run to their answer, the user's resumes and the retry timers.
fn delivery_op() -> impl Strategy<Value = Op> {
    prop_oneof![
        4 => Just(Op::Send),
        1 => (proptest::option::of(0i32..4), proptest::option::of(Just(9)))
            .prop_map(|(code, signal)| Op::Exit { code, signal }),
        1 => Just(Op::Restart),
        3 => Just(Op::LaunchOk),
        2 => (0u8..3).prop_map(|kind| Op::LaunchFail { kind }),
        3 => Just(Op::Sending),
        2 => Just(Op::Written),
        1 => Just(Op::NotSent),
        3 => Just(Op::Answer { cancelled: false, jobs: false }),
        2 => Just(Op::Rewind),
        2 => (any::<u8>(), 0u8..4).prop_map(|(which, ev)| Op::Late { which, ev }),
        1 => Just(Op::Resume),
        1 => (0u32..60_000).prop_map(Op::Tick),
        1 => Just(Op::FireTimers),
    ]
}

/// What the wake rule is about: turns that end on a job and are stopped by the hub, the jobs' results, restarts and the
/// publisher (no user holds, no exits).
fn wake_op() -> impl Strategy<Value = Op> {
    prop_oneof![
        3 => Just(Op::Send),
        3 => Just(Op::Sending),
        2 => Just(Op::Written),
        3 => Just(Op::LaunchOk),
        3 => Just(Op::JobStart),
        3 => Just(Op::HubStop),
        2 => Just(Op::Answer { cancelled: false, jobs: true }),
        2 => Just(Op::Answer { cancelled: true, jobs: false }),
        4 => Just(Op::Wake),
        1 => Just(Op::Restart),
        2 => Just(Op::Publish),
    ]
}

/// `agents.after-exit` that keeps the session (an ended one takes no more sends).
fn keeping_policy() -> impl Strategy<Value = Policy> {
    policy().prop_filter("a policy that keeps the session", |p| {
        p.after_exit != AfterExit::End
    })
}

fn source(n: u8) -> HoldSource {
    [HoldSource::Budget, HoldSource::Supervisor, HoldSource::User][usize::from(n % 3)]
}

/// A hold's source, and who lifts (the budget, the user, the wheel, the supervisor: only the first two own any).
fn held_source(n: u8) -> Source {
    [
        Source::Budget,
        Source::Supervisor,
        Source::User,
        Source::Stop,
    ][usize::from(n % 4)]
}

fn lifter(n: u8) -> Source {
    [
        Source::Budget,
        Source::User,
        Source::Wheel,
        Source::Supervisor,
    ][usize::from(n % 4)]
}

/// The sources holding the queue in HOLDS.
fn held(holds: &Holds) -> Vec<Source> {
    holds
        .iter()
        .filter_map(|h| match h {
            Hold::Held { source } => Some(*source),
            _ => None,
        })
        .collect()
}

fn item(text: &str, origin: Origin, key: Option<String>) -> Queued {
    Queued::new(Out::user(text.to_string()), origin).keyed(key)
}

/// The session, the hub around it, and what the invariants count.
struct Model {
    row: Row,
    core: TurnCore,
    policy: Policy,
    now: Stamp,
    timers: Vec<(Stamp, Event)>,
    /// The launch under way (its epoch).
    launching: Option<u64>,
    /// The epoch whose process runs.
    running: Option<u64>,
    /// The epochs whose process ran (late events of them reach the session).
    past: Vec<u64>,
    /// The session's MCP socket: open from the start, released only by the session's end.
    socket_open: bool,
    /// Exits the shell feeds next (a kill it did).
    exits: Vec<AgentExit>,
    jobs: u32,
    /// The job results that arrived: each is another job's, with an id of its own.
    results: u32,
    process_gone: u32,
    processes: u32,
    session_end: u32,
    relaunches: Vec<Stamp>,
    after_end: Vec<Effect>,
    /// Every effect since the last [`Model::take_fx`].
    fx: Vec<Effect>,
    /// The sends the session took, in order (each its own text).
    sent: Vec<String>,
    /// The prompts that reached the agent, in order.
    delivered: Vec<String>,
    /// The text of the turn that began and has not reached the agent yet.
    starting: Option<String>,
    /// The text of the turn whose line the shell is writing (after `Sending`).
    writing: Option<String>,
}

impl Model {
    fn new(policy: Policy) -> Model {
        let row = Row::new();
        let core = core_of(&row);
        Model {
            row,
            core,
            policy,
            now: 1_000_000,
            timers: Vec::new(),
            launching: Some(1),
            running: None,
            past: Vec::new(),
            socket_open: true,
            exits: Vec::new(),
            jobs: 0,
            results: 0,
            process_gone: 0,
            processes: 0,
            session_end: 0,
            relaunches: Vec::new(),
            after_end: Vec::new(),
            fx: Vec::new(),
            sent: Vec::new(),
            delivered: Vec::new(),
            starting: None,
            writing: None,
        }
    }

    fn take_fx(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.fx)
    }

    fn ended(&self) -> bool {
        matches!(self.row.life, Life::Ended { .. })
    }

    fn apply(&mut self, ev: Event) -> Result<(), String> {
        let was_ended = self.ended();
        let exited = matches!(ev, Event::Exited(_));
        let fx = transition(&mut self.row, &mut self.core, ev, self.now, &self.policy);
        self.count_relaunch(exited, &fx);
        self.effects(fx, was_ended)
    }

    /// EV, something the running process did: stamped with its epoch (a process that is gone has none: it is dropped).
    fn proc(&mut self, ev: TurnEvent) -> Result<(), String> {
        let epoch = process(&self.row.life).unwrap_or(0);
        self.apply(Event::Proc { epoch, ev })
    }

    /// A relaunch is the launch an exit starts; a restart launching it again, or its retry, is the same relaunch.
    fn count_relaunch(&mut self, exited: bool, fx: &[Effect]) {
        let relaunch = fx.iter().any(|e| {
            matches!(
                e,
                Effect::Launch {
                    cause: ResumeCause::Exit,
                    ..
                }
            )
        });
        if exited && relaunch {
            self.relaunches.push(self.now);
        }
    }

    fn effects(&mut self, fx: Vec<Effect>, was_ended: bool) -> Result<(), String> {
        self.fx.extend(fx.iter().cloned());
        for e in fx {
            if was_ended && !matches!(e, Effect::Refused(_)) {
                self.after_end.push(e.clone());
            }
            match e {
                Effect::Launch { epoch, .. } => {
                    if let Some(other) = self.launching {
                        return Err(format!("a launch of {epoch} while {other} is under way"));
                    }
                    self.launching = Some(epoch);
                }
                Effect::Install { epoch } => {
                    self.running = Some(epoch);
                    self.past.push(epoch);
                    self.processes += 1;
                }
                Effect::ProcessGone => {
                    self.process_gone += 1;
                    self.running = None;
                }
                Effect::SessionEnd(_) => {
                    self.session_end += 1;
                    self.socket_open = false;
                }
                Effect::Arm { at, timer } => self.timers.push((at, Event::Due(timer))),
                Effect::Turn(TurnEffect::ArmStopDeadline { turn }) => self.timers.push((
                    self.now + 2000,
                    Event::Turn(TurnEvent::Kill {
                        why: KillWhy::StopDue { turn },
                    }),
                )),
                Effect::Turn(TurnEffect::StartTurn { item, .. }) => {
                    self.starting = Some(item.text.clone());
                }
                Effect::Turn(TurnEffect::Prompt { .. }) => {
                    self.writing = self.starting.take();
                }
                Effect::Turn(TurnEffect::KillProcess) => self.exits.push(AgentExit {
                    signal: Some(9),
                    stop_due: true,
                    ..AgentExit::default()
                }),
                _ => {}
            }
        }
        // the shell feeds a process it killed back as its exit
        while let Some(exit) = self.exits.pop() {
            let was_ended = self.ended();
            let fx = transition(
                &mut self.row,
                &mut self.core,
                Event::Exited(exit),
                self.now,
                &self.policy,
            );
            self.count_relaunch(true, &fx);
            self.effects(fx, was_ended)?;
        }
        Ok(())
    }

    fn fire_timers(&mut self) -> Result<(), String> {
        let due: Vec<(Stamp, Event)> = std::mem::take(&mut self.timers);
        for (at, ev) in due {
            self.now = self.now.max(at);
            self.apply(ev)?;
        }
        Ok(())
    }

    /// The hub ends and starts again: what the row keeps is all that is left.
    fn restart(&mut self) -> Result<(), String> {
        let (r1, fx) = restart(&self.row, self.now);
        let (r2, _) = restart(&r1, self.now);
        if (&r1.life, &r1.turn, &r1.holds, &r1.queue) != (&r2.life, &r2.turn, &r2.holds, &r2.queue)
        {
            return Err(format!(
                "a restart is not idempotent: {:?} then {:?}",
                r1.life, r2.life
            ));
        }
        // a turn whose line is being written has left the row, which the shell writes right before the line: it counts as
        // gone out
        let line = self.writing.take();
        if self.core.writes(self.core.turn()) {
            self.delivered.extend(line);
        }
        self.row = r1;
        self.core = core_of(&self.row);
        self.timers.clear();
        self.launching = None;
        self.running = None;
        // a turn not yet sent is at the queue's front again
        self.starting = None;
        self.effects(fx, self.ended())
    }

    /// The shell writes the line of TURN's prompt when the core still says so, and steps `Written`.
    fn written(&mut self, turn: u64) -> Result<(), String> {
        let line = self.writing.take();
        if !self.core.writes(turn) {
            return Ok(());
        }
        self.delivered.extend(line);
        self.proc(TurnEvent::Written { turn })
    }

    fn step(&mut self, op: Op) -> Result<(), String> {
        let turn = self.core.turn();
        match op {
            Op::Send => {
                let text = format!("s{}", self.sent.len());
                let from = self.fx.len();
                self.apply(Event::Prompt {
                    item: item(&text, Origin::User, None),
                    if_free: false,
                })?;
                if !self.fx[from..]
                    .iter()
                    .any(|e| matches!(e, Effect::Refused(_)))
                {
                    self.sent.push(text);
                }
                Ok(())
            }
            Op::Stop => self.apply(Event::Stop),
            Op::Kill => self.apply(Event::Kill),
            Op::Pause(n) => {
                self.apply(Event::Turn(TurnEvent::PauseAfterTool { source: source(n) }))
            }
            Op::DropPending(n) => {
                self.apply(Event::Turn(TurnEvent::DropPending { source: source(n) }))
            }
            Op::Lift { source, by } => self.apply(Event::Turn(TurnEvent::Lift {
                source: held_source(source),
                by: lifter(by),
                first: None,
            })),
            Op::Deliver => self.apply(Event::Turn(TurnEvent::QueueEdited(QueueEdit::Deliver))),
            Op::Sending => self.proc(TurnEvent::Sending { turn }),
            Op::Written => self.written(turn),
            Op::NotSent => {
                self.writing = None;
                self.proc(TurnEvent::NotSent { turn, jobs: false })
            }
            Op::ToolCompleted => self.proc(TurnEvent::ToolCompleted),
            Op::Answer { cancelled, jobs } => {
                if jobs {
                    self.jobs += 1;
                }
                self.proc(TurnEvent::PromptDone {
                    turn,
                    cancelled,
                    jobs,
                })
            }
            Op::PromptFailed => self.proc(TurnEvent::PromptFailed {
                turn,
                closed: false,
                jobs: false,
            }),
            Op::Exit { code, signal } => {
                if self.running.is_none() {
                    return Ok(());
                }
                self.apply(Event::Exited(AgentExit {
                    code,
                    signal,
                    stderr_tail: "boom".into(),
                    stop_due: false,
                }))
            }
            Op::Wake => {
                if self.jobs == 0 {
                    return Ok(());
                }
                self.jobs -= 1;
                let job = format!("x{}", self.results);
                self.results += 1;
                self.apply(Event::Wake {
                    item: item("[job done]", Origin::Hub, Some(format!("wake:{job}"))),
                    job,
                })?;
                // a job's result is the wake the hub's own stop waited for: its hold is lifted, whoever else holds on
                if !self.ended()
                    && self.row.holds.iter().any(|h| {
                        matches!(
                            h,
                            Hold::Pausing {
                                source: Source::Hub
                            } | Hold::Held {
                                source: Source::Hub
                            }
                        )
                    })
                {
                    return Err(format!("a wake left the hub's hold: {:?}", self.row.holds));
                }
                Ok(())
            }
            Op::Resume => self.apply(Event::Resume),
            Op::LaunchOk => match self.launching.take() {
                Some(epoch) => self.apply(Event::Launched { epoch }),
                None => Ok(()),
            },
            Op::LaunchFail { kind } => match self.launching.take() {
                Some(epoch) => {
                    let why = match kind {
                        0 => LaunchFail::Refused { why: "no".into() },
                        1 => LaunchFail::ProfileGone { name: "p".into() },
                        _ => LaunchFail::Unrestorable {
                            why: "no such conversation".into(),
                            notice: Some(Box::new(stjorn::cleared::Draft::new(
                                Default::default(),
                                "[restarted]".into(),
                                None,
                            ))),
                        },
                    };
                    let unrestorable = kind == 2;
                    let resume = matches!(
                        self.row.life,
                        Life::Resuming {
                            how: How::Resume,
                            ..
                        }
                    );
                    self.apply(Event::LaunchFailed { epoch, why })?;
                    // the fallback is a step, not a retry: the next attempt is launched at once, as a fresh start
                    if unrestorable && resume && self.launching.is_none() && !self.ended() {
                        return Err(format!(
                            "an unrestorable resume started no new attempt: {:?}",
                            self.row.life
                        ));
                    }
                    Ok(())
                }
                None => Ok(()),
            },
            Op::Detach => self.apply(Event::Detach(SwapKind::Rewind)),
            Op::Reattach => {
                self.apply(Event::Reattach)?;
                // the old conversation is gone, and with it the holds bound to it
                if matches!(self.row.life, Life::Resuming { .. })
                    && self.row.holds.iter().any(|h| {
                        matches!(
                            h,
                            Hold::Pausing {
                                source: Source::Revert | Source::Move
                            } | Hold::Held {
                                source: Source::Revert | Source::Move
                            }
                        )
                    })
                {
                    return Err(format!(
                        "a swap kept the holds of its old conversation: {:?}",
                        self.row.holds
                    ));
                }
                Ok(())
            }
            Op::Rewind => {
                self.apply(Event::Detach(SwapKind::Rewind))?;
                self.apply(Event::Reattach)
            }
            Op::JobStart => {
                self.jobs += 1;
                self.apply(Event::JobsRunning)
            }
            Op::Late { which, ev } => {
                // an epoch whose process is gone: neither the row nor the core moves
                let gone: Vec<u64> = self
                    .past
                    .iter()
                    .copied()
                    .filter(|e| Some(*e) != process(&self.row.life))
                    .collect();
                if gone.is_empty() {
                    return Ok(());
                }
                let epoch = gone[usize::from(which) % gone.len()];
                let ev = match ev {
                    0 => TurnEvent::ToolCompleted,
                    1 => TurnEvent::PromptDone {
                        turn,
                        cancelled: true,
                        jobs: false,
                    },
                    2 => TurnEvent::PromptDone {
                        turn,
                        cancelled: false,
                        jobs: false,
                    },
                    _ => TurnEvent::PromptFailed {
                        turn,
                        closed: false,
                        jobs: false,
                    },
                };
                let key = |m: &Model| {
                    (
                        m.row.rev,
                        m.row.life.clone(),
                        m.row.holds.clone(),
                        m.row.queue.clone(),
                        m.core.status(),
                        m.core.turn(),
                    )
                };
                let before = key(self);
                self.apply(Event::Proc { epoch, ev })?;
                if key(self) != before {
                    return Err(format!("a late event of epoch {epoch} changed the session"));
                }
                Ok(())
            }
            Op::LockBroken => self.apply(Event::LockBroken("mode".into())),
            Op::Told { hold } => self.apply(Event::Told {
                item: Some(item("told", Origin::Hub, None)),
                hold,
            }),
            Op::Stale => {
                // an epoch no process runs: neither the row nor its version moves
                let key = |m: &Model| (m.row.rev, m.row.life.clone(), m.core.status());
                let before = key(self);
                let epoch = process(&self.row.life).map_or(1, |e| e + 1);
                self.apply(Event::Proc {
                    epoch,
                    ev: TurnEvent::ToolCompleted,
                })?;
                if key(self) != before {
                    return Err("a stale process event changed the session".into());
                }
                Ok(())
            }
            Op::Tick(ms) => {
                self.now += u64::from(ms);
                Ok(())
            }
            Op::FireTimers => self.fire_timers(),
            Op::Restart => self.restart(),
            Op::HubStop => self.apply(Event::Turn(TurnEvent::HubStop)),
            Op::Publish => self.publish(),
        }
    }

    /// The cell's publisher: what it tells now equals the derivation from the row, the core and the running jobs (with a
    /// process or without one), carries the row's version as it is, and says `Job` only while a job runs.  It runs after
    /// every change of the version or of the job set.
    fn publish(&mut self) -> Result<(), String> {
        let jobs = self.jobs > 0;
        let told = publication(&self.row, &self.core, jobs);
        let rev = self.row.rev;
        let derived = Publication {
            rev,
            status: status_of(&self.row, &self.core, jobs),
            waiting: waiting_on(&self.row, &self.core, jobs),
        };
        if told != derived {
            return Err(format!(
                "published {told:?}, derived {derived:?} at {:?}",
                self.row.life
            ));
        }
        if told.waiting == Some(WaitsOn::Job) && !jobs {
            return Err(format!("a publish says Job while none runs: {told:?}"));
        }
        if self.row.rev != rev {
            return Err("a publish moved the version".into());
        }
        Ok(())
    }

    /// Everything the hub does by itself until nothing is left: launches land, timers fire, turns are answered.
    fn settle(&mut self) -> Result<(), String> {
        for _ in 0..64 {
            if let Some(epoch) = self.launching.take() {
                self.apply(Event::Launched { epoch })?;
                continue;
            }
            if self.core.status() == SessionStatus::Busy && self.running.is_some() {
                let turn = self.core.turn();
                self.proc(TurnEvent::Sending { turn })?;
                self.written(turn)?;
                self.proc(TurnEvent::PromptDone {
                    turn,
                    cancelled: false,
                    jobs: false,
                })?;
                continue;
            }
            if !self.timers.is_empty() {
                self.fire_timers()?;
                continue;
            }
            // the jobs it waits on end (a job has its own deadline, the runners'): their wakes come
            if self.jobs > 0 {
                self.step(Op::Wake)?;
                continue;
            }
            return Ok(());
        }
        Err(format!("no end after 64 rounds: {:?}", self.row.life))
    }

    fn busy(&self) -> bool {
        self.core.status() == SessionStatus::Busy && matches!(self.row.life, Life::Live { .. })
    }

    /// The invariants that hold after every step.
    fn check(&self) -> Result<(), String> {
        let life = &self.row.life;
        // 1. every non-terminal state has a reason, and every wait that is not the user's a deadline (a launch under
        // way is bounded by the launch itself; a retry and a swap by their own)
        if !self.ended() && !self.busy() {
            match waiting_on(&self.row, &self.core, self.jobs > 0) {
                None => return Err(format!("{life:?} waits on nothing")),
                Some(WaitsOn::Hub { at: None })
                    if matches!(life, Life::Detached { .. })
                        || matches!(
                            life,
                            Life::Resuming {
                                retry_at: Some(_),
                                ..
                            }
                        ) =>
                {
                    return Err(format!("{life:?} waits on the hub with no deadline"));
                }
                Some(WaitsOn::Job) if self.jobs == 0 => {
                    return Err(format!("{life:?} waits on a job while none runs"));
                }
                _ => {}
            }
        }
        // 3b. no hold that nothing can lift: a source pauses a turn only while one runs (its end makes the hold the
        // owner's to lift), and the session's MCP socket is open until its end and released by it only
        if self
            .row
            .holds
            .iter()
            .any(|h| matches!(h, Hold::Pausing { .. }))
            && self.core.status() != SessionStatus::Busy
        {
            return Err(format!(
                "{:?} pauses a turn that does not run ({life:?})",
                self.row.holds
            ));
        }
        if self.socket_open == self.ended() {
            return Err(format!(
                "the socket is {} while the session is {life:?}",
                if self.socket_open { "open" } else { "released" }
            ));
        }
        // a launch is under way whenever the row waits on one (one that lands after the session ended is dropped)
        let waits_on_launch = matches!(
            life,
            Life::Starting { .. } | Life::Resuming { retry_at: None, .. }
        );
        if waits_on_launch && self.launching.is_none() {
            return Err(format!(
                "{life:?} with the launch under way {:?}",
                self.launching
            ));
        }
        // 4. one launch at a time (checked as effects come), and the relaunch limit in its window
        let recent = self
            .relaunches
            .iter()
            .filter(|at| self.now.saturating_sub(**at) < RELAUNCH_WINDOW)
            .count();
        if recent > self.policy.relaunch_limit as usize {
            return Err(format!(
                "{recent} relaunches over the limit {}",
                self.policy.relaunch_limit
            ));
        }
        // 5. the resume window: a process runs exactly when the row says one does (a launch that lands after a stop or
        // a kill installs nothing, and the shell ends its process)
        if self.running != process(life) {
            return Err(format!(
                "a process of {:?} runs, the row says {life:?}",
                self.running
            ));
        }
        // 6. each cleanup list once where it is due, nothing after the end
        if self.process_gone > self.processes {
            return Err(format!(
                "{} process ends for {} processes",
                self.process_gone, self.processes
            ));
        }
        if self.session_end > 1 || (self.ended() && self.session_end != 1) {
            return Err(format!("the session's end ran {} times", self.session_end));
        }
        if !self.after_end.is_empty() {
            return Err(format!("effects after the end: {:?}", self.after_end));
        }
        Ok(())
    }
}

/// OPS under POLICY, checked after each; then the hub settles: ended, or waiting on the user (2).
fn run(policy: Policy, ops: &[Op]) -> Result<(), String> {
    let mut m = Model::new(policy);
    for op in ops {
        m.step(op.clone())?;
        m.check()?;
        m.publish()?;
    }
    m.settle()?;
    m.check()?;
    m.publish()?;
    match (&m.row.life, waiting_on(&m.row, &m.core, m.jobs > 0)) {
        (Life::Ended { .. }, _) | (_, Some(WaitsOn::User(_))) => Ok(()),
        (life, w) => Err(format!("settled at {life:?}, waiting on {w:?}")),
    }
}

/// 3. A Stop after OPS: no turn runs once the hub settles, and a session with no turn running ends.
fn stop_after(policy: Policy, ops: &[Op]) -> Result<(), String> {
    let mut m = Model::new(policy);
    for op in ops {
        m.step(op.clone())?;
    }
    let (was_busy, was_ended) = (m.busy(), m.ended());
    m.apply(Event::Stop)?;
    m.settle()?;
    if m.busy() {
        return Err(format!(
            "a turn still runs after the Stop: {:?}",
            m.row.life
        ));
    }
    let ended = matches!(
        m.row.life,
        Life::Ended {
            reason: EndReason::UserStop | EndReason::AgentExit { .. },
            ..
        }
    );
    if !was_busy && !was_ended && !ended {
        return Err(format!(
            "a Stop with no turn running ends the session: {:?}",
            m.row.life
        ));
    }
    Ok(())
}

/// The cell design: after OPS and a restart, a closed or exited session is a processless cell; the restart launches
/// nothing for it, two wakes at once launch at most one agent (none for an exited one: its wakes wait for the user),
/// and a stop on it (no turn can run) ends it, its end's list run once.
fn processless_after_restart(policy: Policy, ops: &[Op]) -> Result<(), String> {
    let mut m = Model::new(policy);
    for op in ops {
        m.step(op.clone())?;
    }
    m.restart()?;
    let closed = matches!(m.row.life, Life::Closed { .. });
    if !closed && !matches!(m.row.life, Life::Exited { .. }) {
        return Ok(());
    }
    if m.launching.is_some() || m.running.is_some() {
        return Err(format!("a restart launched {:?}", m.row.life));
    }
    for job in ["a", "b"] {
        m.apply(Event::Wake {
            item: item("[job done]", Origin::Hub, Some(format!("wake:{job}"))),
            job: job.into(),
        })?;
        m.check()?;
    }
    if closed != m.launching.is_some() {
        return Err(format!(
            "two wakes on a {} session: launching {:?}",
            if closed { "closed" } else { "exited" },
            m.launching
        ));
    }
    if !closed {
        m.apply(Event::Stop)?;
        m.check()?;
        if !m.ended() {
            return Err(format!("a stop on a processless cell: {:?}", m.row.life));
        }
    }
    Ok(())
}

/// The holds rule (the design review of 2026-11-28) after each of OPS: no turn starts while a source holds the queue; a
/// lift by one who does not own the hold is refused and changes nothing; a source's hold ends only by its owner's lift
/// (the user's by a delivery or a new prompt too) or by the session's end.
fn holds_keep_their_owners(policy: Policy, ops: &[Op]) -> Result<(), String> {
    let mut m = Model::new(policy);
    for op in ops {
        let before = m.row.holds.clone();
        m.take_fx();
        m.step(op.clone())?;
        let fx = m.take_fx();
        let after = &m.row.holds;
        let started = fx
            .iter()
            .any(|e| matches!(e, Effect::Turn(TurnEffect::StartTurn { .. })));
        if started && !held(after).is_empty() {
            return Err(format!(
                "{op:?} started a turn while {after:?} hold the queue"
            ));
        }
        if let Op::Lift { source, by } = op
            && lifter(*by) != held_source(*source).owner()
        {
            let refused = fx
                .iter()
                .any(|e| matches!(e, Effect::Turn(TurnEffect::NotOwner) | Effect::Refused(_)));
            if !refused || &before != after {
                return Err(format!(
                    "{op:?} by a non-owner: {fx:?}, holds {before:?} then {after:?}"
                ));
            }
        }
        if m.ended() {
            continue;
        }
        for gone in held(&before)
            .into_iter()
            .filter(|s| !held(after).contains(s))
        {
            let by_owner = match op {
                Op::Lift { source, by } => {
                    held_source(*source) == gone && lifter(*by) == gone.owner()
                }
                Op::Send | Op::Deliver => gone.owner() == Source::User,
                _ => false,
            };
            if !by_owner {
                return Err(format!(
                    "{op:?} ended {gone:?}'s hold: {before:?} then {after:?}"
                ));
            }
        }
    }
    Ok(())
}

/// One door, one delivery: after the first launch lands and OPS, the user resumes the session whenever it has no
/// process and something waits, until the hub settles; every send the session took left the row for the agent exactly once
/// (a turn the restart or an exit cut off before its prompt left the row is sent once later, one that left it is not sent
/// again), and none did it twice at any step.
///
/// It does not prove that the agent has each prompt: a hub killed after the row's commit and before the line loses it for
/// the agent, and the model counts it as gone out there ([`Model::restart`]). What the user has then is in the conformance
/// row `restart/a-killed-hub-never-sends-a-prompt-again`.
fn each_send_once(policy: Policy, ops: &[Op]) -> Result<(), String> {
    let mut m = Model::new(policy);
    m.step(Op::LaunchOk)?;
    let twice = |m: &Model| {
        let mut seen = std::collections::HashSet::new();
        match m.delivered.iter().find(|t| !seen.insert(*t)) {
            Some(t) => Err(format!("{t} reached the agent twice: {:?}", m.delivered)),
            None => Ok(()),
        }
    };
    for op in ops {
        // an agent answers only a prompt it was sent
        if matches!(op, Op::Answer { .. }) && (m.starting.is_some() || m.writing.is_some()) {
            continue;
        }
        m.step(op.clone())?;
        m.check()?;
        twice(&m)?;
    }
    for _ in 0..16 {
        m.settle()?;
        let down = matches!(
            m.row.life,
            Life::Exited { .. } | Life::LaunchFailed { .. } | Life::Closed { .. }
        );
        if m.row.queue.is_empty() {
            break;
        }
        // a prompt that could not go is the user's to deliver; without a process, its resume runs the queue
        if down {
            m.apply(Event::Resume)?;
        } else {
            m.step(Op::Deliver)?;
        }
    }
    m.check()?;
    twice(&m)?;
    let mut want = m.sent.clone();
    let mut got = m.delivered.clone();
    want.sort();
    got.sort();
    if want != got {
        return Err(format!(
            "sent {:?}, delivered {:?}, at {:?} with {:?} queued",
            m.sent, m.delivered, m.row.life, m.row.queue
        ));
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 512, ..ProptestConfig::default() })]

    #[test]
    fn each_send_leaves_the_row_for_the_agent_once(policy in keeping_policy(), ops in proptest::collection::vec(delivery_op(), 0..48)) {
        each_send_once(policy, &ops).map_err(TestCaseError::fail)?;
    }

    #[test]
    fn holds_end_only_by_their_owners(policy in policy(), ops in proptest::collection::vec(hold_op(), 0..48)) {
        holds_keep_their_owners(policy, &ops).map_err(TestCaseError::fail)?;
    }

    #[test]
    fn a_sessions_life_keeps_its_invariants(policy in policy(), ops in proptest::collection::vec(op(), 0..48)) {
        run(policy, &ops).map_err(TestCaseError::fail)?;
    }

    #[test]
    fn a_jobs_result_lifts_the_hubs_hold(policy in keeping_policy(), ops in proptest::collection::vec(wake_op(), 0..48)) {
        run(policy, &ops).map_err(TestCaseError::fail)?;
    }

    #[test]
    fn processless_cells_after_a_restart(policy in policy(), ops in proptest::collection::vec(op(), 0..48)) {
        processless_after_restart(policy, &ops).map_err(TestCaseError::fail)?;
    }

    #[test]
    fn stop_works_from_every_state(policy in policy(), ops in proptest::collection::vec(op(), 0..48)) {
        stop_after(policy, &ops).map_err(TestCaseError::fail)?;
    }
}

/// A policy that keeps the session and relaunches nothing.
fn waits_after_an_exit() -> Policy {
    Policy {
        after_exit: AfterExit::Wait,
        relaunch_limit: 0,
        close_idle: None,
    }
}

/// A job's result waits behind the hub's own Stop, then another job's result arrives: it lifts that hold.
#[test]
fn a_second_jobs_result_lifts_the_hubs_hold_over_the_first_that_waits() {
    let ops = [
        Op::LaunchOk,
        Op::Answer {
            cancelled: false,
            jobs: true,
        },
        Op::Wake,
        Op::HubStop,
        Op::JobStart,
    ];
    assert_eq!(run(waits_after_an_exit(), &ops), Ok(()));
}

/// The same, with the first result queued before the launch landed and an error's hold beside the hub's.
#[test]
fn a_second_jobs_result_lifts_the_hubs_hold_beside_an_errors() {
    let ops = [
        Op::Answer {
            cancelled: false,
            jobs: true,
        },
        Op::Wake,
        Op::JobStart,
        Op::LaunchOk,
        Op::HubStop,
        Op::Answer {
            cancelled: true,
            jobs: false,
        },
    ];
    assert_eq!(run(waits_after_an_exit(), &ops), Ok(()));
}
