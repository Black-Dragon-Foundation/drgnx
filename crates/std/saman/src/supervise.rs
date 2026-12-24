//! Supervised children (docs/develop/standards/concurrency.md, "Supervision"): the rules of a child process that the
//! hub keeps, after OTP's: each child has a [`Policy`], and the supervisor has a restart intensity of [`INTENSITY`]
//! restarts in [`WINDOW`]. Past it the child stays down, with one WARN and one notice.
//!
//! This module holds no process code: the caller starts and ends the process (through `draugr`) and tells the child's
//! state what happened. The state ([`ChildState`]) has one writer, [`transition`], a pure function of the state, the
//! event, the policy, the restart times and the time. [`Supervised`] owns one child's state, its [`Beat`] and its
//! restart times, and carries out the effects.
//!
//! - **A crash** is an end that is not [`How::OnPurpose`]. It counts toward the intensity, and the child waits a short,
//!   bounded backoff before it starts again.
//! - **A normal end** (the embedding engine that stops after its idle time) is no crash: a [`Restart::Transient`] child
//!   is then `Down { Stopped }`, does not count, and starts again when the owner asks for it ([`Event::Started`]).
//! - **A start** is what the child's policy says ([`Start`]): a child with no hello is `Running` when its owner starts
//!   it; a child with a hello only when the owner has the hello and the process id ([`Supervised::hello`]).
//! - **A refusal** ([`Event::Refused`]) is a child that must not start again, with a reason that its owner types.
//! - **A start on demand** is how the existing children work (the owner starts the process at the next request): their
//!   owners use [`Supervised::started`] and [`Supervised::ended`] and ignore the backoff, because each has an inner
//!   one. A child that runs all the time ([`Supervised::run`]) is started again by the loop.
//! - **Restart story:** nothing is persisted. At the hub's start every child is `Starting`.

use crate::beat::{Beat, Health};
use std::convert::Infallible;
use std::fmt::Display;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use stund::Instant;

/// The restarts a supervisor allows inside [`WINDOW`]: the next crash puts the child down.
pub const INTENSITY: u32 = 3;
/// The time in which [`INTENSITY`] counts.
pub const WINDOW: Duration = Duration::from_secs(60);
/// The handled end in a row, with no progress between, that puts a child down, when its policy gives no other number.
pub const HANDLED_IN_A_ROW: u8 = 3;
/// The wait before the first restart; it doubles with each restart in the window.
pub const BACKOFF_STEP: Duration = Duration::from_secs(1);
/// The longest wait before a restart.
pub const BACKOFF_MAX: Duration = Duration::from_secs(8);

/// What the supervisor does for one child: what an end means, and when the child counts as running.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Policy {
    pub restart: Restart,
    pub start: Start,
    /// The handled end ([`Event::Handled`]) in a row, with no [`Event::Progress`] between, that puts the child down. No
    /// clock: ends that are far apart count too.
    pub handled_in_a_row: u8,
}

impl Policy {
    /// A child with no hello: it runs when its owner starts it.
    pub const fn on_spawn(restart: Restart) -> Policy {
        Policy {
            restart,
            start: Start::OnSpawn,
            handled_in_a_row: HANDLED_IN_A_ROW,
        }
    }

    /// A child that says hello: it runs at the hello, and its owner ends it when none comes in WITHIN.
    pub const fn on_hello(restart: Restart, within: Duration) -> Policy {
        Policy {
            restart,
            start: Start::Hello { within },
            handled_in_a_row: HANDLED_IN_A_ROW,
        }
    }
}

/// When a child counts as running.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    /// At the start by its owner.
    OnSpawn,
    /// At its hello. The deadline is a one-shot timer of the owner: a child that hangs before its hello sends no event.
    Hello { within: Duration },
}

/// How a child's process ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum How {
    /// It ended on purpose.
    OnPurpose,
    /// It crashed, and the owner knows no more.
    Died,
    /// It exited with this code.
    Exit(i32),
    /// This signal ended it.
    Signal(i32),
    /// Its link to the hub ended.
    LinkLost,
    /// No hello came in the time its policy gives.
    NoHello,
    /// Its process did not start.
    StartFailed(std::io::ErrorKind),
}

/// What an end means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Restart {
    /// Started again after every end, a normal one too.
    Permanent,
    /// Started again only after a crash; a normal end leaves it down until the owner starts it.
    Transient,
    /// Never started again by the supervisor.
    Temporary,
}

/// Why a child is down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownReason<R = Infallible> {
    /// It crashed again after [`INTENSITY`] restarts in `within`, the last time as `how`: it stays down until the hub
    /// restarts.
    Intensity {
        restarts: u32,
        within: Duration,
        how: How,
    },
    /// It ended on purpose (a normal end of a transient child, or a [`Event::Stop`]).
    Stopped,
    /// A temporary child ended.
    Temporary,
    /// Its owner handled `ends` ends in a row with no progress between, the last one as `how`: it stays down until the
    /// hub restarts.
    Handled { ends: u32, how: How },
    /// Its owner refused it: it stays down until the hub restarts.
    Refused(R),
}

/// One child's state: the supervisor's only record of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChildState<R = Infallible> {
    /// Not started yet (every child at the hub's start), or being started again.
    Starting,
    /// Its process runs. `pid` is `None` when the owner did not report a process id; it does not say that there is no
    /// process.
    Running { pid: Option<u32> },
    /// It crashed as `how`: it starts again at `until`; `restarts` counts the restarts in the window, this one included.
    Backoff {
        until: Instant,
        restarts: u32,
        how: How,
    },
    /// It does not run, and why.
    Down { reason: DownReason<R> },
}

