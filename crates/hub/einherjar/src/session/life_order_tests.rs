//! test-pattern: property (random orders of a session's events, from fixed seeds)
//!
//! For the slot this is proof of the rule ([`slot_after`] against the row), not of `SessionCell::step`, which needs a
//! process.
//!
//! A wake is not lost and not given twice, in any order of prompts, holds, turn ends, stops, kills, swaps, exits,
//! launches and restarts of the hub: after each event of the pure transition, a live session that is idle and not held
//! has no waiting prompt, each job's result is waiting, on its way to the agent, or with the agent, a Stop ends the turn
//! of a busy session, an event of a process that the row no longer runs changes nothing, and no number names two turns
//! that reached an agent.
//!
//! This proves the core only.  Whether a wake that comes twice is queued again is the cell's own check, which the model
//! stands in for (`Session::holds`); the cell's row is `the_same_wake_twice_reaches_the_agent_once` in `holl`.

use super::cell::{SlotMove, slot_after};
use super::life::{
    AgentExit, CloseWhy, Effect, Event, How, LaunchFail, Life, Policy, Row, Source, Stamp,
    SwapKind, Timer, TurnMark, WheelOp, core_of, process, restart, transition,
};
use super::turn_core::{HoldSource, KillWhy, QueueEdit, TurnCore, TurnEffect, TurnEvent};
use crate::queue::{Origin, Out, Queued};
use runstav::methods::agents::SessionStatus;
use std::collections::BTreeSet;

const NOW: Stamp = 1_000_000;

/// A small generator (xorshift): the same orders on every run.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % sides
    }
}

/// What happens to a session next.
#[derive(Debug)]
enum Next {
    /// An event, as the shell sends it.
    Event(Event),
    /// An event of a process that the row no longer runs.
    Stale(Event),
    /// The hub starts again: the row is read back, the core made from it.
    Restart,
}

fn proc(epoch: u64, ev: TurnEvent) -> Event {
    Event::Proc { epoch, ev }
}

fn wake_of(job: &str) -> Event {
    Event::Wake {
        job: job.into(),
        item: Queued::new(Out::user(format!("[job {job} done]")), Origin::Hub)
            .keyed(Some(format!("wake:{job}"))),
    }
}

struct Session {
    /// The epoch of the process in the cell's slot, moved as [`slot_after`] says.
    held: Option<u64>,
    row: Row,
    core: TurnCore,
    /// The keys of the wakes sent.
    sent: BTreeSet<String>,
    /// The keys whose prompt line reached the agent.
    delivered: BTreeSet<String>,
    /// The key of the turn that started last.
    current: Option<String>,
    /// The numbers of the turns whose prompt reached an agent, over every restart.
    turns: BTreeSet<u64>,
    /// The hub is ending: the process is being ended, and a restart comes.
    ending: bool,
    said: Vec<String>,
}

impl Session {
    fn new() -> Session {
        let row = Row::new();
        let core = core_of(&row);
        Session {
            held: None,
            row,
            core,
            sent: BTreeSet::new(),
            delivered: BTreeSet::new(),
            current: None,
            turns: BTreeSet::new(),
            ending: false,
            said: Vec::new(),
        }
    }

    fn apply(&mut self, ev: Event) -> Vec<Effect> {
        transition(&mut self.row, &mut self.core, ev, NOW, &Policy::default())
    }

    fn take(&mut self, next: Next) {
        self.said.push(format!("{next:?}"));
        match next {
            Next::Event(ev) => self.step(ev),
            Next::Stale(ev) => self.stale(ev),
            Next::Restart => self.restart(),
        }
        self.check();
    }

