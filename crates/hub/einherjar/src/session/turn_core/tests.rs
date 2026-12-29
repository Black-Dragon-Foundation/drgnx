//! The session's turn core in every order of its sources (skuld), within the declared events.
//!
//! The test's own bookkeeping plays the shell and the agent: the agent works on the turn the core started and answers
//! it once (cancelled when it was told to cancel); a stop's deadline fires for the turn that Stop armed it for; a
//! process a deadline ends fails its turn's prompt as closed at the agent's next answer, then exits; a Stop with no
//! turn running ends the session, as `Hub::stop` does; the reader stamps a permission request with the turn running
//! when the agent sent it.
//!
//! After every step it checks what the shell relies on: a turn starts only when none runs, once per prompt, not while
//! the queue is held and not on a process being ended; a turn ends at its agent's answer; a request waits only while
//! the turn it came in runs, and nothing waits once the process is being ended; what is on disk is what the core
//! holds; and a free session starts a turn with the next prompt.  At the end of each order, every turn the agent
//! answered while the session was up has ended, once.

use super::{ErrorKind, Hold, HoldSource, KillWhy, QueueEdit, TurnCore, TurnEffect, TurnEvent};
use crate::queue::{Origin, Out, Queued};
use runstav::methods::agents::SessionStatus;
use skuld::{Bound, Core, Mode, Partial, every_order};
use std::collections::BTreeMap;

fn item(text: &str, origin: Origin) -> Queued {
    Queued::new(Out::user(text.into()), origin)
}

fn send(text: &str) -> TurnEvent {
    TurnEvent::Send {
        item: item(text, Origin::User),
        steer_mode: false,
        if_free: false,
    }
}

/// The core under test, and what the shell and the agent saw of it.
struct Shell {
    core: TurnCore,
    /// The turn the agent works on (its prompt is unanswered).
    running: Option<u64>,
    /// The agent was told to cancel the running turn.
    cancel_sent: bool,
    /// The turn the agent is answering now.
    answering: Option<u64>,
    /// The turns started, with their prompt's text.
    started: Vec<(u64, String)>,
    ended: Vec<u64>,
    /// The turns the agent answered while the session was up, in order.
    answered: Vec<u64>,
    /// Cancels sent, per turn.
    cancels: BTreeMap<u64, u32>,
    /// The stops' deadlines, in the order they were armed: the turn each is for.
    deadlines: Vec<u64>,
    /// A Stop or a pause held the queue and nothing delivered it since.
    held: bool,
    /// Texts sent, texts removed from the queue, and texts refused (the sender keeps them).
    sent: Vec<String>,
    unqueued: Vec<String>,
    refused: Vec<String>,
    /// The user killed the session: it ends and is forgotten.  The texts taken after that are lost.
    killed_by_user: bool,
    after_kill: Vec<String>,
    /// The process is being ended (a kill, a deadline) or is gone.
    doomed: bool,
    /// A deadline ended the process: the agent's next answer is its prompt failing as closed, then the exit.
    dying: bool,
    /// The queue and the pause as the shell last kept them on disk.
    disk: (Vec<String>, bool),
    /// Permission requests the agent sent, with the turn the reader stamped; those the matrix asked about, and their
    /// replies.
    turn_of: BTreeMap<u64, u64>,
    asked: Vec<u64>,
    replies: BTreeMap<u64, Vec<&'static str>>,
    /// The matrix card each request was asked through, and the cards withdrawn, in order.
    card_of: BTreeMap<u64, i64>,
    withdrawn: Vec<i64>,
    /// The shell sends a turn's prompt in a step of its own after the turn started (`Session::turn`), not at once.
    gap: bool,
    /// A turn started whose prompt the shell has not sent yet, with its text.
    unsent: Option<(u64, String)>,
    /// The shell's turn writes the prompt's line in a step of its own after `Sending` (it awaits the tree's snapshot
    /// in between), and the turn whose line is still to write.
    write_gap: bool,
    unwritten: Option<(u64, String)>,
    /// The prompts that reached the agent, and those sent to a process the hub's end was ending.
    reached: Vec<String>,
    lost: Vec<String>,
    /// The first broken invariant.
    broken: Option<String>,
}

impl Shell {
    fn new() -> Shell {
        let mut core = TurnCore::new();
        core.ready();
        Shell {
            core,
            running: None,
            cancel_sent: false,
            answering: None,
            started: Vec::new(),
            ended: Vec::new(),
            answered: Vec::new(),
            cancels: BTreeMap::new(),
            deadlines: Vec::new(),
            held: false,
            sent: Vec::new(),
            unqueued: Vec::new(),
            refused: Vec::new(),
            killed_by_user: false,
            after_kill: Vec::new(),
            doomed: false,
            dying: false,
            disk: (Vec::new(), false),
            turn_of: BTreeMap::new(),
            asked: Vec::new(),
            replies: BTreeMap::new(),
            card_of: BTreeMap::new(),
            withdrawn: Vec::new(),
            gap: false,
            unsent: None,
            write_gap: false,
            unwritten: None,
            reached: Vec::new(),
            lost: Vec::new(),
            broken: None,
        }
    }

    /// A shell whose turn sends its prompt in a step of its own.
    fn with_gap() -> Shell {
        Shell {
            gap: true,
            ..Shell::new()
        }
    }

    /// A shell whose turn also writes the prompt's line in a step of its own.
    fn with_write_gap() -> Shell {
        Shell {
            gap: true,
            write_gap: true,
            ..Shell::new()
        }
    }

    fn note(&mut self, what: String) {
        self.broken.get_or_insert(what);
    }

    /// Steps the core and plays the shell's part of each effect, noting the invariants a step can break.
    fn feed(&mut self, ev: TurnEvent) -> Vec<TurnEffect> {
        let fx = self.core.step(ev);
        for e in &fx {
            match e {
                TurnEffect::StartTurn { turn, item } => {
                    // a turn starts only when none runs, and a prompt starts once
                    if let Some(r) = self.running {
                        self.note(format!(
                            "turn {turn} ({}) started while turn {r} runs",
                            item.text
                        ));
                    }
                    if self.started.iter().any(|(_, t)| *t == item.text) {
                        self.note(format!("{} started twice", item.text));
                    }
                    if self.held {
                        self.note(format!(
                            "{} started though a Stop or a pause held the queue",
                            item.text
                        ));
                    }
                    if self.doomed {
                        self.note(format!("{} started on a process being ended", item.text));
                    }
                    if let Some((t, text)) = &self.unsent {
                        self.note(format!(
                            "turn {turn} ({}) started while turn {t} ({text}) is not sent",
                            item.text
                        ));
                    }
                    if self.gap {
                        self.unsent = Some((*turn, item.text.clone()));
                    } else {
                        // the shell's turn sends at once
                        let sent = self.core.step(TurnEvent::Sending { turn: *turn });
                        if sent != [TurnEffect::Prompt { turn: *turn }, TurnEffect::Persist] {
                            self.note(format!("turn {turn} started, but its send got {sent:?}"));
                        }
                        let written = self.core.step(TurnEvent::Written { turn: *turn });
                        if !written.is_empty() {
                            self.note(format!("turn {turn} written at once, but got {written:?}"));
                        }
                        self.running = Some(*turn);
                        self.reached.push(item.text.clone());
                    }
                    self.cancel_sent = false;
                    self.started.push((*turn, item.text.clone()));
                }
                TurnEffect::PutBack { turn } => {
                    // the turn never ran: its prompt waits in the queue again
                    if self.unsent.as_ref().map(|u| u.0) != Some(*turn) {
                        self.note(format!(
                            "turn {turn} put back, but {:?} was not sent",
                            self.unsent
                        ));
                    }
                    self.unsent = None;
                    self.started.retain(|(t, _)| t != turn);
                }
                TurnEffect::EndTurn { turn, .. } => {
                    // a turn ends at its agent's answer
                    if self.answering != Some(*turn) {
                        self.note(format!(
                            "turn {turn} ended while the agent answered {:?}",
                            self.answering
                        ));
                    }
                    self.ended.push(*turn);
                }
                TurnEffect::CancelTurn => {
                    let t = self.core.turn();
                    // the agent reads lines in order: a cancel ahead of its turn's prompt is lost
                    if self.unwritten.as_ref().map(|u| u.0) == Some(t) {
                        self.note(format!("turn {t} told to cancel before its prompt's line"));
                    }
                    *self.cancels.entry(t).or_default() += 1;
                    self.cancel_sent = true;
                }
                TurnEffect::ArmStopDeadline { turn } => {
                    if self.unwritten.as_ref().map(|u| u.0) == Some(*turn) {
                        self.note(format!(
                            "turn {turn}'s deadline armed before its prompt's line"
                        ));
                    }
                    self.deadlines.push(*turn);
                    self.held = true;
                }
                TurnEffect::KillProcess => {
                    self.doomed = true;
                    self.dying = true;
                }
                TurnEffect::Answer { request } => self.reply(*request, "answered"),
                TurnEffect::Cancel { request } => self.reply(*request, "cancelled"),
                TurnEffect::Withdraw { card } => {
                    // withdrawn once, and only when no request waits on it
                    let waiting: Vec<u64> = self
                        .core
                        .held()
                        .into_iter()
                        .filter(|r| self.card_of.get(r) == Some(card))
                        .collect();
                    if !waiting.is_empty() {
                        self.note(format!(
                            "card {card} withdrawn while {waiting:?} wait on it"
                        ));
                    }
                    if self.withdrawn.contains(card) {
                        self.note(format!("card {card} withdrawn twice"));
                    }
                    self.withdrawn.push(*card);
                }
                _ => {}
            }
        }
        // the shell keeps the queue on disk at a Persist, and when a turn starts (`start_turn`)
        if fx
            .iter()
            .any(|e| matches!(e, TurnEffect::Persist | TurnEffect::StartTurn { .. }))
        {
            self.disk = (self.core.kept().texts(), self.core.paused());
        }
        self.after_step();
        if fx.contains(&TurnEffect::NotRunning) {
            // `Hub::stop` on a session with no turn running ends it
            self.kill(KillWhy::User);
            self.exit();
        }
        fx
    }

    /// What holds after every step.
    fn after_step(&mut self) {
        let held: Vec<u64> = self.core.held().to_vec();
        // nobody answers a request of a process being ended
        if self.doomed && !held.is_empty() {
            self.note(format!(
                "{held:?} wait for the user, but the process is being ended"
            ));
        }
        // a request waits only while the turn it came in runs
        for r in held {
            let t = self.turn_of.get(&r).copied();
            if t != self.running {
                self.note(format!(
                    "r{r} of turn {t:?} waits while turn {:?} runs",
                    self.running
                ));
            }
        }
        // a restart finds what the core holds, a prompt not yet sent included (the hub's end keeps the queue as it
        // was; its pause may move)
        let now = (self.core.kept().texts(), self.core.paused());
        if self.disk.0 != now.0 || (!self.core.ending() && self.disk.1 != now.1) {
            self.note(format!(
                "on disk {:?}, but the core holds {now:?}",
                self.disk
            ));
        }
        // free: a delivery now is a new turn
        if self.core.is_free() {
            let mut probe = self.core.clone();
            let fx = probe.step(TurnEvent::Send {
                item: item("probe", Origin::Peer("w".into())),
                steer_mode: false,
                if_free: true,
            });
            if !fx.iter().any(|e| matches!(e, TurnEffect::StartTurn { .. })) {
                self.note(format!("free, but a delivery now gets {fx:?}"));
            }
        }
    }