/// What happens to a child: the only inputs of [`transition`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event<R = Infallible> {
    /// Its process started (a child with a hello: it said hello), with its process id when the owner reports one.
    Started { pid: Option<u32> },
    /// Its process ended.
    Ended { how: How },
    /// Its process ended, and its owner removed the cause: the end does not count for [`INTENSITY`].
    Handled { how: How },
    /// It did useful work since its last start: the handled ends count from 0 again.
    Progress,
    /// The backoff is over (the loop asks at the end of the wait).
    BackoffOver,
    /// The hub ends the child for good.
    Stop,
    /// The user asks for it: it starts now, from any state, and its ends count from 0.
    Revive,
    /// The owner does not let this child run, and why.
    Refused(R),
}

/// What a transition asks of its caller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Start the process now.
    Start,
    /// Log one WARN.
    Warn(String),
    /// Tell the user once.
    Notice(String),
}

/// What the supervisor remembers of one child's ends: the restarts inside [`WINDOW`], and the handled ends in a row.
#[derive(Clone, Debug, Default)]
pub struct Restarts {
    /// The time of each restart, and whether its end was handled.
    times: Vec<(Instant, bool)>,
    /// The handled ends since the last [`Event::Progress`].
    handled: u32,
}

impl Restarts {
    pub fn new() -> Restarts {
        Restarts::default()
    }

    /// The restarts inside the window that ends at NOW; older ones are forgotten.
    pub fn within(&mut self, now: Instant) -> u32 {
        self.times
            .retain(|(t, _)| now.saturating_duration_since(*t) < WINDOW);
        self.times.len() as u32
    }

    /// The restarts inside the window that count for [`INTENSITY`]: those after an end that was not handled.
    fn counted(&self) -> u32 {
        self.times.iter().filter(|(_, handled)| !handled).count() as u32
    }

    /// A restart at NOW, after an end that was HANDLED or not.
    fn push(&mut self, now: Instant, handled: bool) {
        self.times.push((now, handled));
    }
}

/// The one writer of a child's state: EVENT at NOW moves STATE, and the effects the caller carries out come back.
///
/// - `Started` makes a child that is not down for good `Running`; a child that is down on purpose may be started again.
///   A child with a hello needs its process id: a `Started` without one changes nothing.
/// - `Refused` is `Down { Refused }` from every state but the other final one.
/// - `Ended` is a crash (counted in HISTORY, then `Backoff`, or `Down { Intensity }` past [`INTENSITY`] restarts in
///   [`WINDOW`]) unless the policy says otherwise: a normal end of a transient child is `Down { Stopped }`; a temporary
///   child is `Down { Temporary }`.
/// - `Handled` is such a crash that does not count for [`INTENSITY`]; it waits its backoff as each other one. The
///   `handled_in_a_row`th of them with no `Progress` between is `Down { Handled }`, however far apart they are.
/// - `Progress` starts that count again and leaves the state.
/// - `BackoffOver` at or after `until` is `Starting` with [`Effect::Start`]; it does nothing before.
/// - `Stop` is `Down` from every state; a child that is down for crashes keeps that reason.
///
/// Plain: nothing here waits, reads or writes.
pub fn transition<R: Copy>(
    s: &ChildState<R>,
    e: Event<R>,
    policy: Policy,
    history: &mut Restarts,
    now: Instant,
) -> (ChildState<R>, Vec<Effect>) {
    use ChildState::{Backoff, Down, Running, Starting};
    let same = (*s, Vec::new());
    // a child that is down for its crashes stays down: nothing restarts it before the hub does, or its user
    if !matches!(e, Event::Revive)
        && matches!(
            s,
            Down {
                reason: DownReason::Intensity { .. }
                    | DownReason::Refused(_)
                    | DownReason::Handled { .. }
            }
        )
    {
        return same;
    }
    match e {
        Event::Revive => {
            *history = Restarts::new();
            (Starting, vec![Effect::Start])
        }
        Event::Started { pid } if policy.start != Start::OnSpawn && pid.is_none() => same,
        Event::Started { pid } => (Running { pid }, Vec::new()),
        Event::Refused(why) => (
            Down {
                reason: DownReason::Refused(why),
            },
            Vec::new(),
        ),
        Event::Stop => match s {
            Down { .. } => same,
            _ => (
                Down {
                    reason: DownReason::Stopped,
                },
                Vec::new(),
            ),
        },
        Event::BackoffOver => match s {
            Backoff { until, .. } if now >= *until => (Starting, vec![Effect::Start]),
            _ => same,
        },
        // an end of a process that does not run: nothing to count
        Event::Ended { .. } | Event::Handled { .. }
            if matches!(s, Backoff { .. } | Down { .. }) =>
        {
            same
        }
        Event::Progress => {
            history.handled = 0;
            same
        }
        Event::Ended { how } | Event::Handled { how } => match policy.restart {
            Restart::Temporary => (
                Down {
                    reason: DownReason::Temporary,
                },
                Vec::new(),
            ),
            Restart::Transient if how == How::OnPurpose => (
                Down {
                    reason: DownReason::Stopped,
                },
                Vec::new(),
            ),
            Restart::Permanent | Restart::Transient => {
                let restarts = history.within(now) + 1;
                let handled = matches!(e, Event::Handled { .. });
                if handled {
                    history.handled += 1;
                    let ends = history.handled;
                    if ends >= u32::from(policy.handled_in_a_row) {
                        let why = format!(
                            "ended {ends} times in a row with no progress: it stays down until the hub restarts"
                        );
                        return down_for_crashes(DownReason::Handled { ends, how }, why);
                    }
                } else if history.counted() >= INTENSITY {
                    let why = format!(
                        "crashed again after {INTENSITY} restarts within {} s: it stays down until the hub restarts",
                        WINDOW.as_secs()
                    );
                    let reason = DownReason::Intensity {
                        restarts: INTENSITY,
                        within: WINDOW,
                        how,
                    };
                    return down_for_crashes(reason, why);
                }
                history.push(now, handled);
                // the doubling stops at the longest wait, so a long run of handled ends cannot overflow it
                let wait = BACKOFF_STEP
                    .saturating_mul(1 << (restarts - 1).min(16))
                    .min(BACKOFF_MAX);
                (
                    Backoff {
                        until: now + wait,
                        restarts,
                        how,
                    },
                    Vec::new(),
                )
            }
        },
    }
}