    fn step(&mut self, ev: Event) {
        let wake = match &ev {
            Event::Wake { item, .. } => item.key.clone(),
            _ => None,
        };
        self.sent.extend(wake.clone());
        let turn_ev = match &ev {
            Event::Proc { ev, .. } | Event::Turn(ev) => Some(ev.clone()),
            _ => None,
        };
        let written =
            matches!(turn_ev, Some(TurnEvent::Written { turn }) if self.core.writes(turn));
        let withheld = matches!(turn_ev, Some(TurnEvent::Withheld { .. }));
        let hub_ends = matches!(
            turn_ev,
            Some(TurnEvent::Kill {
                why: KillWhy::HubEnding
            })
        );
        let before = self.current.clone();
        let lands = match &ev {
            Event::Launched { epoch } => Some(*epoch),
            _ => None,
        };
        let fx = self.apply(ev);
        let arriving = lands.filter(|e| fx.contains(&Effect::Install { epoch: *e }));
        match slot_after(process(&self.row.life), self.held, arriving) {
            SlotMove::Put => self.held = arriving,
            SlotMove::Take => self.held = None,
            SlotMove::Keep => {}
        }
        self.ending |= hub_ends;
        if let (true, Some(TurnEvent::Written { turn })) = (written, turn_ev) {
            assert!(
                self.turns.insert(turn),
                "two turns of the agent have the number {turn}:\n{}",
                self.said.join("\n")
            );
        }
        if written && let Some(key) = before.clone() {
            assert!(
                self.delivered.insert(key.clone()),
                "the wake {key} reached the agent twice:\n{}",
                self.said.join("\n")
            );
        }
        for e in fx {
            match e {
                Effect::Turn(TurnEffect::StartTurn { item, .. }) => self.current = item.key.clone(),
                // the list keeps it out: it goes, by design
                Effect::Turn(TurnEffect::PutBack { .. }) if withheld => {
                    if let Some(key) = &before {
                        self.sent.remove(key);
                    }
                }
                // the process is being ended for good: the core takes nothing and the sender keeps the wake (its row
                // stays)
                Effect::Turn(TurnEffect::Exited) => {
                    if let Some(key) = &wake {
                        self.sent.remove(key);
                    }
                }
                _ => {}
            }
        }
    }

    fn stale(&mut self, ev: Event) {
        let row = self.row.clone();
        let core = (self.core.kept(), self.core.holds(), self.core.status());
        let fx = self.apply(ev);
        assert!(
            matches!(row.life, Life::Ended { .. })
                || (fx.is_empty()
                    && self.row == row
                    && (self.core.kept(), self.core.holds(), self.core.status()) == core),
            "an event of a gone process changed the session: {fx:?}\n{}",
            self.said.join("\n")
        );
    }

    fn restart(&mut self) {
        // a prompt between `Sending` and `Written` is in the transcript and off the row: by design it is not sent again,
        // so it counts as delivered here.  The limit: a hub that dies there can lose that wake
        if self.core.writes(self.core.turn()) {
            self.delivered.extend(self.current.clone());
            self.turns.insert(self.core.turn());
        }
        let (row, _) = restart(&self.row, NOW);
        self.core = core_of(&row);
        self.row = row;
        self.held = None;
        self.current = None;
        self.ending = false;
    }

    /// Whether the session holds the wake KEY, as its shell asks before it takes one again.
    fn holds(&self, key: &str) -> bool {
        self.core.kept().has_key(key)
            || self.delivered.contains(key)
            || (self.core.writes(self.core.turn()) && self.current.as_deref() == Some(key))
    }

    fn check(&self) {
        assert_eq!(
            self.held,
            process(&self.row.life),
            "the slot holds another process than the row runs:\n{}",
            self.said.join("\n")
        );
        if matches!(self.row.life, Life::Ended { .. }) {
            return;
        }
        let live = matches!(self.row.life, Life::Live { .. });
        // a process that the hub ends (at a Stop's deadline, at its own end) takes nothing more
        if live
            && self.core.status() == SessionStatus::Idle
            && self.core.holds().is_empty()
            && !self.core.stop_killed()
            && !self.ending
        {
            assert!(
                self.core.queue().texts().is_empty(),
                "idle, not held, and no turn for what waits:\n{}",
                self.said.join("\n")
            );
        }
        for key in &self.sent {
            assert!(
                self.holds(key),
                "the wake {key} is gone:\n{}",
                self.said.join("\n")
            );
        }
        if live && self.core.status() == SessionStatus::Busy {
            self.check_stop();
        }
    }

    /// From this state, a Stop and what the process then answers end the turn that runs.
    fn check_stop(&self) {
        let (mut row, mut core) = (self.row.clone(), self.core.clone());
        let (turn, epoch) = (core.turn(), process(&row.life).unwrap_or_default());
        let mut step = |core: &mut TurnCore, ev| {
            transition(&mut row, core, ev, NOW, &Policy::default());
        };
        step(&mut core, Event::Stop);
        if core.writes(turn) {
            step(&mut core, proc(epoch, TurnEvent::Written { turn }));
        }
        let done = TurnEvent::PromptDone {
            turn,
            cancelled: true,
            jobs: false,
        };
        step(&mut core, proc(epoch, done));
        assert!(
            core.status() != SessionStatus::Busy || core.turn() != turn,
            "a Stop does not end the turn:\n{}",
            self.said.join("\n")
        );
    }