    fn reply(&mut self, request: u64, how: &'static str) {
        if !self.asked.contains(&request) {
            self.note(format!("r{request} {how} before it was asked"));
        }
        let r = self.replies.entry(request).or_default();
        r.push(how);
        if r.len() > 1 {
            let all = r.clone();
            self.note(format!("r{request} answered {} times: {all:?}", all.len()));
        }
    }

    /// TEXT from ORIGIN: taken, or refused (the sender keeps it).
    fn prompt(&mut self, text: &str, origin: Origin, steer_mode: bool) {
        self.prompt_keyed(text, origin, steer_mode, None);
    }

    /// [`Shell::prompt`] of a prompt the hub knows by KEY.  Whether it was taken.
    fn prompt_keyed(
        &mut self,
        text: &str,
        origin: Origin,
        steer_mode: bool,
        key: Option<&str>,
    ) -> bool {
        self.sent.push(text.into());
        // the user's prompt sent while no turn runs releases what a Stop or a pause held (a peer's queues behind it)
        if self.running.is_none() && self.unsent.is_none() && origin == Origin::User {
            self.held = false;
        }
        let fx = self.feed(TurnEvent::Send {
            item: item(text, origin).keyed(key.map(str::to_owned)),
            steer_mode,
            if_free: false,
        });
        if fx.contains(&TurnEffect::Exited) {
            self.refused.push(text.into());
            return false;
        } else if self.killed_by_user {
            self.after_kill.push(text.into());
        }
        true
    }

    /// The shell's turn sends the prompt of the turn that started, if one waits: the agent works on it from now.  Sent
    /// to a process the hub's end is ending, it is lost (the agent dies with it, and the queue on disk no longer
    /// holds it).
    fn send_prompt(&mut self) {
        let Some((t, text)) = self.unsent.take() else {
            return;
        };
        // the core says whether it still goes (the hub's end may have put it back)
        if !self
            .feed(TurnEvent::Sending { turn: t })
            .contains(&TurnEffect::Prompt { turn: t })
        {
            return;
        }
        // Stop wins over a prompt that has not gone: none goes after its turn was told to cancel
        if self.cancels.contains_key(&t) {
            self.note(format!("turn {t}'s prompt ({text}) went after its cancel"));
        }
        if self.write_gap {
            self.unwritten = Some((t, text));
        } else {
            self.write(t, text);
        }
    }

    /// The shell's turn writes the prompt's line of turn T, then steps `Written`.
    fn write(&mut self, t: u64, text: String) {
        if self.doomed {
            self.lost.push(text);
        } else {
            self.running = Some(t);
            self.reached.push(text);
        }
        self.feed(TurnEvent::Written { turn: t });
    }

    /// The line of the prompt `send_prompt` let go, if one waits and the core still says that it goes.
    fn write_prompt(&mut self) {
        if let Some((t, text)) = self.unwritten.take()
            && self.core.writes(t)
        {
            self.write(t, text);
        }
    }

    /// The shell cannot write the line of the prompt `send_prompt` let go: the turn ends, and nothing starts before the
    /// user delivers.
    fn not_sent(&mut self) {
        if let Some((t, _)) = self.unwritten.take()
            && self.core.writes(t)
        {
            self.held = true;
            // its prompt starts again, in a later turn
            self.started.retain(|(s, _)| *s != t);
            self.answer(
                t,
                TurnEvent::NotSent {
                    turn: t,
                    jobs: false,
                },
            );
        }
    }

    fn send(&mut self, text: &str) {
        self.prompt(text, Origin::User, false);
    }

    /// The agent answers turn T with EV.
    fn answer(&mut self, t: u64, ev: TurnEvent) {
        self.answering = Some(t);
        if self.core.status() != SessionStatus::Exited {
            self.answered.push(t);
        }
        self.feed(ev);
        self.answering = None;
    }

    /// The process is gone: the prompt of the turn it works on, if any, fails as closed.
    fn close(&mut self) {
        if let Some(t) = self.running.take() {
            self.answer(
                t,
                TurnEvent::PromptFailed {
                    turn: t,
                    closed: true,
                    jobs: false,
                },
            );
        }
    }

    /// The agent answers the turn it works on, if any.  A process a deadline ended answers with its exit.
    fn done(&mut self) {
        if self.dying {
            self.close();
            self.exit();
            return;
        }
        let Some(t) = self.running.take() else { return };
        let cancelled = self.cancel_sent;
        self.answer(
            t,
            TurnEvent::PromptDone {
                turn: t,
                cancelled,
                jobs: false,
            },
        );
    }

    /// The process is to end (`agents/kill`, `agents/stop` with no turn running, the hub's end).
    fn kill(&mut self, why: KillWhy) -> Vec<TurnEffect> {
        self.doomed = true;
        if why == KillWhy::User {
            self.killed_by_user = true;
        }
        self.feed(TurnEvent::Kill { why })
    }

    fn exit(&mut self) {
        self.doomed = true;
        self.dying = false;
        self.feed(TurnEvent::Exited);
    }

    /// The I-th stop's deadline fires, if that many were armed.
    fn due(&mut self, i: usize) {
        let Some(&t) = self.deadlines.get(i) else {
            return;
        };
        let fx = self.feed(TurnEvent::Kill {
            why: KillWhy::StopDue { turn: t },
        });
        if fx.contains(&TurnEffect::KillProcess) && self.running != Some(t) {
            self.note(format!(
                "turn {t}'s deadline ended the process while turn {:?} runs",
                self.running
            ));
        }
    }

    /// The front of the queue is removed (`agents/do unqueue 0`).
    fn unqueue_front(&mut self) {
        let front = self.core.queue().texts().first().cloned();
        let id = self.core.queue().items().next().map_or(0, |q| q.id);
        let fx = self.feed(TurnEvent::QueueEdited(QueueEdit::Unqueue(id)));
        if let Some(t) = front.filter(|_| !fx.contains(&TurnEffect::NoSuchItem)) {
            self.unqueued.push(t);
        }
    }

    fn deliver(&mut self) {
        self.held = false;
        self.feed(TurnEvent::QueueEdited(QueueEdit::Deliver));
    }

    /// The user pauses after the tool call (with no turn running, the queue is held).
    fn pause(&mut self) {
        if !self
            .feed(TurnEvent::PauseAfterTool {
                source: HoldSource::User,
            })
            .contains(&TurnEffect::Exited)
        {
            self.held = true;
        }
    }

    /// Nothing waits that could run: a session idle and not held has an empty queue.
    fn no_stall(&self) -> Result<(), String> {
        let idle = matches!(
            self.core.status(),
            SessionStatus::Idle | SessionStatus::Waiting
        );
        if idle && !self.core.paused() && !self.core.queue().is_empty() {
            return Err(format!(
                "idle and not held, but {:?} wait",
                self.core.queue().texts()
            ));
        }
        Ok(())
    }

    /// What every order ends with: no broken step, and each turn the agent answered while the session was up ended,
    /// once.
    fn settled(&self) -> Result<(), String> {
        if let Some(b) = &self.broken {
            return Err(b.clone());
        }
        if self.ended != self.answered {
            return Err(format!(
                "the agent answered turns {:?}, but {:?} ended",
                self.answered, self.ended
            ));
        }
        Ok(())
    }

    /// Every prompt sent ran, waits, was removed or was refused: once, and only one of them.
    fn each_sent_once(&self) -> Result<(), String> {
        let mut seen: Vec<String> = self.started.iter().map(|(_, t)| t.clone()).collect();
        seen.extend(self.core.queue().texts());
        seen.extend(self.unqueued.iter().cloned());
        seen.extend(self.refused.iter().cloned());
        seen.sort();
        let mut sent = self.sent.clone();
        sent.sort();
        if seen != sent {
            return Err(format!(
                "sent {sent:?}; started {:?}, queued {:?}, removed {:?}, refused {:?}",
                self.started,
                self.core.queue().texts(),
                self.unqueued,
                self.refused
            ));
        }
        Ok(())
    }
}

// ---- a stop ends the turn once ----

/// The user sends two prompts, stops and delivers the held queue; the refused waits stop the turn too; the agent
/// answers what it works on; each stop's deadline fires.
#[derive(Clone, Debug)]
enum StopEv {
    Send(&'static str),
    Stop,
    Deliver,
    Done,
    Due(usize),
}
skuld::events!(StopEv {
    Send,
    Stop,
    Deliver,
    Done,
    Due
});

impl Core for Shell {
    type Event = StopEv;

