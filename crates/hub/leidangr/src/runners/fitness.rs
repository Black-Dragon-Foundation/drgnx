//! One runner's fitness (audit D2/M5; docs/develop/hub.md, "Runners: health"): the health of its bundle, its strikes,
//! its bench, the checks that could not tell and the day's link losses, as one record in jobs.db
//! (`runner_health.fitness`), changed only by [`step`]. The queue owner is its one caller, and it writes the new record
//! in the turn's own store batch. A hub restart reads it back whole: a bench holds over a restart.
//!
//! The runner's state ([`forseti::RunnerState`]) is never stored: [`runner_state`] computes it from the record and the
//! link facts ([`LinkFacts`], which a restart ends) at each read.

use forseti::classify::infra;
use forseti::{RunnerState, Verdict};
use serde::{Deserialize, Serialize};

use super::health::{self, Health, Judged, StrikeCtx};

/// One runner's fitness. Its fields are private: [`step`] is its only writer, so no other code can change a bench, a
/// strike or the health.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fitness {
    /// Whether its bundle has passed a health check.
    health: Health,
    /// Each strike since the last clear (a passing check or `unbench`): when, and why.
    strikes: Vec<(u64, String)>,
    /// Strikes in a row: a job that ran ends the row.
    in_a_row: u32,
    /// The bench, while it holds: the reason of the strike that benched it, and when.
    bench: Option<Bench>,
    /// The checks in a row that could not tell.
    unknown: Unknown,
    /// The day (since the epoch) and how many links were lost with jobs running on it.
    lost: (u64, u32),
}

/// A bench: why, in the strike's words, and when (wall seconds).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Bench {
    reason: String,
    at: u64,
}

/// The checks in a row that could not tell: how many, the first one's time and the last one's words.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Unknown {
    count: u32,
    since: u64,
    words: String,
}

impl Default for Fitness {
    /// A runner with no record: its bundle unproven, no strike.
    fn default() -> Self {
        Fitness {
            health: Health::Unproven,
            strikes: vec![],
            in_a_row: 0,
            bench: None,
            unknown: Unknown::default(),
            lost: (0, 0),
        }
    }
}

/// What changes a runner's fitness.
#[derive(Clone, Debug)]
pub enum FitEvent<'a> {
    /// A verdict of one of its jobs; LINK_UP: its link stayed up through the job.
    Verdict { v: &'a Verdict, link_up: bool },
    /// Its link was lost. RAN: with jobs running there; PLANNED: in the hub's own restart of its `serve`; ASLEEP: a Mac on
    /// battery that went quiet. Only an unplanned loss with jobs running, awake, counts for the day.
    LinkLost {
        ran: bool,
        planned: bool,
        asleep: bool,
    },
    /// What its health check made of its facts.
    Check(&'a Judged),
    /// The user's `runner unbench`.
    Unbench,
    /// A new bundle (the runner added, or upgraded): unproven until its check passes.
    NewBundle,
}

/// What the caller does after a step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FitEffect {
    /// The runner is benched now, for this reason: one WARN line says so.
    Benched(String),
    /// A health check is due (a strike is an event of the runner's health).
    CheckDue,
}

/// The settings a step reads.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// `jobs.sizing.strikes-to-bench`.
    pub strikes_to_bench: u32,
}

