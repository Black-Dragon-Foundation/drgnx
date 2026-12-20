//! Supervised children (docs/develop/standards/concurrency.md, "Supervision"): the rules of a child process that the
//! hub keeps, after OTP's: each child has a [`Policy`], and the supervisor has a restart intensity of [`INTENSITY`]
//! restarts in [`WINDOW`]. Past it the child stays down, with one WARN and one notice.
//!
//! This module holds no process code: the caller starts and ends the process (through `draugr`) and tells the child's
//! state what happened. The state ([`ChildState`]) has one writer, [`transition`], a pure function of the state, the
//! event, the policy, the restart times and the time. [`Supervised`] owns one child's state, its [`Beat`] and its
//! restart times, and carries out the effects.
//!
//! - **A crash** is an end that is not [`Event::Ended`]`{ normal: true }`. It counts toward the intensity, and the child
//!   waits a short, bounded backoff before it starts again.
//! - **A normal end** (the embedding engine that stops after its idle time) is no crash: a [`Policy::Transient`] child
//!   is then `Down { Stopped }`, does not count, and starts again when the owner asks for it ([`Event::Started`]).
//! - **A start on demand** is how the existing children work (the owner starts the process at the next request): their
//!   owners use [`Supervised::started`] and [`Supervised::ended`] and ignore the backoff, because each has an inner
//!   one. A child that runs all the time ([`Supervised::run`]) is started again by the loop.
//! - **Restart story:** nothing is persisted. At the hub's start every child is `Starting`.

use crate::beat::{Beat, Health};
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use stund::Instant;

/// The restarts a supervisor allows inside [`WINDOW`]: the next crash puts the child down.
pub const INTENSITY: u32 = 3;
/// The time in which [`INTENSITY`] counts.
pub const WINDOW: Duration = Duration::from_secs(60);
/// The wait before the first restart; it doubles with each restart in the window.
pub const BACKOFF_STEP: Duration = Duration::from_secs(1);
/// The longest wait before a restart.
pub const BACKOFF_MAX: Duration = Duration::from_secs(8);

/// What the supervisor does when a child ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Policy {
    /// Started again after every end, a normal one too.
    Permanent,
    /// Started again only after a crash; a normal end leaves it down until the owner starts it.
    Transient,
    /// Never started again by the supervisor.
    Temporary,
}

/// Why a child is down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownReason {
    /// It crashed again after [`INTENSITY`] restarts in `within`: it stays down until the hub restarts.
    Intensity { restarts: u32, within: Duration },
    /// It ended on purpose (a normal end of a transient child, or a [`Event::Stop`]).
    Stopped,
    /// A temporary child ended.
    Temporary,
}

/// One child's state: the supervisor's only record of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChildState {
    /// Not started yet (every child at the hub's start), or being started again.
    Starting,
    /// Its process runs.
    Running,
    /// It crashed: it starts again at `until`; `restarts` counts the restarts in the window, this one included.
    Backoff { until: Instant, restarts: u32 },
    /// It does not run, and why.
    Down { reason: DownReason },
}

/// What happens to a child: the only inputs of [`transition`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// Its process started.
    Started,
    /// Its process ended; NORMAL when it ended on purpose.
    Ended { normal: bool },
    /// The backoff is over (the loop asks at the end of the wait).
    BackoffOver,
    /// The hub ends the child for good.
    Stop,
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

/// The times of the restarts that count now: those inside [`WINDOW`].
#[derive(Clone, Debug, Default)]
pub struct Restarts {
    times: Vec<Instant>,
}

impl Restarts {
    pub fn new() -> Restarts {
        Restarts::default()
    }

    /// The restarts inside the window that ends at NOW; older ones are forgotten.
    pub fn within(&mut self, now: Instant) -> u32 {
        self.times
            .retain(|t| now.saturating_duration_since(*t) < WINDOW);
        self.times.len() as u32
    }

    /// A restart at NOW.
    pub fn push(&mut self, now: Instant) {
        self.times.push(now);
    }
}