/// `Down` for the child's crashes, with its one WARN and one notice.
fn down_for_crashes<R>(reason: DownReason<R>, why: String) -> (ChildState<R>, Vec<Effect>) {
    (
        ChildState::Down { reason },
        vec![Effect::Warn(why.clone()), Effect::Notice(why)],
    )
}

/// What the owner of a supervised child's start loop gets from one run of the child.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ended {
    /// It ended on purpose.
    pub normal: bool,
    /// The loop ends too: nothing is left to run the child for (the queue is gone).
    pub stop: bool,
}

/// Where a down child's notice goes: the hub's, set once at its start.
pub type NoticeSink = Arc<dyn Fn(&str, &str) + Send + Sync>;

fn sink() -> &'static Mutex<Option<NoticeSink>> {
    static SINK: std::sync::OnceLock<Mutex<Option<NoticeSink>>> = std::sync::OnceLock::new();
    SINK.get_or_init(|| Mutex::new(None))
}

/// The sink for the notices of down children: called with the child's name and the text. A second call replaces the
/// first.
pub fn set_notice_sink(f: NoticeSink) {
    *crate::lock(sink()) = Some(f);
}

const LABELS: &[&str] = &["starting", "running", "backoff", "down"];

/// One supervised child: its state, its restart times, its policy and its [`Beat`].
pub struct Supervised<R = Infallible> {
    name: &'static str,
    policy: Policy,
    state: ChildState<R>,
    history: Restarts,
    beat: Arc<Beat>,
}

impl Supervised {
    /// The child NAME, `Starting`, with a non-critical beat named NAME. Its owner refuses no start.
    pub fn new(name: &'static str, policy: Policy) -> Supervised {
        Supervised::refusable(name, policy)
    }
}

impl<R: Copy + Display> Supervised<R> {
    /// [`Supervised::new`] for a child whose owner may refuse it, with a reason of type `R`.
    pub fn refusable(name: &'static str, policy: Policy) -> Supervised<R> {
        Supervised {
            name,
            policy,
            state: ChildState::Starting,
            history: Restarts::new(),
            beat: Beat::new(name, LABELS, Duration::from_secs(120), Health::Service),
        }
    }

    /// The child's state now.
    pub fn state(&self) -> ChildState<R> {
        self.state
    }

    /// The child's beat.
    pub fn beat(&self) -> &Arc<Beat> {
        &self.beat
    }

    /// EVENT now: the state moves, the beat follows, a WARN is logged and a notice is sent when the child went down for
    /// its crashes. Every effect comes back (the caller starts the process on [`Effect::Start`]).
    pub fn handle(&mut self, e: Event<R>) -> Vec<Effect> {
        let (next, effects) = transition(
            &self.state,
            e,
            self.policy,
            &mut self.history,
            Instant::now(),
        );
        self.state = next;
        let label = match next {
            ChildState::Starting => 0,
            ChildState::Running { .. } => 1,
            ChildState::Backoff { .. } => 2,
            ChildState::Down { .. } => 3,
        };
        self.beat.busy(label);
        // a child that runs, or is down, is waited on, not worked on: the owner makes no progress by design, and an old
        // beat there is no stall (the label stays)
        if matches!(next, ChildState::Running { .. } | ChildState::Down { .. }) {
            self.beat.idle();
        }
        for effect in &effects {
            match effect {
                Effect::Warn(text) => tracing::warn!(child = self.name, "{text}"),
                Effect::Notice(text) => {
                    if let Some(sink) = crate::lock(sink()).clone() {
                        sink(self.name, text);
                    }
                }
                Effect::Start => {}
            }
        }
        effects
    }

    /// The process of a child with no hello started; its owner reports no process id.
    pub fn started(&mut self) -> ChildState<R> {
        self.handle(Event::Started { pid: None });
        self.state
    }

    /// The child said hello from the process PID: the one way a child with a hello runs.
    pub fn hello(&mut self, pid: u32) -> ChildState<R> {
        self.handle(Event::Started { pid: Some(pid) });
        self.state
    }

    /// How long the owner waits for the child's hello; none for a child that has no hello.
    pub fn hello_within(&self) -> Option<Duration> {
        match self.policy.start {
            Start::OnSpawn => None,
            Start::Hello { within } => Some(within),
        }
    }

    /// The process ended: NORMAL when on purpose. The state after.
    pub fn ended(&mut self, normal: bool) -> ChildState<R> {
        self.ended_as(if normal { How::OnPurpose } else { How::Died })
    }

    /// The process ended as HOW. The state after.
    pub fn ended_as(&mut self, how: How) -> ChildState<R> {
        self.handle(Event::Ended { how });
        self.state
    }

    /// The process ended as HOW, and its owner removed the cause. The state after.
    pub fn handled_end(&mut self, how: How) -> ChildState<R> {
        self.handle(Event::Handled { how });
        self.state
    }