/// F after EV at NOW (wall seconds): the new record and what to do. The one writer of [`Fitness`].
pub fn step(f: &Fitness, ev: &FitEvent<'_>, lim: &Limits, now: u64) -> (Fitness, Vec<FitEffect>) {
    let mut n = f.clone();
    let mut fx = vec![];
    match ev {
        FitEvent::Verdict { v, link_up } => {
            let ctx = StrikeCtx {
                link_lost_today: 0,
                link_stayed_up: *link_up,
            };
            if health::is_strike(v, &ctx) {
                fx.push(FitEffect::CheckDue);
                n.strike(now, &v.to_string(), lim, &mut fx);
            } else if health::ran(v) {
                n.in_a_row = 0;
            }
        }
        FitEvent::LinkLost {
            ran,
            planned,
            asleep,
        } => {
            if *ran && !*planned && !*asleep {
                let day = now / 86_400;
                if n.lost.0 != day {
                    n.lost = (day, 0);
                }
                n.lost.1 += 1;
                let ctx = StrikeCtx {
                    link_lost_today: n.lost.1,
                    link_stayed_up: false,
                };
                let lost = Verdict::Infra(infra::RUNNER_LOST.into());
                if health::is_strike(&lost, &ctx) {
                    n.strike(now, &lost.to_string(), lim, &mut fx);
                }
            }
        }
        FitEvent::Check(judged) => match judged {
            // a pass proves the bundle and clears every strike, the bench and the checks that could not tell
            Judged::Pass => {
                n = Fitness {
                    health: Health::Healthy { at: now },
                    lost: n.lost,
                    ..Fitness::default()
                }
            }
            // no answer is no fact: no strike, no new health, never a bench
            Judged::Unknown(why) => {
                if n.unknown.count == 0 {
                    n.unknown.since = now;
                }
                n.unknown.count += 1;
                n.unknown.words = why.clone();
            }
            Judged::Fail(why) => {
                // it answered: its health is known again, and it failed
                n.unknown = Unknown::default();
                if matches!(n.health, Health::Healthy { .. }) {
                    // a proven bundle's failure is a strike, never a new health: it passed once
                    n.strike(now, &format!("{}: {why}", health::CHECK), lim, &mut fx);
                } else {
                    n.health = Health::Failed(why.clone());
                }
            }
        },
        FitEvent::Unbench => {
            n = Fitness {
                health: n.health,
                lost: n.lost,
                ..Fitness::default()
            }
        }
        FitEvent::NewBundle => {
            n.health = Health::Unproven;
            n.unknown = Unknown::default();
        }
    }
    (n, fx)
}

impl Fitness {
    /// A strike at NOW for REASON: benched at `strikes-to-bench` in a row, or that many within
    /// [`health::BENCH_WINDOW_S`].
    fn strike(&mut self, now: u64, reason: &str, lim: &Limits, fx: &mut Vec<FitEffect>) {
        self.in_a_row += 1;
        self.strikes.push((now, reason.to_string()));
        let recent = self
            .strikes
            .iter()
            .filter(|(t, _)| now.saturating_sub(*t) <= health::BENCH_WINDOW_S)
            .count() as u32;
        let to_bench = lim.strikes_to_bench;
        if (self.in_a_row >= to_bench || recent >= to_bench) && self.bench.is_none() {
            self.bench = Some(Bench {
                reason: reason.to_string(),
                at: now,
            });
            fx.push(FitEffect::Benched(reason.to_string()));
        }
    }

    /// A record whose bundle has health H and no strike: what a test starts a runner from.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_health(h: Health) -> Self {
        Fitness {
            health: h,
            ..Fitness::default()
        }
    }

    /// This record, benched for REASON at time 0: what a test starts a benched runner from.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_bench(self, reason: &str) -> Self {
        Fitness {
            bench: Some(Bench {
                reason: reason.to_string(),
                at: 0,
            }),
            ..self
        }
    }

    /// Whether its bundle has passed a check.
    pub fn health(&self) -> &Health {
        &self.health
    }

    /// The reason of the strike that benched it, while it is benched.
    pub fn bench(&self) -> Option<&str> {
        self.bench.as_ref().map(|b| b.reason.as_str())
    }

    /// Strikes since the last clear.
    pub fn count(&self) -> u32 {
        self.strikes.len() as u32
    }

    /// The last strike's reason.
    pub fn last(&self) -> Option<&str> {
        self.strikes.last().map(|(_, r)| r.as_str())
    }

    /// The wall seconds of its last two strikes, oldest first: what the runner list shows of a bench.
    pub fn last_two(&self) -> Vec<u64> {
        let mut t: Vec<u64> = self.strikes.iter().rev().take(2).map(|(t, _)| *t).collect();
        t.reverse();
        t
    }

    /// Since when its checks got no answer, and why (the last one's words), while LIMIT checks in a row
    /// (`jobs.sizing.unknown-checks`) got none and no check has answered since.
    pub fn unanswered(&self, limit: u32) -> Option<(u64, &str)> {
        (self.unknown.count >= limit).then_some((self.unknown.since, self.unknown.words.as_str()))
    }
}