    /// The next event: one that the shell can send as the session stands (a turn's events in their order).
    fn next(&mut self, dice: &mut Dice, n: u64) -> Option<Next> {
        let epoch = process(&self.row.life);
        let turn = self.core.turn();
        let of_process = |ev| epoch.map(|epoch| proc(epoch, ev));
        let source =
            [HoldSource::Budget, HoldSource::Supervisor, HoldSource::User][dice.roll(3) as usize];
        let held = [
            Source::from(source),
            Source::Stop,
            Source::Hub,
            Source::User,
        ][dice.roll(4) as usize];
        let busy = self.core.status() == SessionStatus::Busy;
        let ev = match dice.roll(36) {
            0..=1 => Some(wake_of(&n.to_string())),
            // the same job's end delivered again: the shell takes it only when the session holds it no more
            2 => {
                let at = dice.roll(self.sent.len().max(1) as u64) as usize;
                let key = self.sent.iter().nth(at).filter(|k| !self.holds(k));
                key.map(|k| wake_of(k.trim_start_matches("wake:")))
            }
            3 => {
                let origin = match dice.roll(2) {
                    0 => Origin::User,
                    _ => Origin::Peer("w1".into()),
                };
                let mut item = Queued::new(Out::user(format!("prompt {n}")), origin);
                item.steer = dice.roll(2) == 0;
                Some(Event::Prompt {
                    item,
                    if_free: dice.roll(4) == 0,
                })
            }
            4..=8 => match self.core.mark() {
                TurnMark::Unsent => of_process(match dice.roll(8) {
                    0 => TurnEvent::Withheld { turn },
                    _ => TurnEvent::Sending { turn },
                }),
                _ if self.core.writes(turn) => of_process(match dice.roll(4) {
                    0 => TurnEvent::NotSent { turn, jobs: true },
                    _ => TurnEvent::Written { turn },
                }),
                TurnMark::Sent | TurnMark::Cancelling => of_process(match dice.roll(5) {
                    0 => TurnEvent::PromptFailed {
                        turn,
                        closed: false,
                        jobs: true,
                    },
                    at => TurnEvent::PromptDone {
                        turn,
                        cancelled: at < 3,
                        jobs: dice.roll(2) == 0,
                    },
                }),
                _ => None,
            },
            // `agents/stop`: with no turn running it ends the session, so rarely then
            9 => (busy || dice.roll(10) == 0).then_some(Event::Stop),
            10 => busy.then_some(Event::Turn(TurnEvent::Stop)),
            11 => Some(Event::Turn(TurnEvent::HubStop)),
            12 => Some(Event::Turn(TurnEvent::PauseAfterTool { source })),
            13 => Some(Event::Turn(TurnEvent::DropPending { source })),
            14 => Some(Event::Turn(TurnEvent::Lift {
                source: held,
                by: held.owner(),
                first: None,
            })),
            15 => Some(Event::Turn(TurnEvent::QueueEdited(QueueEdit::Deliver))),
            16 => of_process(TurnEvent::ToolCompleted),
            17 => of_process(TurnEvent::PermissionAsked {
                request: n,
                turn,
                card: None,
            }),
            18..=19 => match &self.row.life {
                Life::Starting { epoch } => Some(Event::Launched { epoch: *epoch }),
                Life::Resuming {
                    epoch,
                    retry_at: None,
                    ..
                } => Some(match dice.roll(4) {
                    0 => Event::LaunchFailed {
                        epoch: *epoch,
                        why: LaunchFail::Refused { why: "no".into() },
                    },
                    _ => Event::Launched { epoch: *epoch },
                }),
                Life::Resuming { .. } => Some(Event::Due(Timer::Retry)),
                Life::Detached { .. } => Some(match dice.roll(3) {
                    0 => Event::Due(Timer::DetachDue),
                    _ => Event::Reattach,
                }),
                Life::Closed { .. } | Life::Exited { .. } | Life::LaunchFailed { .. } => {
                    Some(Event::Resume)
                }
                _ => None,
            },
            20 => epoch.map(|_| {
                Event::Exited(AgentExit {
                    code: Some(1),
                    signal: None,
                    stderr_tail: String::new(),
                    stop_due: self.core.stop_killed(),
                })
            }),
            21 => Some(Event::Due(Timer::CloseIdle { turn })),
            22 => epoch.map(|_| Event::Detach(SwapKind::Rewind)),
            23 => Some(Event::Wheel(WheelOp::Take)),
            24 => Some(Event::Wheel(WheelOp::Give(Queued::new(
                Out::user(format!("give {n}")),
                Origin::User,
            )))),
            25 => Some(Event::Launching { how: How::Resume }),
            // the hub closes an idle process only
            26 => (self.core.status() == SessionStatus::Idle)
                .then_some(Event::Close(CloseWhy::IdleOnJob)),
            // the deadline of a Stop's turn
            27 => busy.then_some(Event::Turn(TurnEvent::Kill {
                why: KillWhy::StopDue { turn },
            })),
            28 => (dice.roll(4) == 0).then_some(Event::Turn(TurnEvent::Kill {
                why: KillWhy::HubEnding,
            })),
            29 => (dice.roll(10) == 0).then_some(Event::Kill),
            30 => Some(Event::Told {
                item: (dice.roll(2) == 0)
                    .then(|| Queued::new(Out::user(format!("told {n}")), Origin::Hub)),
                hold: dice.roll(4) == 0,
            }),
            31 => Some(Event::JobsRunning),
            32..=33 => {
                let old = epoch.map_or(1, |e| e.saturating_sub(1 + dice.roll(2)));
                let late = match dice.roll(4) {
                    0 => TurnEvent::Exited,
                    1 => TurnEvent::Sending { turn },
                    2 => TurnEvent::Written { turn },
                    _ => TurnEvent::PromptDone {
                        turn,
                        cancelled: true,
                        jobs: false,
                    },
                };
                return Some(Next::Stale(proc(old, late)));
            }
            _ => return (self.ending || dice.roll(4) == 0).then_some(Next::Restart),
        };
        ev.map(Next::Event)
    }
}