    /// The child did useful work since its last start.
    pub fn progress(&mut self) {
        self.handle(Event::Progress);
    }

    /// The child may not run, and why: it stays down until the hub restarts.
    pub fn refuse(&mut self, why: R) -> ChildState<R> {
        self.handle(Event::Refused(why));
        self.state
    }

    /// The hub ends the child for good.
    pub fn stop(&mut self) {
        self.handle(Event::Stop);
    }

    /// Why the child may not start now, when it is down for good.
    pub fn refusal(&self) -> Option<String> {
        match self.state {
            ChildState::Down {
                reason: DownReason::Refused(why),
            } => Some(format!("{} is down: {why}", self.name)),
            ChildState::Down {
                reason:
                    DownReason::Intensity {
                        restarts, within, ..
                    },
            } => Some(format!(
                "{} is down: it crashed again after {restarts} restarts within {} s, and stays down until the hub restarts",
                self.name,
                within.as_secs()
            )),
            ChildState::Down {
                reason: DownReason::Handled { ends, .. },
            } => Some(format!(
                "{} is down: it ended {ends} times in a row with no progress, and stays down until the hub restarts",
                self.name
            )),
            _ => None,
        }
    }

    /// Runs a child with no hello until it is down or [`Ended::stop`]: START runs one process to its end. After a crash
    /// the loop waits the backoff on `stund`'s clock and calls START again.
    pub async fn run<S, F>(mut self, mut start: S)
    where
        S: FnMut() -> F,
        F: Future<Output = villa::Result<Ended>>,
    {
        loop {
            self.started();
            let ended = match start().await {
                Ok(ended) => ended,
                Err(e) => {
                    tracing::warn!(child = self.name, "its start failed: {}", e.message());
                    Ended {
                        normal: false,
                        stop: false,
                    }
                }
            };
            if ended.stop {
                self.stop();
                return;
            }
            self.ended(ended.normal);
            // the wait of a crash; the clock may stop a hair short of `until`, so the state decides each turn
            while let ChildState::Backoff { until, .. } = self.state {
                stund::sleep(until.saturating_duration_since(Instant::now())).await;
                self.handle(Event::BackoffOver);
            }
            if matches!(self.state, ChildState::Down { .. }) {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: u64) -> Instant {
        Instant::ORIGIN + Duration::from_secs(secs)
    }

    /// The state after EVENT, with its effects.
    fn step(
        s: ChildState,
        e: Event,
        p: Policy,
        h: &mut Restarts,
        secs: u64,
    ) -> (ChildState, Vec<Effect>) {
        transition(&s, e, p, h, at(secs))
    }

    fn is_down<R>(s: &ChildState<R>) -> bool {
        matches!(s, ChildState::Down { .. })
    }

    /// [`step`] for a child whose owner may refuse it.
    fn step_of(
        s: ChildState<u8>,
        e: Event<u8>,
        p: Policy,
        h: &mut Restarts,
        secs: u64,
    ) -> (ChildState<u8>, Vec<Effect>) {
        transition(&s, e, p, h, at(secs))
    }

    // the spec's drill: a child that crashes five times in 60 s is down after three restarts, with one WARN and one notice
    #[test]
    fn a_child_that_crashes_five_times_in_60_s_is_down_after_three() {
        let mut h = Restarts::new();
        let mut s = ChildState::Running { pid: None };
        let (mut warns, mut notices) = (0, 0);
        let mut starts_after_down = 0;
        for crash in 1..=5u64 {
            let (next, effects) = step(
                s,
                Event::Ended { how: How::Died },
                Policy::on_spawn(Restart::Permanent),
                &mut h,
                crash,
            );
            for e in &effects {
                match e {
                    Effect::Warn(_) => warns += 1,
                    Effect::Notice(_) => notices += 1,
                    Effect::Start => {}
                }
            }
            if is_down(&s) && !effects.is_empty() {
                starts_after_down += 1;
            }
            s = next;
            match crash {
                1..=3 => {
                    // each of the first three crashes waits its backoff, then starts again
                    let ChildState::Backoff {
                        until, restarts, ..
                    } = s
                    else {
                        panic!("crash {crash}: {s:?}");
                    };
                    assert_eq!(restarts as u64, crash, "restarts in the window");
                    let (started, fx) = step(
                        s,
                        Event::BackoffOver,
                        Policy::on_spawn(Restart::Permanent),
                        &mut h,
                        crash + until.saturating_duration_since(at(crash)).as_secs(),
                    );
                    assert_eq!((started, fx), (ChildState::Starting, vec![Effect::Start]));
                    s = step(
                        started,
                        Event::Started { pid: None },
                        Policy::on_spawn(Restart::Permanent),
                        &mut h,
                        crash,
                    )
                    .0;
                    assert_eq!(s, ChildState::Running { pid: None });
                }
                _ => assert_eq!(
                    s,
                    ChildState::Down {
                        reason: DownReason::Intensity {
                            restarts: INTENSITY,
                            within: WINDOW,
                            how: How::Died,
                        }
                    },
                    "crash {crash}"
                ),
            }
        }
        assert_eq!((warns, notices), (1, 1), "one WARN and one notice, once");
        assert_eq!(starts_after_down, 0, "a down child does nothing more");
    }

    // an end on purpose (the engine's idle stop) is no crash: it does not restart and does not count
    #[test]
    fn an_idle_stop_is_not_a_crash() {
        let mut h = Restarts::new();
        let mut s = ChildState::Running { pid: None };
        for round in 0..6u64 {
            let (next, effects) = step(
                s,
                Event::Ended {
                    how: How::OnPurpose,
                },
                Policy::on_spawn(Restart::Transient),
                &mut h,
                round,
            );
            assert_eq!(
                next,
                ChildState::Down {
                    reason: DownReason::Stopped
                },
                "round {round}"
            );
            assert!(effects.is_empty(), "no restart, no WARN: {effects:?}");
            // the owner starts it again at its next request
            s = step(
                next,
                Event::Started { pid: None },
                Policy::on_spawn(Restart::Transient),
                &mut h,
                round,
            )
            .0;
            assert_eq!(s, ChildState::Running { pid: None }, "round {round}");
        }
        assert_eq!(h.within(at(6)), 0, "none of the stops counted");
        // after six stops in six seconds one crash is a restart, not the end
        let (next, _) = step(
            s,
            Event::Ended { how: How::Died },
            Policy::on_spawn(Restart::Transient),
            &mut h,
            7,
        );
        assert!(
            matches!(next, ChildState::Backoff { restarts: 1, .. }),
            "{next:?}"
        );
    }

    // a crash that is older than the window no longer counts
    #[test]
    fn a_crash_older_than_the_window_does_not_count() {
        let mut h = Restarts::new();
        let mut s = ChildState::Running { pid: None };
        for crash in 0..6u64 {
            let t = crash * 20;
            let (next, effects) = step(
                s,
                Event::Ended { how: How::Died },
                Policy::on_spawn(Restart::Permanent),
                &mut h,
                t,
            );
            assert!(
                matches!(next, ChildState::Backoff { .. }),
                "crash at {t} s: {next:?}"
            );
            assert!(effects.is_empty(), "{effects:?}");
            s = ChildState::Running { pid: None };
        }
    }

    // the policies: permanent restarts after a normal end too; temporary never restarts
    #[test]
    fn the_policy_decides_what_an_end_means() {
        let mut h = Restarts::new();
        let (s, _) = step(
            ChildState::Running { pid: None },
            Event::Ended {
                how: How::OnPurpose,
            },
            Policy::on_spawn(Restart::Permanent),
            &mut h,
            0,
        );
        assert!(
            matches!(s, ChildState::Backoff { restarts: 1, .. }),
            "{s:?}"
        );
        let (s, fx) = step(
            ChildState::Running { pid: None },
            Event::Ended { how: How::Died },
            Policy::on_spawn(Restart::Temporary),
            &mut Restarts::new(),
            0,
        );
        assert_eq!(
            s,
            ChildState::Down {
                reason: DownReason::Temporary
            }
        );
        assert!(fx.is_empty());
    }

    // the backoff: nothing before `until`, one start at it, none the second time
    #[test]
    fn the_backoff_ends_with_one_start() {
        let mut h = Restarts::new();
        let (s, _) = step(
            ChildState::Running { pid: None },
            Event::Ended { how: How::Died },
            Policy::on_spawn(Restart::Permanent),
            &mut h,
            10,
        );
        let ChildState::Backoff { until, .. } = s else {
            panic!("{s:?}");
        };
        assert_eq!(until, at(10) + BACKOFF_STEP);
        let (early, fx) = step(
            s,
            Event::BackoffOver,
            Policy::on_spawn(Restart::Permanent),
            &mut h,
            10,
        );
        assert_eq!((early, fx), (s, vec![]), "not before the wait is over");
        let (go, fx) = step(
            s,
            Event::BackoffOver,
            Policy::on_spawn(Restart::Permanent),
            &mut h,
            11,
        );
        assert_eq!((go, fx), (ChildState::Starting, vec![Effect::Start]));
        let (again, fx) = step(
            go,
            Event::BackoffOver,
            Policy::on_spawn(Restart::Permanent),
            &mut h,
            11,
        );
        assert_eq!(
            (again, fx),
            (ChildState::Starting, vec![]),
            "a second ask starts nothing"
        );
    }

    // a refused child stays down with the reason its owner gave: no start, no end and no wait moves it
    #[test]
    fn a_refused_child_stays_down_with_its_reason() {
        let policy = Policy::on_spawn(Restart::Permanent);
        let mut h = Restarts::new();
        for from in [
            ChildState::<&str>::Starting,
            ChildState::Running { pid: Some(3) },
            ChildState::Backoff {
                until: at(1),
                restarts: 1,
                how: How::Died,
            },
        ] {
            let (down, _) = transition(
                &from,
                Event::Refused("another build"),
                policy,
                &mut h,
                at(0),
            );
            let refused = ChildState::Down {
                reason: DownReason::Refused("another build"),
            };
            assert_eq!(down, refused, "from {from:?}");
            for e in [
                Event::Started { pid: Some(4) },
                Event::Ended { how: How::Died },
                Event::BackoffOver,
                Event::Stop,
            ] {
                let (next, fx) = transition(&down, e, policy, &mut h, at(100));
                assert_eq!((next, fx), (refused, vec![]), "{e:?}");
            }
        }
        let mut c = Supervised::<&str>::refusable("t-sup-refused", policy);
        c.refuse("another build");
        assert_eq!(
            c.refusal().as_deref(),
            Some("t-sup-refused is down: another build")
        );
    }

    // the state says how the child ended, in the wait and when it is down for good
    #[test]
    fn the_last_end_is_kept_in_the_wait_and_when_down() {
        let policy = Policy::on_spawn(Restart::Permanent);
        let mut h = Restarts::new();
        let mut s: ChildState = ChildState::Running { pid: Some(3) };
        for (i, how) in [How::Exit(2), How::Signal(9), How::LinkLost]
            .into_iter()
            .enumerate()
        {
            s = step(s, Event::Ended { how }, policy, &mut h, i as u64).0;
            let ChildState::Backoff { how: kept, .. } = s else {
                panic!("{s:?}");
            };
            assert_eq!(kept, how);
            s = ChildState::Running { pid: Some(3) };
        }
        s = step(s, Event::Ended { how: How::NoHello }, policy, &mut h, 3).0;
        assert_eq!(
            s,
            ChildState::Down {
                reason: DownReason::Intensity {
                    restarts: INTENSITY,
                    within: WINDOW,
                    how: How::NoHello,
                }
            }
        );
    }

    // a child with a hello runs only at its hello, with the process id: a start of its owner alone leaves it starting
    #[test]
    fn a_child_with_a_hello_runs_only_with_its_process_id() {
        let within = Duration::from_secs(30);
        let mut c = Supervised::new("t-sup-hello", Policy::on_hello(Restart::Permanent, within));
        assert_eq!(c.hello_within(), Some(within));
        assert_eq!(
            c.started(),
            ChildState::Starting,
            "a start with no process id"
        );
        assert_eq!(c.hello(41), ChildState::Running { pid: Some(41) });
        let mut plain = Supervised::new("t-sup-plain", Policy::on_spawn(Restart::Permanent));
        assert_eq!(plain.hello_within(), None);
        assert_eq!(plain.started(), ChildState::Running { pid: None });
    }

    /// One crash of a running child at NOW: handled or ordinary.
    fn crash(
        s: ChildState,
        handled: bool,
        policy: Policy,
        h: &mut Restarts,
        now: u64,
    ) -> ChildState {
        let how = How::Died;
        let e = if handled {
            Event::Handled { how }
        } else {
            Event::Ended { how }
        };
        step(s, e, policy, h, now).0
    }

    // the third handled end in a row puts the child down, however far apart the ends are; progress starts the count again
    #[test]
    fn handled_ends_in_a_row_put_a_child_down_without_a_clock() {
        let policy = Policy::on_spawn(Restart::Permanent);
        let running = ChildState::Running { pid: Some(3) };
        let mut h = Restarts::new();
        for n in 0..2 {
            let s = crash(running, true, policy, &mut h, n * 1000);
            assert!(matches!(s, ChildState::Backoff { .. }), "end {n}: {s:?}");
        }
        assert_eq!(
            step(running, Event::Progress, policy, &mut h, 2000).0,
            running
        );
        for n in 3..5 {
            let s = crash(running, true, policy, &mut h, n * 1000);
            assert!(matches!(s, ChildState::Backoff { .. }), "end {n}: {s:?}");
        }
        assert_eq!(
            crash(running, true, policy, &mut h, 5000),
            ChildState::Down {
                reason: DownReason::Handled {
                    ends: 3,
                    how: How::Died
                }
            }
        );
    }

    // the user starts a child again from any state, a down one too, and its ends count from 0
    #[test]
    fn a_revived_child_starts_now_and_counts_from_zero() {
        let policy = Policy::on_spawn(Restart::Permanent);
        let running = ChildState::Running { pid: Some(3) };
        let mut h = Restarts::new();
        let mut s = running;
        for n in 0..=u64::from(INTENSITY) {
            s = crash(running, false, policy, &mut h, n);
        }
        assert!(is_down(&s), "{s:?}");
        let (s, effects) = step(s, Event::Revive, policy, &mut h, 10);
        assert_eq!((s, effects), (ChildState::Starting, vec![Effect::Start]));
        for n in 0..u64::from(INTENSITY) {
            let s = crash(running, false, policy, &mut h, 11 + n);
            assert!(matches!(s, ChildState::Backoff { .. }), "end {n}: {s:?}");
        }
    }

    // a handled end is not one of the ends that the intensity counts, and it waits its backoff as each other end does
    #[test]
    fn a_handled_end_does_not_count_for_the_intensity() {
        let policy = Policy::on_spawn(Restart::Permanent);
        let running = ChildState::Running { pid: Some(3) };
        let mut h = Restarts::new();
        for (n, handled) in [true, true, false, false, false].into_iter().enumerate() {
            let s = crash(running, handled, policy, &mut h, 0);
            let ChildState::Backoff {
                until, restarts, ..
            } = s
            else {
                panic!("end {n}: {s:?}");
            };
            assert_eq!(restarts as usize, n + 1, "the restarts of the window");
            let want = BACKOFF_STEP.saturating_mul(1 << n).min(BACKOFF_MAX);
            assert_eq!(until, at(0) + want, "end {n}");
        }
        let s = crash(running, false, policy, &mut h, 0);
        assert!(
            matches!(
                s,
                ChildState::Down {
                    reason: DownReason::Intensity { .. }
                }
            ),
            "{s:?}"
        );
    }

    // with a finite number of progress inputs the handled ends are bounded, and every state comes to `Running` or `Down`
    #[test]
    fn handled_ends_are_bounded_by_the_progress_inputs() {
        for seed in 1..=400u64 {
            let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            let limit = 1 + rng.below(4) as u8;
            let policy = Policy {
                handled_in_a_row: limit,
                ..Policy::on_spawn(Restart::Permanent)
            };
            let mut h = Restarts::new();
            let mut s = ChildState::Running { pid: Some(3) };
            let (mut now, mut progress, mut handled) = (0, rng.below(4), 0);
            let most = (progress + 1) * u64::from(limit);
            for i in 0..80 {
                // some ends are far apart, so no window holds them together
                now += rng.below(200);
                if progress > 0 && rng.below(6) == 0 {
                    progress -= 1;
                    s = step(s, Event::Progress, policy, &mut h, now).0;
                }
                let kind = rng.below(4) != 0;
                let was = s;
                s = crash(s, kind, policy, &mut h, now);
                handled += u64::from(kind && was != s);
                assert!(
                    handled <= most,
                    "seed {seed} step {i}: {handled} handled ends, {s:?}"
                );
                if let ChildState::Backoff { until, .. } = s {
                    now = now.max(until.saturating_duration_since(at(0)).as_secs());
                    s = step(s, Event::BackoffOver, policy, &mut h, now).0;
                    s = step(s, Event::Started { pid: Some(3) }, policy, &mut h, now).0;
                }
                assert!(
                    matches!(s, ChildState::Running { .. } | ChildState::Down { .. }),
                    "seed {seed} step {i}: {s:?}"
                );
            }
        }
    }

    /// A small deterministic generator for the property test (no dependency for it: the lock stays as it is).
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    // the four rules of drgnx/AGENTS.md "State", over random event sequences
    #[test]
    fn child_state_holds_the_four_rules() {
        for seed in 1..=400u64 {
            let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            let restart =
                [Restart::Permanent, Restart::Transient, Restart::Temporary][rng.below(3) as usize];
            let policy = match rng.below(2) {
                0 => Policy::on_spawn(restart),
                _ => Policy::on_hello(restart, Duration::from_secs(30)),
            };
            let mut h = Restarts::new();
            let (mut s, mut now) = (ChildState::<u8>::Starting, 0u64);
            let mut handled_seen = 0;
            for i in 0..60 {
                now += rng.below(25);
                let e = match rng.below(7) {
                    6 => Event::Revive,
                    4 => Event::Started { pid: Some(7) },
                    5 if rng.below(8) == 0 => Event::Refused(1u8),
                    0 => Event::Started { pid: None },
                    1 => match rng.below(8) {
                        0 => Event::Handled { how: How::Died },
                        1 => Event::Progress,
                        _ => Event::Ended {
                            how: [How::OnPurpose, How::Died, How::Signal(9)][rng.below(3) as usize],
                        },
                    },
                    2 => Event::BackoffOver,
                    _ => Event::Stop,
                };
                handled_seen += u32::from(matches!(e, Event::Handled { .. }));
                let was = s;
                let (next, effects) = step_of(s, e, policy, &mut h, now);
                let ctx = format!("seed {seed} step {i}: {was:?} --{e:?}--> {next:?} {effects:?}");
                // a child with a hello runs only with the process id it said hello from
                if policy.start != Start::OnSpawn {
                    assert_ne!(next, ChildState::Running { pid: None }, "{ctx}");
                }
                // a refused child stays as it is, and only a refusal makes one
                if let ChildState::Down {
                    reason: DownReason::Refused(why),
                } = was
                    && !matches!(e, Event::Revive)
                {
                    assert_eq!(
                        next,
                        ChildState::Down {
                            reason: DownReason::Refused(why)
                        },
                        "{ctx}"
                    );
                }
                // rule 1: a state that is not an end has its reason, and a down state its typed reason
                match next {
                    ChildState::Backoff {
                        until, restarts, ..
                    } => {
                        // the handled ends are restarts of the window too
                        let most = INTENSITY + handled_seen;
                        assert!((1..=most).contains(&restarts), "{ctx}");
                        if was != next {
                            assert!(until <= at(now) + BACKOFF_MAX, "bounded wait: {ctx}");
                            assert!(until > at(now), "{ctx}");
                        }
                    }
                    ChildState::Down {
                        reason:
                            DownReason::Intensity {
                                restarts, within, ..
                            },
                    } => assert_eq!((restarts, within), (INTENSITY, WINDOW), "{ctx}"),
                    _ => {}
                }
                // a WARN and a notice come together, once, with the move into `Intensity`
                let warns = effects
                    .iter()
                    .filter(|f| matches!(f, Effect::Warn(_)))
                    .count();
                let notices = effects
                    .iter()
                    .filter(|f| matches!(f, Effect::Notice(_)))
                    .count();
                let into_intensity = matches!(
                    (&was, &next),
                    (
                        ChildState::Starting | ChildState::Running { .. },
                        ChildState::Down {
                            reason: DownReason::Intensity { .. } | DownReason::Handled { .. }
                        }
                    )
                );
                assert_eq!(
                    (warns, notices),
                    (into_intensity as usize, into_intensity as usize),
                    "{ctx}"
                );
                // a child that is down for its crashes changes only by a stop (it stays down: nothing restarts it)
                if matches!(
                    was,
                    ChildState::Down {
                        reason: DownReason::Intensity { .. }
                    }
                ) && !matches!(e, Event::Revive)
                {
                    assert_eq!(next, was, "{ctx}");
                    assert!(effects.is_empty(), "{ctx}");
                }
                // rule 3: stop works from every state, and a second stop changes nothing
                let (stopped, _) = step_of(next, Event::Stop, policy, &mut h.clone(), now);
                assert!(is_down(&stopped), "stop from {next:?}: {ctx}");
                let (twice, fx) = step_of(stopped, Event::Stop, policy, &mut h.clone(), now);
                assert_eq!((twice, fx.len()), (stopped, 0), "{ctx}");
                // rule 4: a restart is idempotent: a second start or a second end of the wait changes nothing
                let (started, _) = step_of(
                    next,
                    Event::Started { pid: None },
                    policy,
                    &mut h.clone(),
                    now,
                );
                let (started2, fx) = step_of(
                    started,
                    Event::Started { pid: None },
                    policy,
                    &mut h.clone(),
                    now,
                );
                assert_eq!((started2, fx.len()), (started, 0), "{ctx}");
                let (go, _) = step_of(next, Event::BackoffOver, policy, &mut h.clone(), now);
                let (go2, fx) = step_of(go, Event::BackoffOver, policy, &mut h.clone(), now);
                assert!(
                    !fx.contains(&Effect::Start) || go2 != go || go == next,
                    "{ctx}"
                );
                // rule 2: a crash loop reaches an end, with a bounded wait at each step
                if policy.restart != Restart::Temporary {
                    let (mut loop_s, mut loop_h, mut t) = (next, h.clone(), now);
                    let mut ends = false;
                    for _ in 0..=INTENSITY + 1 {
                        if matches!(loop_s, ChildState::Down { .. }) {
                            ends = true;
                            break;
                        }
                        if let ChildState::Backoff { until, .. } = loop_s {
                            let wait = until.saturating_duration_since(at(t));
                            assert!(wait <= BACKOFF_MAX, "{ctx}");
                            t += wait.as_secs().max(1);
                            let (go, fx) =
                                step_of(loop_s, Event::BackoffOver, policy, &mut loop_h, t);
                            assert_eq!(
                                (go, fx),
                                (ChildState::Starting, vec![Effect::Start]),
                                "{ctx}"
                            );
                        }
                        loop_s = step_of(
                            ChildState::Running { pid: None },
                            Event::Ended { how: How::Died },
                            policy,
                            &mut loop_h,
                            t,
                        )
                        .0;
                    }
                    assert!(ends || is_down(&loop_s), "a crash loop ends: {ctx}");
                }
                s = next;
            }
        }
    }

    // a child that runs, or is down, waits for its process or for the hub: no stall of the owner, however old the beat. Only a
    // start and a backoff are work that must move on.
    #[test]
    fn a_running_or_down_child_is_never_a_stall() {
        use crate::beat::State;
        let mut c = Supervised::new("t-sup-idle", Policy::on_spawn(Restart::Transient));
        assert_eq!(c.beat().now().state, State::Idle, "made idle");
        c.started();
        assert_eq!(c.beat().now().state, State::Idle, "running");
        assert_eq!(c.beat().now().label, "running");
        c.ended(false);
        assert_eq!(c.beat().now().state, State::Busy, "backoff");
        for _ in 0..INTENSITY {
            c.started();
            c.ended(false);
        }
        assert_eq!(c.beat().now().label, "down");
        assert_eq!(c.beat().now().state, State::Idle, "down");
    }

    // a supervised child: its beat follows its state
    #[test]
    fn the_beat_of_a_child_follows_its_state() {
        let mut c = Supervised::new("t-sup-beat", Policy::on_spawn(Restart::Transient));
        c.started();
        assert_eq!(c.beat().now().label, "running");
        c.ended(false);
        assert_eq!(c.beat().now().label, "backoff");
        for _ in 0..INTENSITY {
            c.started();
            c.ended(false);
        }
        assert_eq!(c.beat().now().label, "down");
    }

    // a child that goes down tells the sink once, with its name
    #[test]
    fn a_down_child_tells_the_sink_once() {
        let heard: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
        let h = heard.clone();
        set_notice_sink(Arc::new(move |name, text| {
            crate::lock(&h).push((name.into(), text.into()));
        }));
        let mut c = Supervised::new("t-sup-sink", Policy::on_spawn(Restart::Transient));
        for _ in 0..=INTENSITY + 2 {
            c.started();
            c.ended(false);
        }
        assert_eq!(
            c.state(),
            ChildState::Down {
                reason: DownReason::Intensity {
                    restarts: INTENSITY,
                    within: WINDOW,
                    how: How::Died,
                }
            }
        );
        let heard = crate::lock(&heard);
        assert_eq!(heard.len(), 1, "{heard:?}");
        assert_eq!(heard[0].0, "t-sup-sink");
        assert!(c.refusal().is_some_and(|r| r.contains("t-sup-sink")));
    }

    // the loop: a child that crashes at once is started four times (three restarts), then it stays down
    #[test]
    fn the_loop_restarts_a_crashing_child_and_gives_up_after_three() {
        let clock = stund::Manual::default();
        let _guard = clock.on_this_thread();
        crate::block_on_current(async {
            let starts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let counted = starts.clone();
            let child = Supervised::new("t-sup-loop", Policy::on_spawn(Restart::Permanent));
            let run = child.run(move || {
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                async {
                    Ok(Ended {
                        normal: false,
                        stop: false,
                    })
                }
            });
            tokio::pin!(run);
            let mut turns = 0;
            // a bounded drive: each turn lets the loop run, then moves the clock to its next backoff
            loop {
                turns += 1;
                assert!(turns <= 40, "the loop did not end within 40 turns");
                tokio::select! {
                    () = &mut run => break,
                    () = tokio::task::yield_now() => {
                        if let Some(due) = clock.next_due() {
                            clock.advance(due);
                        }
                    }
                }
            }
            assert_eq!(
                starts.load(std::sync::atomic::Ordering::SeqCst),
                (INTENSITY + 1) as usize,
                "the first start and three restarts"
            );
        });
    }

    // the loop ends at once when the child's run says stop (its queue is gone)
    #[test]
    fn the_loop_ends_when_the_run_says_stop() {
        crate::block_on_current(async {
            let starts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let counted = starts.clone();
            let child = Supervised::new("t-sup-stop", Policy::on_spawn(Restart::Permanent));
            child
                .run(move || {
                    counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    async {
                        Ok(Ended {
                            normal: false,
                            stop: true,
                        })
                    }
                })
                .await;
            assert_eq!(starts.load(std::sync::atomic::Ordering::SeqCst), 1);
        });
    }
}