/// The one writer of a child's state: EVENT at NOW moves STATE, and the effects the caller carries out come back.
///
/// - `Started` makes a child that is not down for good `Running`; a child that is down on purpose may be started again.
/// - `Ended` is a crash (counted in HISTORY, then `Backoff`, or `Down { Intensity }` past [`INTENSITY`] restarts in
///   [`WINDOW`]) unless the policy says otherwise: a normal end of a transient child is `Down { Stopped }`; a temporary
///   child is `Down { Temporary }`.
/// - `BackoffOver` at or after `until` is `Starting` with [`Effect::Start`]; it does nothing before.
/// - `Stop` is `Down` from every state; a child that is down for crashes keeps that reason.
///
/// Plain: nothing here waits, reads or writes.
pub fn transition(
    s: &ChildState,
    e: Event,
    policy: Policy,
    history: &mut Restarts,
    now: Instant,
) -> (ChildState, Vec<Effect>) {
    use ChildState::{Backoff, Down, Running, Starting};
    let same = (*s, Vec::new());
    // a child that is down for its crashes stays down: nothing restarts it before the hub does
    if matches!(
        s,
        Down {
            reason: DownReason::Intensity { .. }
        }
    ) {
        return same;
    }
    match e {
        Event::Started => (Running, Vec::new()),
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
        Event::Ended { .. } if matches!(s, Backoff { .. } | Down { .. }) => same,
        Event::Ended { normal } => match policy {
            Policy::Temporary => (
                Down {
                    reason: DownReason::Temporary,
                },
                Vec::new(),
            ),
            Policy::Transient if normal => (
                Down {
                    reason: DownReason::Stopped,
                },
                Vec::new(),
            ),
            Policy::Permanent | Policy::Transient => {
                let restarts = history.within(now) + 1;
                if restarts > INTENSITY {
                    let why = format!(
                        "crashed again after {INTENSITY} restarts within {} s: it stays down until the hub restarts",
                        WINDOW.as_secs()
                    );
                    return (
                        Down {
                            reason: DownReason::Intensity {
                                restarts: INTENSITY,
                                within: WINDOW,
                            },
                        },
                        vec![Effect::Warn(why.clone()), Effect::Notice(why)],
                    );
                }
                history.push(now);
                let wait = BACKOFF_STEP
                    .saturating_mul(1 << (restarts - 1))
                    .min(BACKOFF_MAX);
                (
                    Backoff {
                        until: now + wait,
                        restarts,
                    },
                    Vec::new(),
                )
            }
        },
    }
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
pub struct Supervised {
    name: &'static str,
    policy: Policy,
    state: ChildState,
    history: Restarts,
    beat: Arc<Beat>,
}

impl Supervised {
    /// The child NAME, `Starting`, with a non-critical beat named NAME.
    pub fn new(name: &'static str, policy: Policy) -> Supervised {
        Supervised {
            name,
            policy,
            state: ChildState::Starting,
            history: Restarts::new(),
            beat: Beat::new(name, LABELS, Duration::from_secs(120), Health::Service),
        }
    }

    /// The child's state now.
    pub fn state(&self) -> ChildState {
        self.state
    }

    /// The child's beat.
    pub fn beat(&self) -> &Arc<Beat> {
        &self.beat
    }

    /// EVENT now: the state moves, the beat follows, a WARN is logged and a notice is sent when the child went down for
    /// its crashes. Every effect comes back (the caller starts the process on [`Effect::Start`]).
    pub fn handle(&mut self, e: Event) -> Vec<Effect> {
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
            ChildState::Running => 1,
            ChildState::Backoff { .. } => 2,
            ChildState::Down { .. } => 3,
        };
        self.beat.busy(label);
        // a child that runs, or is down, is waited on, not worked on: the owner makes no progress by design, and an old
        // beat there is no stall (the label stays)
        if matches!(next, ChildState::Running | ChildState::Down { .. }) {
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

    /// The process started.
    pub fn started(&mut self) -> ChildState {
        self.handle(Event::Started);
        self.state
    }

    /// The process ended: NORMAL when on purpose. The state after.
    pub fn ended(&mut self, normal: bool) -> ChildState {
        self.handle(Event::Ended { normal });
        self.state
    }

    /// The hub ends the child for good.
    pub fn stop(&mut self) {
        self.handle(Event::Stop);
    }

    /// Why the child may not start now, when it is down for its crashes.
    pub fn refusal(&self) -> Option<String> {
        match self.state {
            ChildState::Down {
                reason: DownReason::Intensity { restarts, within },
            } => Some(format!(
                "{} is down: it crashed again after {restarts} restarts within {} s, and stays down until the hub restarts",
                self.name,
                within.as_secs()
            )),
            _ => None,
        }
    }

    /// Runs the child until it is down or [`Ended::stop`]: START runs one process to its end. After a crash the loop
    /// waits the backoff on `stund`'s clock and calls START again.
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

    fn is_down(s: &ChildState) -> bool {
        matches!(s, ChildState::Down { .. })
    }

    // the spec's drill: a child that crashes five times in 60 s is down after three restarts, with one WARN and one notice
    #[test]
    fn a_child_that_crashes_five_times_in_60_s_is_down_after_three() {
        let mut h = Restarts::new();
        let mut s = ChildState::Running;
        let (mut warns, mut notices) = (0, 0);
        let mut starts_after_down = 0;
        for crash in 1..=5u64 {
            let (next, effects) = step(
                s,
                Event::Ended { normal: false },
                Policy::Permanent,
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
                    let ChildState::Backoff { until, restarts } = s else {
                        panic!("crash {crash}: {s:?}");
                    };
                    assert_eq!(restarts as u64, crash, "restarts in the window");
                    let (started, fx) = step(
                        s,
                        Event::BackoffOver,
                        Policy::Permanent,
                        &mut h,
                        crash + until.saturating_duration_since(at(crash)).as_secs(),
                    );
                    assert_eq!((started, fx), (ChildState::Starting, vec![Effect::Start]));
                    s = step(started, Event::Started, Policy::Permanent, &mut h, crash).0;
                    assert_eq!(s, ChildState::Running);
                }
                _ => assert_eq!(
                    s,
                    ChildState::Down {
                        reason: DownReason::Intensity {
                            restarts: INTENSITY,
                            within: WINDOW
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
        let mut s = ChildState::Running;
        for round in 0..6u64 {
            let (next, effects) = step(
                s,
                Event::Ended { normal: true },
                Policy::Transient,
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
            s = step(next, Event::Started, Policy::Transient, &mut h, round).0;
            assert_eq!(s, ChildState::Running, "round {round}");
        }
        assert_eq!(h.within(at(6)), 0, "none of the stops counted");
        // after six stops in six seconds one crash is a restart, not the end
        let (next, _) = step(
            s,
            Event::Ended { normal: false },
            Policy::Transient,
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
        let mut s = ChildState::Running;
        for crash in 0..6u64 {
            let t = crash * 20;
            let (next, effects) = step(
                s,
                Event::Ended { normal: false },
                Policy::Permanent,
                &mut h,
                t,
            );
            assert!(
                matches!(next, ChildState::Backoff { .. }),
                "crash at {t} s: {next:?}"
            );
            assert!(effects.is_empty(), "{effects:?}");
            s = ChildState::Running;
        }
    }

    // the policies: permanent restarts after a normal end too; temporary never restarts
    #[test]
    fn the_policy_decides_what_an_end_means() {
        let mut h = Restarts::new();
        let (s, _) = step(
            ChildState::Running,
            Event::Ended { normal: true },
            Policy::Permanent,
            &mut h,
            0,
        );
        assert!(
            matches!(s, ChildState::Backoff { restarts: 1, .. }),
            "{s:?}"
        );
        let (s, fx) = step(
            ChildState::Running,
            Event::Ended { normal: false },
            Policy::Temporary,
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
            ChildState::Running,
            Event::Ended { normal: false },
            Policy::Permanent,
            &mut h,
            10,
        );
        let ChildState::Backoff { until, .. } = s else {
            panic!("{s:?}");
        };
        assert_eq!(until, at(10) + BACKOFF_STEP);
        let (early, fx) = step(s, Event::BackoffOver, Policy::Permanent, &mut h, 10);
        assert_eq!((early, fx), (s, vec![]), "not before the wait is over");
        let (go, fx) = step(s, Event::BackoffOver, Policy::Permanent, &mut h, 11);
        assert_eq!((go, fx), (ChildState::Starting, vec![Effect::Start]));
        let (again, fx) = step(go, Event::BackoffOver, Policy::Permanent, &mut h, 11);
        assert_eq!(
            (again, fx),
            (ChildState::Starting, vec![]),
            "a second ask starts nothing"
        );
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
            let policy =
                [Policy::Permanent, Policy::Transient, Policy::Temporary][rng.below(3) as usize];
            let mut h = Restarts::new();
            let (mut s, mut now) = (ChildState::Starting, 0u64);
            for i in 0..60 {
                now += rng.below(25);
                let e = match rng.below(4) {
                    0 => Event::Started,
                    1 => Event::Ended {
                        normal: rng.below(2) == 0,
                    },
                    2 => Event::BackoffOver,
                    _ => Event::Stop,
                };
                let was = s;
                let (next, effects) = step(s, e, policy, &mut h, now);
                let ctx = format!("seed {seed} step {i}: {was:?} --{e:?}--> {next:?} {effects:?}");
                // rule 1: a state that is not an end has its reason, and a down state its typed reason
                match next {
                    ChildState::Backoff { until, restarts } => {
                        assert!((1..=INTENSITY).contains(&restarts), "{ctx}");
                        if was != next {
                            assert!(until <= at(now) + BACKOFF_MAX, "bounded wait: {ctx}");
                            assert!(until > at(now), "{ctx}");
                        }
                    }
                    ChildState::Down {
                        reason: DownReason::Intensity { restarts, within },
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
                        ChildState::Starting | ChildState::Running,
                        ChildState::Down {
                            reason: DownReason::Intensity { .. }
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
                ) {
                    assert_eq!(next, was, "{ctx}");
                    assert!(effects.is_empty(), "{ctx}");
                }
                // rule 3: stop works from every state, and a second stop changes nothing
                let (stopped, _) = step(next, Event::Stop, policy, &mut h.clone(), now);
                assert!(is_down(&stopped), "stop from {next:?}: {ctx}");
                let (twice, fx) = step(stopped, Event::Stop, policy, &mut h.clone(), now);
                assert_eq!((twice, fx.len()), (stopped, 0), "{ctx}");
                // rule 4: a restart is idempotent: a second start or a second end of the wait changes nothing
                let (started, _) = step(next, Event::Started, policy, &mut h.clone(), now);
                let (started2, fx) = step(started, Event::Started, policy, &mut h.clone(), now);
                assert_eq!((started2, fx.len()), (started, 0), "{ctx}");
                let (go, _) = step(next, Event::BackoffOver, policy, &mut h.clone(), now);
                let (go2, fx) = step(go, Event::BackoffOver, policy, &mut h.clone(), now);
                assert!(
                    !fx.contains(&Effect::Start) || go2 != go || go == next,
                    "{ctx}"
                );
                // rule 2: a crash loop reaches an end, with a bounded wait at each step
                if policy != Policy::Temporary {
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
                            let (go, fx) = step(loop_s, Event::BackoffOver, policy, &mut loop_h, t);
                            assert_eq!(
                                (go, fx),
                                (ChildState::Starting, vec![Effect::Start]),
                                "{ctx}"
                            );
                        }
                        loop_s = step(
                            ChildState::Running,
                            Event::Ended { normal: false },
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
        let mut c = Supervised::new("t-sup-idle", Policy::Transient);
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
        let mut c = Supervised::new("t-sup-beat", Policy::Transient);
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
        let mut c = Supervised::new("t-sup-sink", Policy::Transient);
        for _ in 0..=INTENSITY + 2 {
            c.started();
            c.ended(false);
        }
        assert_eq!(
            c.state(),
            ChildState::Down {
                reason: DownReason::Intensity {
                    restarts: INTENSITY,
                    within: WINDOW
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
            let child = Supervised::new("t-sup-loop", Policy::Permanent);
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
            let child = Supervised::new("t-sup-stop", Policy::Permanent);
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