#[test]
fn no_order_of_events_loses_a_wake_or_leaves_a_free_session_with_a_waiting_prompt() {
    for seed in 1..=4000_u64 {
        let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let mut s = Session::new();
        s.take(Next::Event(Event::Launched { epoch: 1 }));
        for n in 0..100 {
            if let Some(next) = s.next(&mut dice, n) {
                s.take(next);
            }
        }
    }
}

/// The order of the two failures' logs, as far as they show it: the hub's own Stop of a turn that waited on its job, and
/// the job's result while that turn is still being cancelled.
#[test]
fn a_wake_while_the_hubs_stop_pauses_the_turn_runs_at_its_end() {
    let mut s = Session::new();
    s.take(Next::Event(Event::Launched { epoch: 1 }));
    s.take(Next::Event(Event::Prompt {
        item: Queued::new(Out::user("start the job".into()), Origin::User),
        if_free: false,
    }));
    let turn = s.core.turn();
    s.take(Next::Event(proc(1, TurnEvent::Sending { turn })));
    s.take(Next::Event(proc(1, TurnEvent::Written { turn })));
    s.take(Next::Event(Event::Turn(TurnEvent::HubStop)));
    s.take(Next::Event(wake_of("x1")));
    assert_eq!(s.core.turn(), turn, "it waits for the turn's end");
    s.take(Next::Event(proc(
        1,
        TurnEvent::PromptDone {
            turn,
            cancelled: true,
            jobs: false,
        },
    )));
    assert_eq!(s.core.turn(), turn + 1, "{}", s.said.join("\n"));
    assert_eq!(s.core.status(), SessionStatus::Busy);
}

/// A job's result that arrives while the hub ends the process at a Stop's deadline: the core refuses it as exited and
/// queues nothing, so its row stays with the sender (docs/develop/hub.md, "A session's turn"): it is not gone.
#[test]
fn a_wake_refused_at_a_stops_deadline_stays_with_its_sender() {
    let mut s = Session::new();
    s.take(Next::Event(Event::Launched { epoch: 1 }));
    s.take(Next::Event(Event::Prompt {
        item: Queued::new(Out::user("start the job".into()), Origin::User),
        if_free: false,
    }));
    let turn = s.core.turn();
    s.take(Next::Event(proc(1, TurnEvent::Sending { turn })));
    s.take(Next::Event(proc(1, TurnEvent::Written { turn })));
    s.take(Next::Event(Event::Turn(TurnEvent::Stop)));
    s.take(Next::Event(Event::Turn(TurnEvent::Kill {
        why: KillWhy::StopDue { turn },
    })));
    s.take(Next::Event(wake_of("x1")));
    assert!(s.core.queue().texts().is_empty(), "{}", s.said.join("\n"));
}