/// A runner's link as the queue last saw it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Link {
    /// No link since SINCE (wall seconds; 0: a new link that has said no `hello-ok` yet).
    Down { since: u64 },
    /// A Mac on battery that went quiet at SINCE (its lid closed).
    Asleep { since: u64 },
    /// Its `hello-ok` came on the current link.
    Up,
}

/// What the queue knows of a runner's link now: facts that a hub restart, or a new link, ends. Their writers are the
/// methods below; the queue's frame and link handlers call them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkFacts {
    link: Link,
    /// Its credentials need the user: the command to run. Kept until the runner's next `hello-ok` or new link.
    needs_login: Option<String>,
    /// The other runner that has its account, so its `serve` was refused. Kept until its next `hello-ok` or new link: the
    /// hub makes that link only when the user asks.
    account_taken: Option<String>,
    /// Its `hello-ok` named another runner protocol: theirs and the hub's.
    old_protocol: Option<(u32, u32)>,
    /// Its machine is being taken back (a cloud preemption), until its link ends.
    preempting: bool,
    /// The step its `serve` came to last in its start, until its `hello-ok` or its link's end.
    starting: Option<String>,
}

impl LinkFacts {
    /// A new link (a dial, a hub start, the queue's rebuild): down since 0 until its `hello-ok`.
    pub fn new_link() -> Self {
        LinkFacts {
            link: Link::Down { since: 0 },
            needs_login: None,
            account_taken: None,
            old_protocol: None,
            preempting: false,
            starting: None,
        }
    }

    /// Its `hello-ok`, in protocol THEIRS (the hub speaks OURS): up.
    pub fn hello(&mut self, theirs: u32, ours: u32) {
        *self = LinkFacts {
            link: Link::Up,
            old_protocol: (theirs != ours).then_some((theirs, ours)),
            ..LinkFacts::new_link()
        };
    }

    /// Its `serve` starts and came to STEP (its `starting` frame, before its `hello-ok`). One that comes after the
    /// `hello-ok` is old news: the frame has a lane of its own on the runner, where only the last one counts.
    pub fn starting(&mut self, step: String) {
        if !self.up() {
            self.starting = Some(step);
        }
    }

    /// The step its `serve` came to last, while the link waits for its `hello-ok`.
    pub fn start_step(&self) -> Option<&str> {
        self.starting.as_deref()
    }

    /// Its link lost at NOW: asleep (ASLEEP) or down. A login the user must do, or another runner that has its account,
    /// stays the reason.
    pub fn lost(&mut self, asleep: bool, now: u64) {
        self.link = if asleep {
            Link::Asleep { since: now }
        } else {
            Link::Down { since: now }
        };
        self.old_protocol = None;
        self.preempting = false;
        self.starting = None;
    }

    /// Its dial needs the user: COMMAND is what to run.
    pub fn needs_login(&mut self, command: String) {
        self.needs_login = Some(command);
    }

    /// Its `serve` was refused: the runner WHO has its account.
    pub fn account_taken(&mut self, who: String) {
        self.account_taken = Some(who);
    }

    /// The other runner that has its account, while the user has not asked for a new link.
    pub fn account(&self) -> Option<&str> {
        self.account_taken.as_deref()
    }

    /// Its `preempting` frame came.
    pub fn preempting(&mut self) {
        self.preempting = true;
    }

    /// Its link now.
    pub fn link(&self) -> Link {
        self.link
    }

    /// Whether its `hello-ok` came on the current link.
    pub fn up(&self) -> bool {
        self.link == Link::Up
    }
}