    fn step(&mut self, _b: &saman::Blocking, ev: StopEv) -> Vec<StopEv> {
        match ev {
            StopEv::Send(t) => self.send(t),
            StopEv::Stop => {
                self.feed(TurnEvent::Stop);
            }
            StopEv::Deliver => self.deliver(),
            StopEv::Done => self.done(),
            StopEv::Due(i) => self.due(i),
        }
        Vec::new()
    }
}

fn check_stop(s: &Shell, _: &[StopEv]) -> Result<(), String> {
    s.settled()?;
    // one cancel and one deadline per stopped turn
    if let Some((t, n)) = s.cancels.iter().find(|(_, n)| **n > 1) {
        return Err(format!("turn {t} was told to cancel {n} times"));
    }
    let mut d = s.deadlines.clone();
    d.dedup();
    if d.len() != s.deadlines.len() {
        return Err(format!("deadlines armed: {:?}", s.deadlines));
    }
    s.no_stall()
}

#[test]
fn every_order_a_stop_ends_the_turn_once() {
    saman::entry(|b| {
        let mut p = Partial::new();
        let user = p.source(
            "user",
            vec![
                StopEv::Send("a"),
                StopEv::Send("b"),
                StopEv::Stop,
                StopEv::Deliver,
            ],
        );
        // the refused waits stop a turn that runs (a wait is refused inside one)
        let refusals = p.source("refusals", vec![StopEv::Stop]);
        let agent = p.source("agent", vec![StopEv::Done, StopEv::Done]);
        let timer = p.source("timer", vec![StopEv::Due(0), StopEv::Due(1)]);
        p.before((user, 0), (refusals, 0));
        p.before((user, 0), (agent, 0));
        p.before((user, 2), (timer, 0));
        let r = every_order(b, &p, Bound::default(), Shell::new, check_stop);
        assert_eq!(r.mode, Mode::Exhaustive);
        assert!(r.orders > 100, "{} orders", r.orders);
    })
    .unwrap();
}

// ---- a queued send runs after the turn ----

/// The user sends three prompts and a peer one; the editor removes the front of the queue and delivers it; the agent
/// answers what it works on; the user pauses after the tool call.
#[derive(Clone, Debug)]
enum QueueEv {
    Send(&'static str),
    Peer(&'static str),
    Unqueue,
    Deliver,
    Done,
    Pause,
}
skuld::events!(QueueEv {
    Send,
    Peer,
    Unqueue,
    Deliver,
    Done,
    Pause
});

struct QueueShell(Shell);

impl Core for QueueShell {
    type Event = QueueEv;

    fn step(&mut self, _b: &saman::Blocking, ev: QueueEv) -> Vec<QueueEv> {
        let s = &mut self.0;
        match ev {
            QueueEv::Send(t) => s.send(t),
            QueueEv::Peer(t) => s.prompt(t, Origin::Peer("w".into()), true),
            QueueEv::Unqueue => s.unqueue_front(),
            QueueEv::Deliver => s.deliver(),
            QueueEv::Done => s.done(),
            QueueEv::Pause => s.pause(),
        }
        Vec::new()
    }
}

fn check_queue(q: &QueueShell, _: &[QueueEv]) -> Result<(), String> {
    let s = &q.0;
    s.settled()?;
    s.each_sent_once()?;
    // the user's own prompts start in the order sent
    let mine: Vec<&str> = s
        .started
        .iter()
        .map(|(_, t)| t.as_str())
        .filter(|t| t.starts_with('u'))
        .collect();
    if !mine.is_sorted() {
        return Err(format!("the user's prompts started as {mine:?}"));
    }
    s.no_stall()
}

#[test]
fn every_order_a_queued_send_runs_after_the_turn() {
    saman::entry(|b| {
        let mut p = Partial::new();
        let user = p.source(
            "user",
            vec![
                QueueEv::Send("u1"),
                QueueEv::Send("u2"),
                QueueEv::Send("u3"),
            ],
        );
        p.source("peer", vec![QueueEv::Peer("p1")]);
        p.source("editor", vec![QueueEv::Unqueue, QueueEv::Deliver]);
        p.source("agent", vec![QueueEv::Done, QueueEv::Done, QueueEv::Done]);
        // the pause is the user's, after the first send
        let pauser = p.source("pauser", vec![QueueEv::Pause]);
        p.before((user, 0), (pauser, 0));
        let bound = Bound {
            exhaustive_max: 40_000,
            ..Bound::default()
        };
        let r = every_order(b, &p, bound, || QueueShell(Shell::new()), check_queue);
        assert_eq!(r.mode, Mode::Exhaustive);
        assert_eq!(r.orders, 37_800);
    })
    .unwrap();
}

// ---- a hub steer is never left waiting ----

/// The user sends two prompts and pauses after the first; a hook's steer arrives at any point (while a turn runs, or
/// after it ended: the after-edit hook's task ends on its own time); the agent answers what it works on.
#[derive(Clone, Debug)]
enum SteerEv {
    Send(&'static str),
    Steer,
    Done,
    Pause,
}
skuld::events!(SteerEv {
    Send,
    Steer,
    Done,
    Pause
});

struct SteerShell(Shell);

impl Core for SteerShell {
    type Event = SteerEv;

    fn step(&mut self, _b: &saman::Blocking, ev: SteerEv) -> Vec<SteerEv> {
        let s = &mut self.0;
        match ev {
            SteerEv::Send(t) => s.send(t),
            SteerEv::Steer => {
                s.feed(TurnEvent::QueueEdited(QueueEdit::SteerIn(Out::fixed(
                    "s1",
                    &[],
                ))));
            }
            SteerEv::Done => s.done(),
            SteerEv::Pause => s.pause(),
        }
        Vec::new()
    }
}

fn check_steer(q: &SteerShell, _: &[SteerEv]) -> Result<(), String> {
    q.0.settled()?;
    q.0.no_stall()
}

#[test]
fn every_order_a_hub_steer_is_never_left_waiting() {
    saman::entry(|b| {
        let mut p = Partial::new();
        let user = p.source("user", vec![SteerEv::Send("u1"), SteerEv::Send("u2")]);
        p.source("hook", vec![SteerEv::Steer]);
        p.source("agent", vec![SteerEv::Done, SteerEv::Done, SteerEv::Done]);
        let pauser = p.source("pauser", vec![SteerEv::Pause]);
        p.before((user, 0), (pauser, 0));
        let r = every_order(
            b,
            &p,
            Bound::default(),
            || SteerShell(Shell::new()),
            check_steer,
        );
        assert_eq!(r.mode, Mode::Exhaustive);
        assert!(r.orders >= 100, "{} orders", r.orders);
    })
    .unwrap();
}

// ---- a send during a kill is refused or kept ----

/// The user sends two prompts; the hub's delivery finds the session free and marks a peer's message `sending`, then
/// prompts it (`deliver::pass`: a refusal puts the message back); the editor delivers the queue; the agent answers
/// what it works on; the session is killed (the user's kill, or the hub's end), then its process exits.
#[derive(Clone, Debug)]
enum KillEv {
    Send(&'static str),
    Offer,
    Give,
    Deliver,
    Done,
    Kill(KillWhy),
    Exit,
}
skuld::events!(KillEv {
    Send,
    Offer,
    Give,
    Deliver,
    Done,
    Kill,
    Exit
});

struct KillShell {
    s: Shell,
    /// The peer's message is `sending`.
    offered: bool,
}

impl Core for KillShell {
    type Event = KillEv;

    fn step(&mut self, _b: &saman::Blocking, ev: KillEv) -> Vec<KillEv> {
        let s = &mut self.s;
        match ev {
            KillEv::Send(t) => s.send(t),
            KillEv::Offer => self.offered = s.core.is_free(),
            KillEv::Give => {
                if self.offered {
                    s.prompt("p1", Origin::Peer("w".into()), true);
                }
            }
            KillEv::Deliver => s.deliver(),
            KillEv::Done => s.done(),
            KillEv::Kill(why) => {
                s.kill(why);
            }
            KillEv::Exit => {
                s.close();
                s.exit();
            }
        }
        Vec::new()
    }
}

fn check_kill(k: &KillShell, _: &[KillEv]) -> Result<(), String> {
    let s = &k.s;
    s.settled()?;
    // the user's kill ends the session and the hub forgets it: what it took after the kill nothing runs
    if !s.after_kill.is_empty() {
        return Err(format!(
            "{:?} taken after the user's kill: lost",
            s.after_kill
        ));
    }
    s.each_sent_once()?;
    s.no_stall()
}

fn kill_orders(b: &saman::Blocking, why: KillWhy) {
    let mut p = Partial::new();
    let user = p.source("user", vec![KillEv::Send("u1"), KillEv::Send("u2")]);
    p.source("delivery", vec![KillEv::Offer, KillEv::Give]);
    p.source("editor", vec![KillEv::Deliver]);
    let agent = p.source("agent", vec![KillEv::Done, KillEv::Done]);
    p.source("killer", vec![KillEv::Kill(why), KillEv::Exit]);
    p.before((user, 0), (agent, 0));
    let r = every_order(
        b,
        &p,
        Bound::default(),
        || KillShell {
            s: Shell::new(),
            offered: false,
        },
        check_kill,
    );
    assert_eq!(r.mode, Mode::Exhaustive);
    assert_eq!(r.orders, 11_340);
}

#[test]
fn every_order_a_send_after_the_users_kill_is_refused() {
    saman::entry(|b| {
        kill_orders(b, KillWhy::User);
    })
    .unwrap();
}

#[test]
fn every_order_a_send_while_the_hub_ends_is_kept() {
    saman::entry(|b| {
        kill_orders(b, KillWhy::HubEnding);
    })
    .unwrap();
}

// ---- the hub's end keeps a prompt that has not reached the agent ----

/// The user sends two prompts; the shell sends each turn's prompt in a step of its own (the turn's task); the agent
/// answers what it works on; the hub ends (its process group goes), then the process exits.
#[derive(Clone, Debug)]
enum SendEv {
    Send(&'static str),
    Prompt,
    Write,
    Done,
    HubEnds,
    Exit,
}
skuld::events!(SendEv {
    Send,
    Prompt,
    Write,
    Done,
    HubEnds,
    Exit
});

struct SendShell(Shell);

impl Core for SendShell {
    type Event = SendEv;

    fn step(&mut self, _b: &saman::Blocking, ev: SendEv) -> Vec<SendEv> {
        let s = &mut self.0;
        match ev {
            SendEv::Send(t) => s.send(t),
            SendEv::Prompt => s.send_prompt(),
            SendEv::Write => s.write_prompt(),
            SendEv::Done => s.done(),
            SendEv::HubEnds => {
                s.kill(KillWhy::HubEnding);
            }
            SendEv::Exit => {
                s.close();
                s.exit();
            }
        }
        Vec::new()
    }
}

fn check_send(q: &SendShell, _: &[SendEv]) -> Result<(), String> {
    let s = &q.0;
    s.settled()?;
    // the next start finds every prompt that did not reach the agent in the queue on disk (`after_step` holds the
    // disk to the core's queue)
    if !s.lost.is_empty() {
        return Err(format!(
            "{:?} sent to the agent the hub's end was ending: lost",
            s.lost
        ));
    }
    if let Some((t, text)) = &s.unsent {
        return Err(format!(
            "turn {t} ({text}) never reached the agent and is not queued"
        ));
    }
    // (a prompt sent after the exit is refused: its sender keeps it)
    let mut seen = s.reached.clone();
    seen.extend(s.core.queue().texts());
    seen.extend(s.refused.iter().cloned());
    seen.sort();
    let mut sent = s.sent.clone();
    sent.sort();
    if seen != sent {
        return Err(format!(
            "sent {sent:?}; reached the agent {:?}, queued {:?}, refused {:?}",
            s.reached,
            s.core.queue().texts(),
            s.refused
        ));
    }
    Ok(())
}

#[test]
fn every_order_the_hubs_end_keeps_a_prompt_that_has_not_reached_the_agent() {
    saman::entry(|b| {
        let mut p = Partial::new();
        p.source("user", vec![SendEv::Send("u1"), SendEv::Send("u2")]);
        // the line goes with the prompt here, so a write of its own finds nothing to write
        p.source(
            "turn",
            vec![SendEv::Prompt, SendEv::Write, SendEv::Prompt, SendEv::Write],
        );
        p.source("agent", vec![SendEv::Done, SendEv::Done]);
        p.source("hub", vec![SendEv::HubEnds, SendEv::Exit]);
        let r = every_order(
            b,
            &p,
            Bound::default(),
            || SendShell(Shell::with_gap()),
            check_send,
        );
        assert_eq!(r.mode, Mode::Exhaustive);
        assert_eq!(r.orders, 18_900);
    })
    .unwrap();
}

/// The same with the line written in a step of its own after `Sending`, once the transcript and the row are on the disk:
/// the hub's end (or the agent's exit after it) may come in between.
#[test]
fn every_order_the_hubs_end_keeps_a_prompt_whose_line_is_not_written() {
    saman::entry(|b| {
        let mut p = Partial::new();
        p.source("user", vec![SendEv::Send("u1"), SendEv::Send("u2")]);
        p.source(
            "turn",
            vec![SendEv::Prompt, SendEv::Write, SendEv::Prompt, SendEv::Write],
        );
        p.source("agent", vec![SendEv::Done, SendEv::Done]);
        p.source("hub", vec![SendEv::HubEnds, SendEv::Exit]);
        let r = every_order(
            b,
            &p,
            Bound::default(),
            || SendShell(Shell::with_write_gap()),
            check_send,
        );
        assert_eq!(r.mode, Mode::Exhaustive);
        assert_eq!(r.orders, 18_900);
    })
    .unwrap();
}

// ---- the queue on disk keeps a prompt until it reaches the agent ----

/// The user sends two prompts; the turn's task sends each turn's prompt in a step of its own; the agent answers what
/// it works on; the hub dies with no end step (a SIGKILL, a crash), and nothing of it runs after.  The next start
/// runs what the queue on disk holds.
#[derive(Clone, Debug)]
enum DieEv {
    Send(&'static str),
    Prompt,
    Done,
    Dies,
}
skuld::events!(DieEv {
    Send,
    Prompt,
    Done,
    Dies
});

struct DieShell {
    s: Shell,
    dead: bool,
}

impl Core for DieShell {
    type Event = DieEv;

    fn step(&mut self, _b: &saman::Blocking, ev: DieEv) -> Vec<DieEv> {
        if self.dead {
            return Vec::new();
        }
        let s = &mut self.s;
        match ev {
            DieEv::Send(t) => s.send(t),
            DieEv::Prompt => s.send_prompt(),
            DieEv::Done => s.done(),
            DieEv::Dies => self.dead = true,
        }
        Vec::new()
    }
}

fn check_die(d: &DieShell, _: &[DieEv]) -> Result<(), String> {
    let s = &d.s;
    s.settled()?;
    // every prompt sent reached the agent, or the next start finds it on disk
    let mut seen = s.reached.clone();
    seen.extend(s.disk.0.iter().cloned());
    seen.sort();
    let mut sent = s.sent.clone();
    sent.sort();
    if seen != sent {
        return Err(format!(
            "sent {sent:?}; reached the agent {:?}, on disk {:?}: the rest is lost",
            s.reached, s.disk.0
        ));
    }
    Ok(())
}

#[test]
fn every_order_the_queue_on_disk_keeps_a_prompt_until_it_reaches_the_agent() {
    saman::entry(|b| {
        let mut p = Partial::new();
        p.source("user", vec![DieEv::Send("u1"), DieEv::Send("u2")]);
        p.source("turn", vec![DieEv::Prompt, DieEv::Prompt]);
        p.source("agent", vec![DieEv::Done, DieEv::Done]);
        p.source("hub", vec![DieEv::Dies]);
        let r = every_order(
            b,
            &p,
            Bound::default(),
            || DieShell {
                s: Shell::with_gap(),
                dead: false,
            },
            check_die,
        );
        assert_eq!(r.mode, Mode::Exhaustive);
        assert_eq!(r.orders, 630);
    })
    .unwrap();
}

// ---- an exit before the send keeps the prompt for the next start ----

/// The user sends a prompt; the turn's task sends it in a step of its own; the agent's process exits, and the session
/// is resumed afterwards from the queue on disk; the freshness gate puts a notice in the queue (a queue write, also on
/// the exited session).  The resumed session runs what the queue on disk holds.
#[derive(Clone, Debug)]
enum ExitEv {
    Send(&'static str),
    Prompt,
    Write,
    Edit,
    Exit,
    Resume,
}
skuld::events!(ExitEv {
    Send,
    Prompt,
    Write,
    Edit,
    Exit,
    Resume
});

struct ExitShell {
    s: Shell,
    /// What reached the resumed session's agent.
    resumed: Vec<String>,
}

const NOTICE: &str = "notice";

impl Core for ExitShell {
    type Event = ExitEv;

    fn step(&mut self, _b: &saman::Blocking, ev: ExitEv) -> Vec<ExitEv> {
        let s = &mut self.s;
        match ev {
            ExitEv::Send(t) => s.send(t),
            ExitEv::Prompt => s.send_prompt(),
            ExitEv::Write => s.write_prompt(),
            ExitEv::Edit => {
                s.feed(TurnEvent::QueueEdited(QueueEdit::SteerIn(Out::fixed(
                    NOTICE,
                    &[],
                ))));
            }
            ExitEv::Exit => {
                s.close();
                s.exit();
            }
            // the next start (`resume_row_with`): the queue and pause on disk; the queue runs, one turn after another
            ExitEv::Resume => {
                let mut q = crate::queue::Queue::default();
                for t in &s.disk.0 {
                    q.push(Out::user(t.clone()), Origin::User, false);
                }
                let mut c = TurnCore::new();
                c.resume(q, s.disk.1, None);
                c.ready();
                // each turn's end starts the next
                let mut fx = c.start_next();
                while let Some(TurnEffect::StartTurn { turn, item }) = fx
                    .into_iter()
                    .find(|e| matches!(e, TurnEffect::StartTurn { .. }))
                {
                    c.step(TurnEvent::Sending { turn });
                    c.step(TurnEvent::Written { turn });
                    self.resumed.push(item.text);
                    fx = c.step(TurnEvent::PromptDone {
                        turn,
                        cancelled: false,
                        jobs: false,
                    });
                }
            }
        }
        Vec::new()
    }
}

fn check_exit(e: &ExitShell, _: &[ExitEv]) -> Result<(), String> {
    let s = &e.s;
    s.settled()?;
    // every prompt sent reached an agent once: before the exit, or the resumed session's
    let mut seen: Vec<String> = s.reached.iter().chain(&e.resumed).cloned().collect();
    seen.retain(|t| t != NOTICE);
    seen.sort();
    let mut sent = s.sent.clone();
    sent.sort();
    if seen != sent {
        return Err(format!(
            "sent {sent:?}; reached the agent {:?}, the resumed one {:?}",
            s.reached, e.resumed
        ));
    }
    Ok(())
}

#[test]
fn every_order_an_exit_before_the_send_keeps_the_prompt_for_the_next_start() {
    saman::entry(|b| {
        let mut p = Partial::new();
        let user = p.source("user", vec![ExitEv::Send("u1")]);
        // the line goes with the prompt here, so a write of its own finds nothing to write
        let turn = p.source("turn", vec![ExitEv::Prompt, ExitEv::Write]);
        p.source("gate", vec![ExitEv::Edit]);
        let process = p.source("process", vec![ExitEv::Exit, ExitEv::Resume]);
        // the turn's task sends only a turn that started; the process exits once the session works on something
        p.before((user, 0), (turn, 0));
        p.before((user, 0), (process, 0));
        let r = every_order(
            b,
            &p,
            Bound::default(),
            || ExitShell {
                s: Shell::with_gap(),
                resumed: Vec::new(),
            },
            check_exit,
        );
        assert_eq!(r.mode, Mode::Exhaustive);
        assert_eq!(r.orders, 36);
    })
    .unwrap();
}

/// The same with the line written in a step of its own after `Sending`: an exit in between keeps the prompt too, and the
/// line does not go to the process that is gone.
#[test]
fn every_order_an_exit_before_the_prompts_line_keeps_the_prompt_for_the_next_start() {
    saman::entry(|b| {
        let mut p = Partial::new();
        let user = p.source("user", vec![ExitEv::Send("u1")]);
        let turn = p.source("turn", vec![ExitEv::Prompt, ExitEv::Write]);
        p.source("gate", vec![ExitEv::Edit]);
        let process = p.source("process", vec![ExitEv::Exit, ExitEv::Resume]);
        p.before((user, 0), (turn, 0));
        p.before((user, 0), (process, 0));
        let r = every_order(
            b,
            &p,
            Bound::default(),
            || ExitShell {
                s: Shell::with_write_gap(),
                resumed: Vec::new(),
            },
            check_exit,
        );
        assert_eq!(r.mode, Mode::Exhaustive);
        assert_eq!(r.orders, 36);
    })
    .unwrap();
}

// ---- a prompt that cannot go ends its turn ----

/// The user sends two prompts, stops and delivers; the turn's task lets a prompt go and cannot write its line (a disk
/// that does not answer), then lets one go and writes it; the agent answers what it works on.
#[derive(Clone, Debug)]
enum NotSentEv {
    Send(&'static str),
    Stop,
    Deliver,
    Prompt,
    NotSent,
    Write,
    Done,
}
skuld::events!(NotSentEv {
    Send,
    Stop,
    Deliver,
    Prompt,
    NotSent,
    Write,
    Done
});

struct NotSentShell(Shell);

impl Core for NotSentShell {
    type Event = NotSentEv;

    fn step(&mut self, _b: &saman::Blocking, ev: NotSentEv) -> Vec<NotSentEv> {
        let s = &mut self.0;
        match ev {
            NotSentEv::Send(t) => s.send(t),
            NotSentEv::Stop => {
                s.feed(TurnEvent::Stop);
            }
            NotSentEv::Deliver => s.deliver(),
            NotSentEv::Prompt => s.send_prompt(),
            NotSentEv::NotSent => s.not_sent(),
            NotSentEv::Write => s.write_prompt(),
            NotSentEv::Done => s.done(),
        }
        Vec::new()
    }
}

fn check_not_sent(q: &NotSentShell, _: &[NotSentEv]) -> Result<(), String> {
    let s = &q.0;
    s.settled()?;
    s.no_stall()?;
    // the user reads why nothing runs, and each prompt ran or waits (a Stop with no turn running ended the session: its
    // queue went with it)
    if s.killed_by_user {
        return Ok(());
    }
    let mut seen = s.reached.clone();
    seen.extend(s.core.kept().texts());
    seen.sort();
    let mut sent = s.sent.clone();
    sent.sort();
    if seen != sent {
        return Err(format!(
            "sent {sent:?}; reached the agent {:?}, waiting {:?}",
            s.reached,
            s.core.kept().texts()
        ));
    }
    Ok(())
}

#[test]
fn every_order_a_prompt_that_cannot_go_ends_its_turn_and_waits() {
    saman::entry(|b| {
        let mut p = Partial::new();
        let user = p.source(
            "user",
            vec![
                NotSentEv::Send("a"),
                NotSentEv::Send("b"),
                NotSentEv::Stop,
                NotSentEv::Deliver,
            ],
        );
        let turn = p.source(
            "turn",
            vec![
                NotSentEv::Prompt,
                NotSentEv::NotSent,
                NotSentEv::Prompt,
                NotSentEv::Write,
            ],
        );
        let agent = p.source("agent", vec![NotSentEv::Done]);
        p.before((user, 0), (turn, 0));
        p.before((user, 0), (agent, 0));
        let r = every_order(
            b,
            &p,
            Bound::default(),
            || NotSentShell(Shell::with_write_gap()),
            check_not_sent,
        );
        assert_eq!(r.mode, Mode::Exhaustive);
        assert!(r.orders > 100, "{} orders", r.orders);
    })
    .unwrap();
}

/// Pure (D). What the user reads after it: the session is idle, the queue is held by an error, and the prompt is its
/// first. A Stop that waited for the line sends no cancel.
#[test]
fn a_prompt_that_cannot_go_holds_the_queue_with_its_error() {
    for stopped in [false, true] {
        let mut c = TurnCore::new();
        c.ready();
        c.step(send("a"));
        c.step(send("b"));
        c.step(TurnEvent::Sending { turn: 1 });
        if stopped {
            c.step(TurnEvent::Stop);
        }
        let fx = c.step(TurnEvent::NotSent {
            turn: 1,
            jobs: false,
        });
        assert_eq!(
            fx,
            [
                TurnEffect::EndTurn {
                    turn: 1,
                    waiting: false,
                    paused: true
                },
                TurnEffect::Persist,
                TurnEffect::Announce
            ],
            "stopped: {stopped}"
        );
        assert_eq!(c.status(), SessionStatus::Idle);
        assert_eq!(c.queue().texts(), ["a", "b"]);
        assert!(c.holds().contains(&Hold::Error {
            kind: ErrorKind::NotSent
        }));
        assert!(!c.writes(1), "its line does not go after its end");
        assert_eq!(c.step(TurnEvent::Written { turn: 1 }), []);
        assert!(starts(
            &c.step(TurnEvent::QueueEdited(QueueEdit::Deliver)),
            "a"
        ));
    }
}

/// Pure (D). The agent that took no line exits: its exit says why, so the next start runs the prompt without a delivery.
#[test]
fn an_exit_lifts_the_hold_of_a_prompt_that_could_not_go() {
    let mut c = TurnCore::new();
    c.ready();
    c.step(send("a"));
    c.step(TurnEvent::Sending { turn: 1 });
    c.step(TurnEvent::NotSent {
        turn: 1,
        jobs: false,
    });
    c.step(TurnEvent::Exited);
    c.launched();
    assert!(starts(&c.start_next(), "a"), "{:?}", c.holds());
}

/// Pure (D). A prompt that the deny list holds when it leaves the queue is gone: nothing of it waits or goes, and the
/// next prompt starts.
#[test]
fn a_withheld_prompt_leaves_the_queue_and_the_next_one_starts() {
    let mut c = TurnCore::new();
    c.ready();
    c.step(send("a"));
    c.step(send("b"));
    let fx = c.step(TurnEvent::Withheld { turn: 1 });
    assert!(fx.contains(&TurnEffect::PutBack { turn: 1 }), "{fx:?}");
    assert!(starts(&fx, "b"), "{fx:?}");
    assert!(!c.kept().texts().contains(&"a".to_string()));
    let late = c.step(TurnEvent::Sending { turn: 1 });
    assert!(late.is_empty(), "{late:?}");
}

/// Pure (D). A swap (a rewind, a move) or the user's kill while the line is not written: the prompt goes to the new
/// conversation, or is discarded with the queue (its sender is told).
#[test]
fn a_swap_or_a_kill_takes_back_a_prompt_whose_line_is_not_written() {
    let sending = || {
        let mut c = TurnCore::new();
        c.ready();
        c.step(send("a"));
        c.step(TurnEvent::Sending { turn: 1 });
        c
    };
    let mut c = sending();
    let fx = c.step(TurnEvent::Detach);
    assert!(!fx.contains(&TurnEffect::CancelTurn), "{fx:?}");
    assert!(!c.writes(1));
    assert!(starts(&c.step(TurnEvent::Reattach { told: None }), "a"));

    let mut c = sending();
    let fx = c.step(TurnEvent::Kill { why: KillWhy::User });
    assert!(!c.writes(1));
    // the queue numbered the prompt it took
    let mut numbered = item("a", Origin::User);
    numbered.id = 1;
    assert!(fx.contains(&TurnEffect::Discard(vec![numbered])), "{fx:?}");
}

// ---- a Stop before the send wins ----

/// The user sends two prompts, stops and delivers the held queue; the turn's task sends each turn's prompt in a step
/// of its own (a Stop may come between a turn's start and its send); the agent answers what it works on; the stop's
/// deadline fires.
#[derive(Clone, Debug)]
enum GapStopEv {
    Send(&'static str),
    Stop,
    Deliver,
    Prompt,
    Write,
    Done,
    Due(usize),
}
skuld::events!(GapStopEv {
    Send,
    Stop,
    Deliver,
    Prompt,
    Write,
    Done,
    Due
});

struct GapStopShell(Shell);

impl Core for GapStopShell {
    type Event = GapStopEv;

    fn step(&mut self, _b: &saman::Blocking, ev: GapStopEv) -> Vec<GapStopEv> {
        let s = &mut self.0;
        match ev {
            GapStopEv::Send(t) => s.send(t),
            GapStopEv::Stop => {
                s.feed(TurnEvent::Stop);
            }
            GapStopEv::Deliver => s.deliver(),
            GapStopEv::Prompt => s.send_prompt(),
            GapStopEv::Write => s.write_prompt(),
            GapStopEv::Done => s.done(),
            GapStopEv::Due(i) => s.due(i),
        }
        Vec::new()
    }
}

fn check_gap_stop(g: &GapStopShell, _: &[GapStopEv]) -> Result<(), String> {
    let s = &g.0;
    // (no prompt went after its cancel: `send_prompt` notes it)
    s.settled()?;
    if let Some((t, n)) = s.cancels.iter().find(|(_, n)| **n > 1) {
        return Err(format!("turn {t} was told to cancel {n} times"));
    }
    s.no_stall()
}

#[test]
fn every_order_a_stop_before_the_send_keeps_the_prompt_from_the_agent() {
    saman::entry(|b| {
        let mut p = Partial::new();
        let user = p.source(
            "user",
            vec![
                GapStopEv::Send("a"),
                GapStopEv::Send("b"),
                GapStopEv::Stop,
                GapStopEv::Deliver,
            ],
        );
        // (this shell writes the line with `Prompt`: its `Write` steps change nothing)
        let turn = p.source(
            "turn",
            vec![
                GapStopEv::Prompt,
                GapStopEv::Write,
                GapStopEv::Prompt,
                GapStopEv::Write,
            ],
        );
        let agent = p.source("agent", vec![GapStopEv::Done, GapStopEv::Done]);
        let timer = p.source("timer", vec![GapStopEv::Due(0)]);
        p.before((user, 0), (turn, 0));
        p.before((user, 0), (agent, 0));
        p.before((user, 2), (timer, 0));
        let r = every_order(
            b,
            &p,
            Bound::default(),
            || GapStopShell(Shell::with_gap()),
            check_gap_stop,
        );
        assert_eq!(r.mode, Mode::Exhaustive);
        assert!(r.orders > 100, "{} orders", r.orders);
    })
    .unwrap();
}

/// The shell awaits between `Sending` and writing the prompt's line (the tree's snapshot): a Stop in between sends
/// its cancel after the line, and its deadline runs from there (`agents/stop-is-the-only-cancel` on a slow disk).
#[test]
fn every_order_a_stop_before_the_prompts_line_cancels_after_it() {
    saman::entry(|b| {
        let mut p = Partial::new();
        let user = p.source(
            "user",
            vec![
                GapStopEv::Send("a"),
                GapStopEv::Send("b"),
                GapStopEv::Stop,
                GapStopEv::Deliver,
            ],
        );
        let turn = p.source(
            "turn",
            vec![
                GapStopEv::Prompt,
                GapStopEv::Write,
                GapStopEv::Prompt,
                GapStopEv::Write,
            ],
        );
        let agent = p.source("agent", vec![GapStopEv::Done, GapStopEv::Done]);
        let timer = p.source("timer", vec![GapStopEv::Due(0)]);
        p.before((user, 0), (turn, 0));
        p.before((user, 0), (agent, 0));
        p.before((user, 2), (timer, 0));
        let r = every_order(
            b,
            &p,
            Bound::default(),
            || GapStopShell(Shell::with_write_gap()),
            check_gap_stop,
        );
        assert_eq!(r.mode, Mode::Exhaustive);
        assert!(r.orders > 100, "{} orders", r.orders);
    })
    .unwrap();
}

// ---- a delivered peer message a user's kill discards goes back to the store's queue ----

/// The user sends a prompt; the hub's delivery (`deliver::pass`) finds the session free and marks the peer's message
/// `sending`, prompts it (a turn may have started in between: it is queued; a refusal puts it back), then marks it
/// `delivered`; the agent answers what it works on; the user kills the session, then its process exits.
#[derive(Clone, Debug)]
enum DeliverEv {
    Send(&'static str),
    Offer,
    Give,
    Mark,
    Done,
    Kill,
    Exit,
}
skuld::events!(DeliverEv {
    Send,
    Offer,
    Give,
    Mark,
    Done,
    Kill,
    Exit
});

/// The message's state in the store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Msg {
    Queued,
    Sending,
    Delivered,
}

struct DeliverShell {
    s: Shell,
    msg: Msg,
    /// The session took the message's prompt (`prompt_keyed` answered).
    given: bool,
}

const MESSAGE_KEY: &str = "message:1";

impl Core for DeliverShell {
    type Event = DeliverEv;

    fn step(&mut self, _b: &saman::Blocking, ev: DeliverEv) -> Vec<DeliverEv> {
        match ev {
            DeliverEv::Send(t) => self.s.send(t),
            DeliverEv::Offer => {
                if self.msg == Msg::Queued && self.s.core.is_free() {
                    self.msg = Msg::Sending;
                }
            }
            DeliverEv::Give => {
                if self.msg == Msg::Sending {
                    self.given = self.s.prompt_keyed(
                        "p1",
                        Origin::Peer("w".into()),
                        true,
                        Some(MESSAGE_KEY),
                    );
                    if !self.given {
                        // `messages::unsend`
                        self.msg = Msg::Queued;
                    }
                }
            }
            // `messages::delivered`: only a message still `sending` (a kill may have put it back)
            DeliverEv::Mark => {
                if self.given && self.msg == Msg::Sending {
                    self.msg = Msg::Delivered;
                }
            }
            DeliverEv::Done => self.s.done(),
            DeliverEv::Kill => {
                // what the kill discards that the store gave the session goes back to `queued` (`deliver::put_back`)
                for e in self.s.kill(KillWhy::User) {
                    if let TurnEffect::Discard(items) = e
                        && items.iter().any(|i| i.key.as_deref() == Some(MESSAGE_KEY))
                    {
                        self.msg = Msg::Queued;
                    }
                }
            }
            DeliverEv::Exit => {
                self.s.close();
                self.s.exit();
            }
        }
        Vec::new()
    }
}

fn check_deliver(d: &DeliverShell, _: &[DeliverEv]) -> Result<(), String> {
    let s = &d.s;
    s.settled()?;
    let ran = s.started.iter().any(|(_, t)| t == "p1");
    // delivered: its prompt ran; else the store still has it queued for the next pass (the user's kill discards the
    // session's own queue)
    match d.msg {
        Msg::Delivered if !ran => Err(format!(
            "the message is delivered, but its prompt never ran (queued {:?} when the user killed the session)",
            s.core.queue().texts()
        )),
        Msg::Queued if ran => Err("the message ran and is queued again".into()),
        Msg::Sending => Err("the message is left sending".into()),
        _ => Ok(()),
    }
}

#[test]
fn every_order_a_delivered_message_a_kill_discards_is_queued_again() {
    saman::entry(|b| {
        let mut p = Partial::new();
        let user = p.source("user", vec![DeliverEv::Send("u1")]);
        p.source(
            "delivery",
            vec![DeliverEv::Offer, DeliverEv::Give, DeliverEv::Mark],
        );
        let agent = p.source("agent", vec![DeliverEv::Done, DeliverEv::Done]);
        p.source("killer", vec![DeliverEv::Kill, DeliverEv::Exit]);
        p.before((user, 0), (agent, 0));
        let r = every_order(
            b,
            &p,
            Bound::default(),
            || DeliverShell {
                s: Shell::new(),
                msg: Msg::Queued,
                given: false,
            },
            check_deliver,
        );
        assert_eq!(r.mode, Mode::Exhaustive);
        assert_eq!(r.orders, 560);
    })
    .unwrap();
}

// ---- a held permission is answered or cancelled once ----

/// The user sends a prompt, answers both requests and stops; the matrix asks the user about the agent's two requests
/// (its answer comes in a task of its own, so it may come after the turn was cancelled or ended); the agent completes
/// a tool call and answers its turn; the user pauses after the tool call; the cockpit settles the first request's
/// card.
#[derive(Clone, Debug)]
enum PermEv {
    Send,
    Ask(u64),
    Answer(u64),
    Stop,
    Pause,
    ToolCompleted,
    Done,
}
skuld::events!(PermEv {
    Send,
    Ask,
    Answer,
    Stop,
    Pause,
    ToolCompleted,
    Done
});

struct PermShell(Shell);

impl Core for PermShell {
    type Event = PermEv;

    fn step(&mut self, _b: &saman::Blocking, ev: PermEv) -> Vec<PermEv> {
        let s = &mut self.0;
        match ev {
            PermEv::Send => s.send("u1"),
            // the reader received it during turn 1; the matrix's decision may come after the turn's end
            PermEv::Ask(request) => {
                s.asked.push(request);
                s.turn_of.insert(request, 1);
                s.feed(TurnEvent::PermissionAsked {
                    request,
                    turn: 1,
                    card: None,
                });
            }
            PermEv::Answer(request) => {
                s.feed(TurnEvent::PermissionAnswered { request });
            }
            PermEv::Stop => {
                s.feed(TurnEvent::Stop);
            }
            PermEv::Pause => s.pause(),
            PermEv::ToolCompleted => {
                s.feed(TurnEvent::ToolCompleted);
            }
            PermEv::Done => s.done(),
        }
        Vec::new()
    }
}

/// Once turn 1 is over or cancelled, every request asked has its one reply; while it runs, the rest wait.
fn replied_once_over(s: &Shell) -> Result<(), String> {
    let over = s.ended.contains(&1) || s.cancels.contains_key(&1);
    for r in &s.asked {
        let replied = s.replies.contains_key(r);
        let held = s.core.held().contains(r);
        if replied == held {
            return Err(format!(
                "r{r}: replied {replied}, held {held} (turn 1 over or cancelled: {over})"
            ));
        }
        if over && !replied {
            return Err(format!("r{r} waits, but turn 1 is over or cancelled"));
        }
    }
    Ok(())
}

fn check_perm(p: &PermShell, _: &[PermEv]) -> Result<(), String> {
    p.0.settled()?;
    replied_once_over(&p.0)
}

#[test]
fn every_order_a_held_permission_is_answered_or_cancelled_once() {
    saman::entry(|b| {
        let mut p = Partial::new();
        let user = p.source(
            "user",
            vec![
                PermEv::Send,
                PermEv::Answer(1),
                PermEv::Answer(2),
                PermEv::Stop,
            ],
        );
        let matrix = p.source("matrix", vec![PermEv::Ask(1), PermEv::Ask(2)]);
        let agent = p.source("agent", vec![PermEv::ToolCompleted, PermEv::Done]);
        let pauser = p.source("pauser", vec![PermEv::Pause]);
        p.source("cockpit", vec![PermEv::Answer(1)]);
        // the agent asks and works only in a turn, and the pause is the user's, after the send
        p.before((user, 0), (matrix, 0));
        p.before((user, 0), (agent, 0));
        p.before((user, 0), (pauser, 0));
        let r = every_order(
            b,
            &p,
            Bound::default(),
            || PermShell(Shell::new()),
            check_perm,
        );
        assert_eq!(r.mode, Mode::Exhaustive);
        assert!(r.orders > 100, "{} orders", r.orders);
    })
    .unwrap();
}

// ---- a matrix card nobody will answer is withdrawn ----

/// The user sends a prompt and stops; the agent sends two requests that ask the same question in the turn it works
/// on, and answers it; the matrix decides on each in a task of its own (possibly after the turn was cancelled or
/// ended), through the one open card for that question, or a new one; the cockpit settles the open card.
#[derive(Clone, Debug)]
enum CardEv {
    Send,
    Stop,
    Request(u64),
    Done,
    Decide(u64),
    Settle,
}
skuld::events!(CardEv {
    Send,
    Stop,
    Request,
    Done,
    Decide,
    Settle
});

/// A matrix card in the store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Card {
    Open,
    Settled,
    Withdrawn,
}

struct CardShell {
    s: Shell,
    cards: BTreeMap<i64, Card>,
}

impl CardShell {
    /// The open card of the question, or a new one (`norn::write::cards::matrix_card`).
    fn card(&mut self) -> i64 {
        if let Some((c, _)) = self.cards.iter().find(|(_, st)| **st == Card::Open) {
            return *c;
        }
        let c = 7 + self.cards.len() as i64;
        self.cards.insert(c, Card::Open);
        c
    }
}

impl Core for CardShell {
    type Event = CardEv;

    fn step(&mut self, _b: &saman::Blocking, ev: CardEv) -> Vec<CardEv> {
        match ev {
            CardEv::Send => self.s.send("u1"),
            CardEv::Stop => {
                self.s.feed(TurnEvent::Stop);
            }
            // the agent asks only while it works on a turn; the reader stamps that turn
            CardEv::Request(request) => {
                if let Some(t) = self.s.running {
                    self.s.turn_of.insert(request, t);
                }
            }
            CardEv::Done => self.s.done(),
            CardEv::Decide(request) => {
                if let Some(&turn) = self.s.turn_of.get(&request) {
                    let card = self.card();
                    self.s.card_of.insert(request, card);
                    self.s.asked.push(request);
                    self.s.feed(TurnEvent::PermissionAsked {
                        request,
                        turn,
                        card: Some(card),
                    });
                }
            }
            // `cards/settle` in the cockpit, then `Hub::card_settled`: the requests waiting on it go on
            CardEv::Settle => {
                if let Some((&c, _)) = self.cards.iter().find(|(_, st)| **st == Card::Open) {
                    self.cards.insert(c, Card::Settled);
                    let on: Vec<u64> = self
                        .s
                        .core
                        .held()
                        .into_iter()
                        .filter(|r| self.s.card_of.get(r) == Some(&c))
                        .collect();
                    for request in on {
                        self.s.feed(TurnEvent::PermissionAnswered { request });
                    }
                }
            }
        }
        // `card_withdraw`: only an open card moves
        for c in &self.s.withdrawn {
            if self.cards.get(c) == Some(&Card::Open) {
                self.cards.insert(*c, Card::Withdrawn);
            }
        }
        Vec::new()
    }
}

fn check_cards(c: &CardShell, _: &[CardEv]) -> Result<(), String> {
    c.s.settled()?;
    replied_once_over(&c.s)?;
    // a card still open is one a request still waits on: none is left in the needs-you lists for nobody
    let held = c.s.core.held();
    for (card, st) in &c.cards {
        let waited = held.iter().any(|r| c.s.card_of.get(r) == Some(card));
        if *st == Card::Open && !waited {
            return Err(format!(
                "card {card} stays open, but no request waits on it (replies {:?})",
                c.s.replies
            ));
        }
    }
    Ok(())
}

#[test]
fn every_order_a_card_nobody_will_answer_is_withdrawn() {
    saman::entry(|b| {
        let mut p = Partial::new();
        let user = p.source("user", vec![CardEv::Send, CardEv::Stop]);
        let agent = p.source(
            "agent",
            vec![CardEv::Request(1), CardEv::Request(2), CardEv::Done],
        );
        let matrix = p.source("matrix", vec![CardEv::Decide(1), CardEv::Decide(2)]);
        p.source("cockpit", vec![CardEv::Settle]);
        // the agent works only once something was sent; the matrix decides on what the reader received
        p.before((user, 0), (agent, 0));
        p.before((agent, 0), (matrix, 0));
        p.before((agent, 1), (matrix, 1));
        let r = every_order(
            b,
            &p,
            Bound::default(),
            || CardShell {
                s: Shell::new(),
                cards: BTreeMap::new(),
            },
            check_cards,
        );
        assert_eq!(r.mode, Mode::Exhaustive);
        assert!(r.orders > 100, "{} orders", r.orders);
    })
    .unwrap();
}

// ---- a kill or an exit cancels what is held ----

/// How the session's process ends.
#[derive(Clone, Copy, Debug)]
enum Ending {
    /// A kill (the user's, or the hub's end), then the exit.
    Kill(KillWhy),
    /// The process exits on its own, before its turn's prompt fails.
    Crash,
}

/// The user sends two prompts and answers the first request; the agent sends a request in the turn it works on,
/// answers it and sends another in the next; the matrix asks the user about each (in a task of its own, so possibly
/// after its turn is over); the process ends.
#[derive(Clone, Debug)]
enum EndEv {
    Send(&'static str),
    Answer(u64),
    Request(u64),
    Done,
    Decide(u64),
    /// The kill (0) or the exit (1).
    End(Ending, u8),
}
skuld::events!(EndEv {
    Send,
    Answer,
    Request,
    Done,
    Decide,
    End
});

struct EndShell(Shell);

impl Core for EndShell {
    type Event = EndEv;

    fn step(&mut self, _b: &saman::Blocking, ev: EndEv) -> Vec<EndEv> {
        let s = &mut self.0;
        match ev {
            EndEv::Send(t) => s.send(t),
            EndEv::Answer(request) => {
                s.feed(TurnEvent::PermissionAnswered { request });
            }
            // the agent asks only while it works on a turn; the reader stamps that turn
            EndEv::Request(request) => {
                if let Some(t) = s.running {
                    s.turn_of.insert(request, t);
                }
            }
            EndEv::Done => s.done(),
            EndEv::Decide(request) => {
                if let Some(&turn) = s.turn_of.get(&request) {
                    s.asked.push(request);
                    s.feed(TurnEvent::PermissionAsked {
                        request,
                        turn,
                        card: None,
                    });
                }
            }
            EndEv::End(Ending::Kill(why), 0) => {
                s.kill(why);
            }
            EndEv::End(Ending::Kill(_), _) => {
                s.close();
                s.exit();
            }
            EndEv::End(Ending::Crash, _) => {
                s.exit();
                s.close();
            }
        }
        Vec::new()
    }
}

fn check_end(e: &EndShell, _: &[EndEv]) -> Result<(), String> {
    let s = &e.0;
    s.settled()?;
    // the process is gone: every request asked has its one reply
    if let Some(r) = s.asked.iter().find(|r| !s.replies.contains_key(*r)) {
        return Err(format!("r{r} waits after the exit"));
    }
    Ok(())
}

fn end_orders(b: &saman::Blocking, how: Ending) -> u64 {
    let mut p = Partial::new();
    let user = p.source(
        "user",
        vec![EndEv::Send("u1"), EndEv::Send("u2"), EndEv::Answer(1)],
    );
    let agent = p.source(
        "agent",
        vec![EndEv::Request(1), EndEv::Done, EndEv::Request(2)],
    );
    let matrix = p.source("matrix", vec![EndEv::Decide(1), EndEv::Decide(2)]);
    let end = match how {
        Ending::Kill(_) => vec![EndEv::End(how, 0), EndEv::End(how, 1)],
        Ending::Crash => vec![EndEv::End(how, 1)],
    };
    p.source("end", end);
    // the agent works only once something was sent; the second request is for the second prompt's turn; the matrix
    // decides on what the reader received
    p.before((user, 0), (agent, 0));
    p.before((user, 1), (agent, 2));
    p.before((agent, 0), (matrix, 0));
    p.before((agent, 2), (matrix, 1));
    let r = every_order(
        b,
        &p,
        Bound::default(),
        || EndShell(Shell::new()),
        check_end,
    );
    assert_eq!(r.mode, Mode::Exhaustive);
    r.orders
}

#[test]
fn every_order_the_users_kill_cancels_what_is_held() {
    saman::entry(|b| {
        assert_eq!(end_orders(b, Ending::Kill(KillWhy::User)), 2_295);
    })
    .unwrap();
}

#[test]
fn every_order_the_hubs_end_cancels_what_is_held() {
    saman::entry(|b| {
        assert_eq!(end_orders(b, Ending::Kill(KillWhy::HubEnding)), 2_295);
    })
    .unwrap();
}

#[test]
fn every_order_an_exit_cancels_what_is_held() {
    saman::entry(|b| {
        assert_eq!(end_orders(b, Ending::Crash), 459);
    })
    .unwrap();
}

// ---- single cases the shell relies on ----

#[test]
fn only_an_idle_unheld_session_with_nothing_queued_is_free() {
    let mut c = TurnCore::new();
    c.ready();
    assert!(c.is_free());
    c.step(send("a"));
    assert!(!c.is_free(), "a turn runs");
    c.step(TurnEvent::PromptDone {
        turn: 1,
        cancelled: false,
        jobs: true,
    });
    assert!(
        c.is_free(),
        "whether a job's result is awaited is not the core's to know (read from the running jobs)"
    );
    c.step(TurnEvent::PauseAfterTool {
        source: HoldSource::User,
    });
    assert!(!c.is_free(), "a pause holds it");
    c.step(TurnEvent::QueueEdited(QueueEdit::Deliver));
    assert!(c.is_free());
    c.queue_mut()
        .push(Out::user("waiting".into()), Origin::User, false);
    assert!(!c.is_free(), "a message is queued");
}

/// A turn running with a pause after its tool call asked by SOURCES, then CLEARED lifted: whether the next tool call
/// ends the turn and holds the queue.
fn a_tool_call_ends_the_turn(sources: &[HoldSource], cleared: &[HoldSource]) -> bool {
    let mut c = TurnCore::new();
    c.ready();
    c.step(send("a"));
    for source in sources {
        c.step(TurnEvent::PauseAfterTool { source: *source });
    }
    for source in cleared {
        c.step(TurnEvent::DropPending { source: *source });
    }
    c.step(TurnEvent::ToolCompleted);
    c.paused()
}

#[test]
fn a_budget_raise_lifts_the_budgets_hold_on_a_running_turn() {
    assert!(
        a_tool_call_ends_the_turn(&[HoldSource::Budget], &[]),
        "the hold pauses at the tool call"
    );
    assert!(
        !a_tool_call_ends_the_turn(&[HoldSource::Budget], &[HoldSource::Budget]),
        "the raise lifted it: the turn goes on past the tool call"
    );
}

#[test]
fn a_budget_raise_leaves_every_other_sources_hold() {
    for other in [
        HoldSource::Supervisor,
        HoldSource::Manager,
        HoldSource::Revert,
        HoldSource::Wheel,
        HoldSource::User,
        HoldSource::Move,
    ] {
        assert!(
            a_tool_call_ends_the_turn(&[other], &[HoldSource::Budget]),
            "{other:?}'s hold stays"
        );
        assert!(
            a_tool_call_ends_the_turn(&[HoldSource::Budget, other], &[HoldSource::Budget]),
            "{other:?}'s hold stays beside the budget's"
        );
    }
}

#[test]
fn a_send_during_the_users_kill_is_refused_and_the_session_is_not_free() {
    let mut c = TurnCore::new();
    c.ready();
    c.step(TurnEvent::Kill { why: KillWhy::User });
    assert!(!c.is_free());
    assert_eq!(c.step(send("a")), [TurnEffect::Exited]);
    assert!(c.queue().is_empty());
}

#[test]
fn a_send_when_not_free_is_nothing() {
    let mut c = TurnCore::new();
    c.ready();
    c.step(send("a"));
    let fx = c.step(TurnEvent::Send {
        item: item("b", Origin::User),
        steer_mode: false,
        if_free: true,
    });
    assert_eq!(fx, [TurnEffect::NotFree]);
    assert!(c.queue().is_empty());
}

/// Pure (D): a session started afresh after a restart (or a manager's rotation) keeps the prompts its queue on disk
/// holds and is told first what happened, in a turn of its own.
#[test]
fn a_fresh_start_is_told_first_and_keeps_its_queue() {
    let mut disk = crate::queue::Queue::default();
    disk.push(Out::user("u1".into()), Origin::User, false);
    disk.push(Out::user("p1".into()), Origin::Peer("w".into()), false);
    let mut c = TurnCore::new();
    c.resume(disk.clone(), false, Some(Out::user("told".into())));
    c.ready();
    assert_eq!(c.queue().texts(), ["told", "u1", "p1"]);
    let fx = c.start_next();
    assert!(
        matches!(&fx[..], [TurnEffect::StartTurn { item, .. }] if item.text == "told" && item.origin == Origin::Hub),
        "{fx:?}"
    );
    // a session that resumed its conversation is told nothing, and a held queue stays held
    let mut c = TurnCore::new();
    c.resume(disk, true, None);
    c.ready();
    assert_eq!(c.queue().texts(), ["u1", "p1"]);
    assert!(c.start_next().is_empty() && c.paused());
}

// ---- the conversation swapped under the session (a rewind) ----

/// The user sends and stops; the shell hands a started turn's prompt to the agent; the rewind detaches the
/// conversation and reattaches the new one, telling it TOLD first; the old conversation's agent answers the turn it
/// was on (the answer to the cancel), the new one answers its own.
/// Each order's events are one of the small enums below, which name only the kinds that order runs.
#[derive(Clone, Debug)]
enum SwapEv {
    Send(&'static str),
    Stop,
    Sending,
    Detach,
    Reattach(Option<&'static str>),
    OldDone,
    NewDone,
}

/// The core, and what the two conversations saw of it.
struct SwapShell {
    core: TurnCore,
    /// The shell sends a turn's prompt in a step of its own.
    gap: bool,
    /// The conversation turns go to now: 0 the old one, 1 the new one.
    conv: u32,
    detached: bool,
    /// The swap began: the old process's events are no longer the session's.
    cut: bool,
    /// A turn started whose prompt the shell has not sent yet.
    unsent: Option<(u64, String)>,
    /// The turns each conversation works on, with their text.
    running: BTreeMap<u64, (u32, String)>,
    /// The prompts that reached each conversation.
    reached: Vec<(u32, String)>,
    /// Turns started (with their text), ended, and the turn being answered now.
    started: Vec<(u64, String)>,
    ended: Vec<u64>,
    answering: Option<u64>,
    /// A Stop came before the reattach.
    stopped_early: bool,
    started_after_reattach: Vec<String>,
    broken: Option<String>,
}

impl SwapShell {
    fn new(gap: bool) -> SwapShell {
        let mut core = TurnCore::new();
        core.ready();
        SwapShell {
            core,
            gap,
            conv: 0,
            detached: false,
            cut: false,
            unsent: None,
            running: BTreeMap::new(),
            reached: Vec::new(),
            started: Vec::new(),
            ended: Vec::new(),
            answering: None,
            stopped_early: false,
            started_after_reattach: Vec::new(),
            broken: None,
        }
    }

    /// A shell whose turn "a" runs in the old conversation (its prompt sent there, or not yet when GAP).
    fn running_a(gap: bool) -> SwapShell {
        let mut s = SwapShell::new(gap);
        s.feed(send("a"));
        s
    }

    fn note(&mut self, what: String) {
        self.broken.get_or_insert(what);
    }

    fn feed(&mut self, ev: TurnEvent) -> Vec<TurnEffect> {
        let fx = self.core.step(ev);
        for e in &fx {
            match e {
                TurnEffect::StartTurn { turn, item } => {
                    if self.detached {
                        self.note(format!("{} started while detached", item.text));
                    }
                    if self.conv == 1 {
                        self.started_after_reattach.push(item.text.clone());
                    }
                    self.started.push((*turn, item.text.clone()));
                    if self.gap {
                        self.unsent = Some((*turn, item.text.clone()));
                    } else {
                        self.send_prompt(*turn, item.text.clone());
                    }
                }
                TurnEffect::PutBack { turn } => {
                    if self.unsent.as_ref().map(|u| u.0) != Some(*turn) {
                        self.note(format!("turn {turn} put back, but it was sent"));
                    }
                    self.unsent = None;
                    self.started.retain(|(t, _)| t != turn);
                }
                TurnEffect::EndTurn { turn, .. } => {
                    if self.answering != Some(*turn) {
                        self.note(format!(
                            "turn {turn} ended while {:?} was answered",
                            self.answering
                        ));
                    }
                    self.ended.push(*turn);
                }
                _ => {}
            }
        }
        fx
    }

    /// Turn T's prompt goes to the conversation attached now, when the core still says so.
    fn send_prompt(&mut self, t: u64, text: String) {
        let go = self.core.step(TurnEvent::Sending { turn: t });
        if go.contains(&TurnEffect::Prompt { turn: t }) {
            self.core.step(TurnEvent::Written { turn: t });
            self.running.insert(t, (self.conv, text.clone()));
            self.reached.push((self.conv, text));
        }
    }

    /// Conversation CONV's agent answers the turn it works on, if any.
    fn done(&mut self, conv: u32) {
        let Some((&t, _)) = self.running.iter().find(|(_, (c, _))| *c == conv) else {
            return;
        };
        self.running.remove(&t);
        // the old process's epoch no longer runs once the swap began: the row drops its answer before the core
        // (`life::Event::Proc`)
        if conv == 0 && self.cut {
            return;
        }
        self.answering = Some(t);
        self.feed(TurnEvent::PromptDone {
            turn: t,
            cancelled: conv == 0,
            jobs: false,
        });
        self.answering = None;
    }

    /// No broken step, and nothing ran twice or reached both conversations.
    fn settled(&self) -> Result<(), String> {
        if let Some(b) = &self.broken {
            return Err(b.clone());
        }
        let mut texts: Vec<&String> = self.reached.iter().map(|(_, t)| t).collect();
        texts.sort();
        let n = texts.len();
        texts.dedup();
        if texts.len() != n {
            return Err(format!(
                "a prompt reached the agent twice: {:?}",
                self.reached
            ));
        }
        Ok(())
    }
}

impl SwapShell {
    fn apply(&mut self, ev: SwapEv) {
        match ev {
            SwapEv::Send(t) => {
                self.feed(send(t));
            }
            SwapEv::Stop => {
                if self.conv == 0 {
                    self.stopped_early = true;
                }
                let fx = self.feed(TurnEvent::Stop);
                if fx.contains(&TurnEffect::NotRunning) {
                    self.note("a Stop ended the session".into());
                }
            }
            SwapEv::Sending => {
                if let Some((t, text)) = self.unsent.take() {
                    self.send_prompt(t, text);
                }
            }
            SwapEv::Detach => {
                self.detached = true;
                self.cut = true;
                self.feed(TurnEvent::Detach);
            }
            SwapEv::Reattach(told) => {
                self.detached = false;
                self.conv = 1;
                self.feed(TurnEvent::Reattach {
                    told: told.map(|t| Out::user(t.into())),
                });
            }
            SwapEv::OldDone => self.done(0),
            SwapEv::NewDone => self.done(1),
        }
    }
}

/// An order's own events, each one of [`SwapEv`].
trait AsSwap: skuld::Events {
    fn swap(self) -> SwapEv;
}

/// [`SwapShell`] driven by one order's events E.
struct Order<E>(SwapShell, std::marker::PhantomData<E>);

impl<E> Order<E> {
    fn of(s: SwapShell) -> Order<E> {
        Order(s, std::marker::PhantomData)
    }
}

impl<E: AsSwap> Core for Order<E> {
    type Event = E;

    fn step(&mut self, _b: &saman::Blocking, ev: E) -> Vec<E> {
        self.0.apply(ev.swap());
        Vec::new()
    }
}

#[derive(Clone, Debug)]
enum KeepEv {
    Send,
    Detach,
    Reattach,
    OldDone,
}
skuld::events!(KeepEv {
    Send,
    Detach,
    Reattach,
    OldDone
});

impl AsSwap for KeepEv {
    fn swap(self) -> SwapEv {
        match self {
            KeepEv::Send => SwapEv::Send("q"),
            KeepEv::Detach => SwapEv::Detach,
            KeepEv::Reattach => SwapEv::Reattach(None),
            KeepEv::OldDone => SwapEv::OldDone,
        }
    }
}

fn check_keep_queue(k: &Order<KeepEv>, _: &[KeepEv]) -> Result<(), String> {
    let s = &k.0;
    s.settled()?;
    // the queued prompt runs once, in the new conversation; the cut-off turn never ends a turn of the new one
    let q: Vec<&(u32, String)> = s.reached.iter().filter(|(_, t)| t == "q").collect();
    if q != [&(1, "q".to_string())] {
        return Err(format!("q reached {:?}", s.reached));
    }
    if !s.ended.is_empty() {
        return Err(format!(
            "turns {:?} ended, but only the old one was answered",
            s.ended
        ));
    }
    Ok(())
}

#[test]
fn every_order_detach_and_reattach_keep_the_queue() {
    saman::entry(|b| {
        let mut p = Partial::new();
        p.source("user", vec![KeepEv::Send]);
        let swap = p.source("swap", vec![KeepEv::Detach, KeepEv::Reattach]);
        // the old conversation answers its turn once told to cancel it
        let old = p.source("old", vec![KeepEv::OldDone]);
        p.before((swap, 0), (old, 0));
        let r = every_order(
            b,
            &p,
            Bound::default(),
            || Order::of(SwapShell::running_a(false)),
            check_keep_queue,
        );
        assert_eq!(r.mode, Mode::Exhaustive);
        assert!(r.orders >= 6, "{} orders", r.orders);
    })
    .unwrap();
}

#[derive(Clone, Debug)]
enum UnsentEv {
    Sending,
    Detach,
    Reattach,
}
skuld::events!(UnsentEv {
    Sending,
    Detach,
    Reattach
});

impl AsSwap for UnsentEv {
    fn swap(self) -> SwapEv {
        match self {
            UnsentEv::Sending => SwapEv::Sending,
            UnsentEv::Detach => SwapEv::Detach,
            UnsentEv::Reattach => SwapEv::Reattach(None),
        }
    }
}

fn check_unsent(o: &Order<UnsentEv>, _: &[UnsentEv]) -> Result<(), String> {
    let s = &o.0;
    s.settled()?;
    // "a" reached one conversation: the old one when its send came first (and its turn was cut off there), else
    // the new one, at the queue's front
    let a: Vec<u32> = s
        .reached
        .iter()
        .filter(|(_, t)| t == "a")
        .map(|(c, _)| *c)
        .collect();
    let waiting = s.core.queue().texts().contains(&"a".to_string()) || s.unsent.is_some();
    if a.len() + usize::from(waiting) != 1 {
        return Err(format!("a reached {a:?}, waiting {waiting}"));
    }
    if a == [1] && s.started_after_reattach.first().map(String::as_str) != Some("a") {
        return Err(format!("a ran after {:?}", s.started_after_reattach));
    }
    Ok(())
}

#[test]
fn every_order_an_unsent_item_survives_a_detach() {
    saman::entry(|b| {
        let mut p = Partial::new();
        p.source("shell", vec![UnsentEv::Sending, UnsentEv::Sending]);
        p.source("swap", vec![UnsentEv::Detach, UnsentEv::Reattach]);
        let r = every_order(
            b,
            &p,
            Bound::default(),
            || Order::of(SwapShell::running_a(true)),
            check_unsent,
        );
        assert_eq!(r.mode, Mode::Exhaustive);
        assert!(r.orders >= 6, "{} orders", r.orders);
    })
    .unwrap();
}

#[derive(Clone, Debug)]
enum StopEv2 {
    Stop,
    Detach,
    Reattach,
}
skuld::events!(StopEv2 {
    Stop,
    Detach,
    Reattach
});

impl AsSwap for StopEv2 {
    fn swap(self) -> SwapEv {
        match self {
            StopEv2::Stop => SwapEv::Stop,
            StopEv2::Detach => SwapEv::Detach,
            StopEv2::Reattach => SwapEv::Reattach(Some("told")),
        }
    }
}

fn check_stop_detached(o: &Order<StopEv2>, _: &[StopEv2]) -> Result<(), String> {
    let s = &o.0;
    s.settled()?;
    // a Stop before the new conversation is live starts nothing there, not even what it is told first
    if s.stopped_early && !s.started_after_reattach.is_empty() {
        return Err(format!(
            "stopped, yet {:?} started after the reattach",
            s.started_after_reattach
        ));
    }
    if s.stopped_early && s.core.queue().texts() != ["told", "q"] {
        return Err(format!("the queue holds {:?}", s.core.queue().texts()));
    }
    Ok(())
}

#[test]
fn every_order_a_stop_while_detached_starts_nothing() {
    saman::entry(|b| {
        let mut p = Partial::new();
        p.source("user", vec![StopEv2::Stop]);
        p.source("swap", vec![StopEv2::Detach, StopEv2::Reattach]);
        let r = every_order(
            b,
            &p,
            Bound::default(),
            || {
                let mut s = SwapShell::running_a(false);
                s.feed(send("q"));
                Order::of(s)
            },
            check_stop_detached,
        );
        assert_eq!(r.mode, Mode::Exhaustive);
        assert_eq!(r.orders, 3);
    })
    .unwrap();
}

#[derive(Clone, Debug)]
enum StaleEv {
    Detach,
    Reattach,
    OldDone,
    Send,
    NewDone,
}
skuld::events!(StaleEv {
    Detach,
    Reattach,
    OldDone,
    Send,
    NewDone
});

impl AsSwap for StaleEv {
    fn swap(self) -> SwapEv {
        match self {
            StaleEv::Detach => SwapEv::Detach,
            StaleEv::Reattach => SwapEv::Reattach(None),
            StaleEv::OldDone => SwapEv::OldDone,
            StaleEv::Send => SwapEv::Send("x"),
            StaleEv::NewDone => SwapEv::NewDone,
        }
    }
}

fn check_stale(o: &Order<StaleEv>, _: &[StaleEv]) -> Result<(), String> {
    let s = &o.0;
    s.settled()?;
    // only the new conversation's answer ends a turn: x's, once it answered
    let x_turn = s.started.iter().find(|(_, t)| t == "x").map(|(n, _)| *n);
    let answered =
        !s.running.values().any(|(_, t)| t == "x") && s.reached.iter().any(|(_, t)| t == "x");
    let want: Vec<u64> = x_turn.filter(|_| answered).into_iter().collect();
    if s.ended != want {
        return Err(format!("ended {:?}, want {want:?}", s.ended));
    }
    Ok(())
}

#[test]
fn every_order_a_stale_prompt_done_changes_nothing() {
    saman::entry(|b| {
        let mut p = Partial::new();
        let swap = p.source("swap", vec![StaleEv::Detach, StaleEv::Reattach]);
        let old = p.source("old", vec![StaleEv::OldDone]);
        let user = p.source("user", vec![StaleEv::Send]);
        let new = p.source("new", vec![StaleEv::NewDone]);
        p.before((swap, 0), (old, 0));
        // x is sent to the new conversation, which answers it
        p.before((swap, 1), (user, 0));
        p.before((user, 0), (new, 0));
        let r = every_order(
            b,
            &p,
            Bound::default(),
            || Order::of(SwapShell::running_a(false)),
            check_stale,
        );
        assert_eq!(r.mode, Mode::Exhaustive);
        assert!(r.orders >= 3, "{} orders", r.orders);
    })
    .unwrap();
}

#[test]
fn a_send_while_the_hub_ends_waits_in_the_queue() {
    let mut c = TurnCore::new();
    c.ready();
    c.step(TurnEvent::Kill {
        why: KillWhy::HubEnding,
    });
    let fx = c.step(send("a"));
    assert!(
        !fx.iter().any(|e| matches!(e, TurnEffect::StartTurn { .. })),
        "{fx:?}"
    );
    assert_eq!(c.queue().texts(), ["a"]);
}

/// Whether EFFECTS start a turn whose prompt is TEXT.
fn starts(fx: &[TurnEffect], text: &str) -> bool {
    fx.iter()
        .any(|e| matches!(e, TurnEffect::StartTurn { item, .. } if item.text == text))
}

/// Pure (D). Hypothesis 3 of the own-edit mirror row: a steer the hub queues while a turn runs is the prompt of the
/// turn that follows it (the agent is told when its turn ends).
#[test]
fn a_steer_queued_during_a_turn_runs_when_the_turn_ends() {
    let mut c = TurnCore::new();
    c.ready();
    c.step(send("a"));
    let fx = c.step(TurnEvent::QueueEdited(QueueEdit::SteerIn(Out::fixed(
        "notice",
        &[],
    ))));
    assert!(!starts(&fx, "notice"), "the turn runs: {fx:?}");
    let fx = c.step(TurnEvent::PromptDone {
        turn: 1,
        cancelled: false,
        jobs: true,
    });
    assert!(starts(&fx, "notice"), "{fx:?}");
}

/// How many times the clear steer waits in C's queue.
fn clear_steers(c: &TurnCore) -> usize {
    c.queue()
        .texts()
        .iter()
        .filter(|t| t.as_str() == super::CLEAR_STEER)
        .count()
}

/// Pure (D). Task 20: the session's context nears the clearing trigger: the agent is told once for each clear cycle. The
/// row that counts the cycles is `TurnCore::clears` (applied clears) with `TurnCore::steered`, the cycle already told.
#[test]
fn the_capture_steer_is_sent_once_per_clear_cycle() {
    let mut c = TurnCore::new();
    c.ready();
    c.step(send("a"));
    c.step(TurnEvent::ContextInput {
        tokens: 50_000,
        trigger: 60_000,
    });
    assert_eq!(clear_steers(&c), 1, "80 % of the trigger tells the agent");
    c.step(TurnEvent::ContextInput {
        tokens: 55_000,
        trigger: 60_000,
    });
    assert_eq!(clear_steers(&c), 1, "the same cycle is told once");
    c.step(TurnEvent::Cleared);
    c.step(TurnEvent::ContextInput {
        tokens: 50_000,
        trigger: 60_000,
    });
    assert_eq!(clear_steers(&c), 2, "a new cycle is told again");
}

/// Pure (D). Task 20: below 80 % of the trigger, and with clearing off, nothing is said.
#[test]
fn no_capture_steer_below_eighty_percent_or_with_clearing_off() {
    let mut c = TurnCore::new();
    c.ready();
    c.step(send("a"));
    c.step(TurnEvent::ContextInput {
        tokens: 47_000,
        trigger: 60_000,
    });
    c.step(TurnEvent::ContextInput {
        tokens: 90_000,
        trigger: 0,
    });
    assert_eq!(clear_steers(&c), 0);
}

/// Pure (D). Hypothesis 3, the late case: a steer the hub queues when no turn runs (the after-edit hook task ends after
/// the turn did) reaches the agent too; a queue that waits on an idle, unheld session is a stall.
#[test]
fn a_steer_queued_while_idle_is_not_left_waiting() {
    let mut c = TurnCore::new();
    c.ready();
    let fx = c.step(TurnEvent::QueueEdited(QueueEdit::SteerIn(Out::fixed(
        "notice",
        &[],
    ))));
    assert!(
        starts(&fx, "notice"),
        "idle and not held, but {:?} waits: {fx:?}",
        c.queue().texts()
    );
}