/// A runner's state from its link facts L and its fitness F (UNKNOWN_LIMIT: `jobs.sizing.unknown-checks`). A pure
/// function, called at each read; the order is the order of what holds the runner: another protocol, a login, no link,
/// a preemption, a bench, an unproven bundle, checks that got no answer; else it is ready.
pub fn runner_state(l: &LinkFacts, f: &Fitness, unknown_limit: u32) -> RunnerState {
    if let Some((theirs, ours)) = l.old_protocol {
        return RunnerState::OldProtocol { theirs, ours };
    }
    if let Some(command) = &l.needs_login {
        return RunnerState::NeedsLogin(command.clone());
    }
    match l.link {
        Link::Down { since } => return RunnerState::Unreachable { since },
        Link::Asleep { since } => return RunnerState::Sleeping { since },
        Link::Up => {}
    }
    if l.preempting {
        return RunnerState::Preempting;
    }
    if let Some(why) = f.bench() {
        return RunnerState::Benched(why.to_string());
    }
    match &f.health {
        Health::Healthy { .. } => match f.unanswered(unknown_limit) {
            Some((since, why)) => RunnerState::Unanswered {
                since,
                why: why.to_string(),
            },
            None => RunnerState::Ready,
        },
        // an unproven bundle whose last checks could not tell says so
        _ if f.unknown.count > 0 => RunnerState::Unproven {
            failed: Some(format!("not known yet: {}", f.unknown.words)),
        },
        Health::Unproven => RunnerState::Unproven { failed: None },
        Health::Failed(why) => RunnerState::Unproven {
            failed: Some(why.clone()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIM: Limits = Limits {
        strikes_to_bench: 2,
    };

    fn infra(s: &str) -> Verdict {
        Verdict::Infra(s.into())
    }

    fn verdict(f: &Fitness, v: &Verdict, now: u64) -> (Fitness, Vec<FitEffect>) {
        step(f, &FitEvent::Verdict { v, link_up: true }, &LIM, now)
    }

    fn up() -> LinkFacts {
        let mut l = LinkFacts::new_link();
        l.hello(1, 1);
        l
    }

    // [D] pure: two consecutive strikes, or two within 3600 s, bench; a passing job between them breaks the run only
    #[test]
    fn two_in_an_hour_benches() {
        let bad = infra(infra::SETUP);
        let benched = |fx: &[FitEffect]| fx.iter().any(|e| matches!(e, FitEffect::Benched(_)));
        // two in a row, hours apart: benched
        let (f, fx) = verdict(&Fitness::default(), &bad, 0);
        assert!(!benched(&fx));
        assert!(
            fx.contains(&FitEffect::CheckDue),
            "a strike makes a check due"
        );
        let (f, fx) = verdict(&f, &bad, 7200);
        assert!(benched(&fx));
        assert_eq!(f.bench(), Some("infra: setup"));
        // a pass between, within the hour: benched
        let (f, _) = verdict(&Fitness::default(), &bad, 0);
        let (f, _) = verdict(&f, &Verdict::Pass, 100);
        assert!(verdict(&f, &bad, 3600).0.bench().is_some());
        // a pass between, past the hour: not benched
        let (f, _) = verdict(&Fitness::default(), &bad, 0);
        let (f, _) = verdict(&f, &Verdict::Pass, 100);
        assert_eq!(verdict(&f, &bad, 3601).0.bench(), None);
        // a preemption between is no pass: still in a row
        let (f, _) = verdict(&Fitness::default(), &bad, 0);
        let (f, _) = verdict(&f, &infra(infra::PREEMPTED), 100);
        let (f, _) = verdict(&f, &bad, 7200);
        assert!(f.bench().is_some());
        // the list's words, and a pass of the check clears it all
        assert_eq!(f.last_two(), vec![0, 7200]);
        let (f, _) = step(&f, &FitEvent::Check(&Judged::Pass), &LIM, 8000);
        assert_eq!(
            (f.bench(), f.count(), f.last_two()),
            (None, 0, Vec::<u64>::new())
        );
        assert_eq!(f.health(), &Health::Healthy { at: 8000 });
    }

    // [D] pure: checks that could not tell hold a proven runner at the third one in a row, with the last one's words and
    // the first one's time; no check of them is a strike; one check that answers (a pass or a failure) ends it
    #[test]
    fn three_unknown_checks_in_a_row_hold_the_runner_and_an_answer_clears_it() {
        let unknown = |f: &Fitness, why: &str, now| {
            step(f, &FitEvent::Check(&Judged::Unknown(why.into())), &LIM, now).0
        };
        let f = Fitness::with_health(Health::Healthy { at: 1 });
        let f = unknown(&f, "podman took longer than 30s", 1_000);
        let f = unknown(&f, "podman took longer than 30s", 1_300);
        assert_eq!(f.unanswered(3), None, "two are not enough");
        let f = unknown(&f, "no disk reading", 1_600);
        assert_eq!(f.unanswered(3), Some((1_000, "no disk reading")));
        assert_eq!(f.unanswered(4), None, "a higher limit holds it no more");
        assert_eq!(
            runner_state(&up(), &f, 3),
            RunnerState::Unanswered {
                since: 1_000,
                why: "no disk reading".into()
            }
        );
        assert_eq!(
            (f.count(), f.bench()),
            (0, None),
            "no strike, never a bench"
        );
        let (f, _) = step(&f, &FitEvent::Check(&Judged::Fail("x".into())), &LIM, 1_900);
        assert_eq!(f.unanswered(3), None);
        assert_eq!(f.count(), 1, "a proven bundle's failure is a strike");
        // after the answer the count starts again
        let f = unknown(&f, "x", 2_000);
        let f = unknown(&f, "x", 2_300);
        assert_eq!(f.unanswered(3), None);
    }

    // [D] pure: a link lost with jobs running is a strike the second time in a day; a planned loss and a Mac asleep
    // count nothing
    #[test]
    fn a_link_lost_twice_in_a_day_benches_and_a_planned_loss_counts_nothing() {
        let lost = |f: &Fitness, planned, asleep, now| {
            step(
                f,
                &FitEvent::LinkLost {
                    ran: true,
                    planned,
                    asleep,
                },
                &LIM,
                now,
            )
            .0
        };
        let f = Fitness::with_health(Health::Healthy { at: 1 });
        let f = lost(&f, true, false, 100);
        let f = lost(&f, false, true, 200);
        assert_eq!((f.count(), f.lost), (0, (0, 0)), "neither counts");
        let f = lost(&f, false, false, 300);
        assert_eq!(f.count(), 0, "once a day is no strike");
        let f = lost(&f, false, false, 400);
        assert_eq!(f.count(), 1, "twice is");
        // the next day starts again
        let f = lost(&f, false, false, 86_400 + 5);
        assert_eq!((f.count(), f.lost), (1, (1, 1)));
    }

    // [D] pure: the state's order: another protocol, a login, no link, a preemption, a bench, an unproven bundle
    #[test]
    fn the_state_is_what_holds_the_runner_first() {
        let healthy = Fitness::with_health(Health::Healthy { at: 1 });
        let (benched, _) = verdict(&healthy, &infra(infra::SETUP), 1);
        let (benched, _) = verdict(&benched, &infra(infra::SETUP), 2);
        assert_eq!(runner_state(&up(), &healthy, 3), RunnerState::Ready);
        assert!(matches!(
            runner_state(&up(), &benched, 3),
            RunnerState::Benched(_)
        ));
        let mut l = up();
        l.preempting();
        assert_eq!(runner_state(&l, &benched, 3), RunnerState::Preempting);
        l.lost(false, 50);
        assert_eq!(
            runner_state(&l, &benched, 3),
            RunnerState::Unreachable { since: 50 }
        );
        l.needs_login("ssh r1 true".into());
        assert_eq!(
            runner_state(&l, &benched, 3),
            RunnerState::NeedsLogin("ssh r1 true".into())
        );
        let mut l = LinkFacts::new_link();
        l.hello(2, 3);
        assert_eq!(
            runner_state(&l, &healthy, 3),
            RunnerState::OldProtocol { theirs: 2, ours: 3 }
        );
        let mut l = up();
        l.lost(true, 9);
        assert_eq!(
            runner_state(&l, &healthy, 3),
            RunnerState::Sleeping { since: 9 }
        );
        let failed = step(
            &Fitness::default(),
            &FitEvent::Check(&Judged::Fail("no podman".into())),
            &LIM,
            5,
        )
        .0;
        assert_eq!(
            runner_state(&up(), &failed, 3),
            RunnerState::Unproven {
                failed: Some("no podman".into())
            }
        );
    }

    #[derive(Clone, Debug)]
    enum Ev {
        Strike,
        Ran,
        Lost(bool, bool),
        Pass,
        Unknown,
        Fail,
        Unbench,
        NewBundle,
        Restart,
        Tick(u64),
    }

    fn ev_strategy() -> impl proptest::strategy::Strategy<Value = Ev> {
        use proptest::prelude::*;
        prop_oneof![
            Just(Ev::Strike),
            Just(Ev::Ran),
            (any::<bool>(), any::<bool>()).prop_map(|(p, a)| Ev::Lost(p, a)),
            Just(Ev::Pass),
            Just(Ev::Unknown),
            Just(Ev::Fail),
            Just(Ev::Unbench),
            Just(Ev::NewBundle),
            Just(Ev::Restart),
            (1u64..90_000).prop_map(Ev::Tick),
        ]
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig { cases: 256, ..Default::default() })]

        // [D] property (the state rule): over random events, restarts included (the record dropped to its stored form
        // and read back), every bench has a reason; a bench ends only by a passing check or `unbench`; a restart changes
        // nothing; and the state is a function of the record and the link facts
        #[test]
        fn a_bench_has_a_reason_ends_only_by_a_pass_or_unbench_and_survives_a_restart(
            evs in proptest::collection::vec(ev_strategy(), 0..40),
        ) {
            let mut f = Fitness::default();
            let mut now = 1u64;
            for e in &evs {
                let judged;
                let v;
                let ev = match e {
                    Ev::Strike => { v = infra(infra::SETUP); FitEvent::Verdict { v: &v, link_up: true } }
                    Ev::Ran => { v = Verdict::Pass; FitEvent::Verdict { v: &v, link_up: true } }
                    Ev::Lost(planned, asleep) => FitEvent::LinkLost { ran: true, planned: *planned, asleep: *asleep },
                    Ev::Pass => { judged = Judged::Pass; FitEvent::Check(&judged) }
                    Ev::Unknown => { judged = Judged::Unknown("late".into()); FitEvent::Check(&judged) }
                    Ev::Fail => { judged = Judged::Fail("red".into()); FitEvent::Check(&judged) }
                    Ev::Unbench => FitEvent::Unbench,
                    Ev::NewBundle => FitEvent::NewBundle,
                    Ev::Restart => {
                        let stored = serde_json::to_string(&f).unwrap();
                        let back: Fitness = serde_json::from_str(&stored).unwrap();
                        proptest::prop_assert_eq!(&back, &f, "a restart reads the record back whole");
                        f = back;
                        continue;
                    }
                    Ev::Tick(d) => { now += d; continue; }
                };
                let was = f.bench.clone();
                let (next, fx) = step(&f, &ev, &LIM, now);
                if let Some(b) = &next.bench {
                    proptest::prop_assert!(!b.reason.is_empty(), "a bench has its reason");
                }
                if was.is_some() && next.bench.is_none() {
                    proptest::prop_assert!(matches!(e, Ev::Pass | Ev::Unbench), "{e:?} ended a bench");
                }
                let told = fx.iter().filter(|x| matches!(x, FitEffect::Benched(_))).count();
                proptest::prop_assert_eq!(told, usize::from(was.is_none() && next.bench.is_some()), "one WARN per new bench");
                proptest::prop_assert_eq!(runner_state(&up(), &next, 3), runner_state(&up(), &next.clone(), 3));
                f = next;
            }
        }
    }
}
