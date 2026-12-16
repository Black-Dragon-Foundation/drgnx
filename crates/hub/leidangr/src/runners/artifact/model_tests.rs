//! test-pattern: [D] pure: the copy's state type over random event sequences (artifact placement spec §13) and every
//! (state, event) pair against the table (§5.4).
//!
//! The model fleet: 2 to 4 machines, four consumers, one artifact. Each step is a want, an unwant, a way's start, its
//! progress, a commit, its end (pass, fail, mismatch, lost link, source gone), a hello (held, not held, another digest),
//! an eviction planned, refused or done, a runner removed, a hub restart, or any event at all (the refused ones must
//! change nothing). After each step:
//! 1. every non-terminal copy has its reason: a consumer while it is wanted, built or copied, and a job the model knows
//!    while it is built, copied or stopped;
//! 5. a present copy has a digest that a build made (never the one a mismatched copy reported);
//! 7. a restart changes nothing, and a second one neither; a hello that lists the same thing twice gives the same row;
//! 8. a job is stopped only when it was the copy's own;
//! 9. a refused event changes nothing.
//!
//! A copy that becomes present or goes wakes the consumers it had. At the end (6): every consumer leaves and every job
//! ends; then no copy waits on a consumer or a job.

use std::collections::{BTreeMap, BTreeSet};

use forseti::disk::plan::Why;
use proptest::prelude::*;

use super::state::{
    Built, CopyFailure, CopyState, Effect, Event, GoneWhy, RestartStep, absent, on_restart,
    transition,
};
use super::store::ArtifactRow;
use super::{JobId, Variant};

const CONSUMERS: [&str; 4] = ["c0", "c1", "c2", "c3"];
/// The digest a copy that went wrong reports: never present.
const BAD: &str = "sha256:bad";
/// The item that a model copy is told busy on.
const BUSY_ITEM: &str = "import:gate:p:k";

fn row() -> ArtifactRow {
    ArtifactRow {
        project: "p".into(),
        key: "k".repeat(64),
        variant: Variant::Gate,
        kind: "image".into(),
        use_: "image".into(),
        digest: None,
        bytes: 1 << 30,
        cost_s: 300.0,
        trust: forseti::JobTrust::Private,
        pins: BTreeSet::new(),
        last_used: 0,
    }
}

fn set(ids: &[&str]) -> BTreeSet<JobId> {
    ids.iter().map(|s| s.to_string()).collect()
}

fn built(d: &str) -> Built {
    Built {
        digest: d.into(),
        bytes: 1 << 30,
        cost_s: 300.0,
    }
}

#[derive(Clone, Debug)]
enum Op {
    Want(usize, usize),
    Unwant(usize, usize),
    StartBuild(usize),
    StartCopy(usize, usize),
    Progress(usize, u64),
    Commit(usize, u8),
    BuildEnd(usize, bool),
    /// 0: the source's digest; 1: another (a mismatch); 2: the link lost; 3: the source gone; 4: busy on an item.
    CopyEnd(usize, u8),
    /// The runner's `item-free` of the item a busy copy waits on (or of another).
    ItemFree(usize, bool),
    /// The busy runner's link was lost.
    BusyLost(usize),
    /// None: not listed; Some(0): the copy's own digest; Some(n): another.
    Hello(usize, Option<u8>),
    EvictPlanned(usize),
    EvictRefused(usize),
    Evicted(usize),
    RunnerRemoved(usize),
    Restart,
    /// Any event at all on a machine (most are refused).
    Any(usize, u8),
}

fn op() -> impl Strategy<Value = Op> {
    let m = 0usize..4;
    let c = 0usize..CONSUMERS.len();
    prop_oneof![
        (c.clone(), m.clone()).prop_map(|(c, m)| Op::Want(c, m)),
        (c, m.clone()).prop_map(|(c, m)| Op::Unwant(c, m)),
        m.clone().prop_map(Op::StartBuild),
        (m.clone(), 0usize..4).prop_map(|(m, f)| Op::StartCopy(m, f)),
        (m.clone(), 0u64..4).prop_map(|(m, o)| Op::Progress(m, o)),
        (m.clone(), 0u8..2).prop_map(|(m, d)| Op::Commit(m, d)),
        (m.clone(), any::<bool>()).prop_map(|(m, p)| Op::BuildEnd(m, p)),
        (m.clone(), 0u8..5).prop_map(|(m, k)| Op::CopyEnd(m, k)),
        (m.clone(), any::<bool>()).prop_map(|(m, own)| Op::ItemFree(m, own)),
        m.clone().prop_map(Op::BusyLost),
        (m.clone(), proptest::option::of(0u8..3)).prop_map(|(m, h)| Op::Hello(m, h)),
        m.clone().prop_map(Op::EvictPlanned),
        m.clone().prop_map(Op::EvictRefused),
        m.clone().prop_map(Op::Evicted),
        m.clone().prop_map(Op::RunnerRemoved),
        Just(Op::Restart),
        (m, 0u8..16).prop_map(|(m, e)| Op::Any(m, e)),
    ]
}

/// The model fleet: each machine's copy, the jobs that run (job → machine), and the digests builds made.
struct Fleet {
    machines: usize,
    rows: BTreeMap<String, CopyState>,
    jobs: BTreeMap<JobId, String>,
    made: BTreeSet<String>,
    anchor: Option<String>,
    next: u64,
    now: u64,
}

impl Fleet {
    fn new(machines: usize) -> Fleet {
        Fleet {
            machines,
            rows: (0..machines).map(|m| (format!("m{m}"), absent())).collect(),
            jobs: BTreeMap::new(),
            made: BTreeSet::new(),
            anchor: None,
            next: 0,
            now: 1_000,
        }
    }

    fn name(&self, m: usize) -> String {
        format!("m{}", m % self.machines)
    }

    fn row(&self) -> ArtifactRow {
        ArtifactRow {
            digest: self.anchor.clone(),
            ..row()
        }
    }

    /// E applied to machine M's copy, with every invariant of one step checked.
    fn apply(&mut self, m: &str, e: Event) -> Result<(), TestCaseError> {
        self.now += 1;
        let before = self.rows[m].clone();
        let r = transition(&before, &e, &self.row(), m, self.now);
        let Ok((after, effects)) = r else {
            // 9: a refused event changes nothing (the store keeps `before`)
            return Ok(());
        };
        // 7: a restart changes nothing, twice neither
        if e == Event::Restart {
            prop_assert_eq!(&after, &before);
            prop_assert!(effects.is_empty());
        }
        // 7: a hello's listing applied twice gives the same row
        if matches!(e, Event::Held { .. } | Event::NotHeld) {
            let again = transition(&after, &e, &self.row(), m, self.now);
            if let Ok((twice, _)) = again {
                prop_assert_eq!(&twice, &after, "hello twice on {:?}", before);
            }
        }
        for fx in &effects {
            match fx {
                // 8: only the copy's own job is stopped
                Effect::StopJob(j) => prop_assert_eq!(Some(j.as_str()), before.job()),
                Effect::Anchor(b) => {
                    prop_assert!(self.anchor.is_none(), "a second anchor");
                    self.anchor = Some(b.digest.clone());
                }
                Effect::Wake(_) | Effect::SendPins(_) => {}
            }
        }
        // a copy that becomes present or goes wakes its consumers
        let had = before.consumers();
        let settled = matches!(after, CopyState::Present { .. } | CopyState::Gone { .. })
            && !matches!(before, CopyState::Present { .. } | CopyState::Gone { .. });
        if settled && !had.is_empty() {
            prop_assert!(
                effects.contains(&Effect::Wake(had.clone())),
                "{:?} → {:?} woke nobody",
                before,
                after
            );
        }
        // 1: every non-terminal copy has its reason
        match &after {
            CopyState::Wanted { by }
            | CopyState::Building { by, .. }
            | CopyState::Copying { by, .. }
            | CopyState::Busy { by, .. } => prop_assert!(!by.is_empty(), "{:?}", after),
            _ => {}
        }
        if let Some(j) = after.job() {
            prop_assert!(self.jobs.contains_key(j), "{:?} waits on no job", after);
        }
        // 5: a present copy has a digest a build made
        if let CopyState::Present { digest, .. } = &after {
            prop_assert!(digest != BAD, "a mismatched copy is present");
            prop_assert!(self.made.contains(digest), "{} was never made", digest);
        }
        self.rows.insert(m.to_string(), after);
        Ok(())
    }

    fn job(&mut self, m: &str, kind: char) -> JobId {
        self.next += 1;
        let j = format!("{kind}{}", self.next);
        self.jobs.insert(j.clone(), m.to_string());
        j
    }

    fn step(&mut self, op: &Op) -> Result<(), TestCaseError> {
        match *op {
            Op::Want(c, m) => {
                let m = self.name(m);
                self.apply(
                    &m,
                    Event::Want {
                        consumer: CONSUMERS[c].into(),
                    },
                )
            }
            Op::Unwant(c, m) => {
                let m = self.name(m);
                self.apply(
                    &m,
                    Event::Unwant {
                        consumer: CONSUMERS[c].into(),
                    },
                )
            }
            Op::StartBuild(m) => {
                let m = self.name(m);
                if !matches!(self.rows[&m], CopyState::Wanted { .. }) {
                    return Ok(());
                }
                let job = self.job(&m, 'b');
                self.apply(&m, Event::BuildStarted { job })
            }
            Op::StartCopy(m, f) => {
                let (m, from) = (self.name(m), self.name(f));
                let Some(digest) = self.rows[&from].digest().map(str::to_string) else {
                    return Ok(());
                };
                if m == from || !matches!(self.rows[&m], CopyState::Wanted { .. }) {
                    return Ok(());
                }
                let job = self.job(&m, 'k');
                self.apply(
                    &m,
                    Event::CopyStarted {
                        job,
                        from,
                        total: 1 << 30,
                        digest,
                    },
                )
            }
            Op::Progress(m, o) => {
                let m = self.name(m);
                let Some(job) = self.rows[&m].job().map(str::to_string) else {
                    return Ok(());
                };
                self.apply(
                    &m,
                    Event::CopyProgress {
                        job,
                        offset: o << 20,
                    },
                )
            }
            Op::Commit(m, d) => {
                let m = self.name(m);
                let digest = format!("sha256:d{m}{d}{}", self.next);
                self.made.insert(digest.clone());
                self.apply(
                    &m,
                    Event::Committed {
                        built: built(&digest),
                    },
                )
            }
            Op::BuildEnd(m, passed) => {
                let m = self.name(m);
                // a build's end: never a copy job's
                if matches!(self.rows[&m], CopyState::Copying { .. }) {
                    return Ok(());
                }
                let Some(job) = self.rows[&m].job().map(str::to_string) else {
                    return Ok(());
                };
                self.apply(
                    &m,
                    Event::BuildEnded {
                        job: job.clone(),
                        passed,
                    },
                )?;
                self.jobs.remove(&job);
                Ok(())
            }
            Op::CopyEnd(m, k) => {
                let m = self.name(m);
                let (job, want) = match &self.rows[&m] {
                    CopyState::Copying { job, digest, .. } => (job.clone(), Some(digest.clone())),
                    CopyState::Stopping { job, expect, .. } => (job.clone(), expect.clone()),
                    _ => return Ok(()),
                };
                let result = match (k, want) {
                    (0, Some(d)) => Ok(d),
                    (0 | 1, _) => Ok(BAD.to_string()),
                    (2, _) => Err(CopyFailure::LinkLost),
                    (4, _) => Err(CopyFailure::Busy {
                        item: BUSY_ITEM.into(),
                        runner: m.clone(),
                    }),
                    _ => Err(CopyFailure::SourceGone),
                };
                // a copy nobody wants any more (`Stopping`) ends `Gone` whatever the end was
                let copying = matches!(self.rows[&m], CopyState::Copying { .. });
                self.apply(
                    &m,
                    Event::CopyEnded {
                        job: job.clone(),
                        result,
                    },
                )?;
                if k == 4 && copying {
                    prop_assert!(
                        matches!(self.rows[&m], CopyState::Busy { .. }),
                        "a busy end left {:?}",
                        self.rows[&m]
                    );
                }
                self.jobs.remove(&job);
                Ok(())
            }
            // a busy copy is asked again exactly once, by its item's `item-free`: a free of another item changes
            // nothing, a second free of the same one finds the copy `Wanted` and is refused
            Op::ItemFree(m, own) => {
                let m = self.name(m);
                let item = if own { BUSY_ITEM } else { "other" }.to_string();
                let before = self.rows[&m].clone();
                self.apply(&m, Event::ItemFree { item: item.clone() })?;
                if let CopyState::Busy { by, .. } = &before
                    && own
                {
                    prop_assert_eq!(&self.rows[&m], &CopyState::Wanted { by: by.clone() });
                    let again = transition(
                        &self.rows[&m],
                        &Event::ItemFree { item },
                        &self.row(),
                        &m,
                        self.now,
                    );
                    prop_assert!(again.is_err(), "a second item-free asked again");
                } else {
                    prop_assert_eq!(&self.rows[&m], &before);
                }
                Ok(())
            }
            // a lost link ends a busy copy typed, with its consumers woken
            Op::BusyLost(m) => {
                let m = self.name(m);
                let before = self.rows[&m].clone();
                self.apply(&m, Event::BusyLost)?;
                if matches!(before, CopyState::Busy { .. }) {
                    prop_assert!(
                        matches!(
                            &self.rows[&m],
                            CopyState::Gone {
                                why: GoneWhy::CopyFailed {
                                    why: CopyFailure::LinkLost,
                                    ..
                                },
                                ..
                            }
                        ),
                        "{:?}",
                        self.rows[&m]
                    );
                } else {
                    prop_assert_eq!(&self.rows[&m], &before);
                }
                Ok(())
            }
            Op::Hello(m, h) => {
                let m = self.name(m);
                let e = match (h, self.rows[&m].digest()) {
                    (None, _) => Event::NotHeld,
                    (Some(0), Some(d)) => Event::Held { digest: d.into() },
                    (Some(_), _) => {
                        let digest = format!("sha256:h{m}{}", self.next);
                        self.made.insert(digest.clone());
                        Event::Held { digest }
                    }
                };
                self.apply(&m, e)
            }
            Op::EvictPlanned(m) => {
                let m = self.name(m);
                self.apply(&m, Event::EvictPlanned { why: Why::Quota })
            }
            Op::EvictRefused(m) => {
                let m = self.name(m);
                self.apply(
                    &m,
                    Event::EvictRefused {
                        why: "pinned".into(),
                    },
                )
            }
            Op::Evicted(m) => {
                let m = self.name(m);
                self.apply(&m, Event::Evicted { why: Why::Quota })
            }
            Op::RunnerRemoved(m) => {
                let m = self.name(m);
                self.apply(&m, Event::RunnerRemoved)?;
                // its jobs end with it
                self.jobs.retain(|_, on| *on != m);
                Ok(())
            }
            Op::Restart => {
                let names: Vec<String> = self.rows.keys().cloned().collect();
                for m in names {
                    let s = self.rows[&m].clone();
                    let step = on_restart(&s);
                    prop_assert_eq!(on_restart(&s), step.clone(), "restart twice");
                    if let RestartStep::CheckJob(j) = &step {
                        prop_assert_eq!(Some(j.as_str()), s.job());
                    }
                    self.apply(&m, Event::Restart)?;
                    self.apply(&m, Event::Restart)?;
                    // a busy copy waits on a frame that no store kept: the host ends it typed
                    prop_assert_eq!(
                        step == RestartStep::EndBusy,
                        matches!(s, CopyState::Busy { .. }),
                        "only a busy copy ends at a restart"
                    );
                    if step == RestartStep::EndBusy {
                        self.apply(&m, Event::BusyLost)?;
                        prop_assert!(self.rows[&m].terminal(), "{:?}", self.rows[&m]);
                    }
                }
                Ok(())
            }
            Op::Any(m, e) => {
                let m = self.name(m);
                let mut e = any_event(e, self.rows[&m].job());
                // a want or a commit made here is a fact the model keeps
                if let Event::Committed { built } = &e {
                    self.made.insert(built.digest.clone());
                }
                // a job a copy starts is that machine's own (a build job's id names its machine)
                if let Event::BuildStarted { job } | Event::CopyStarted { job, .. } = &mut e {
                    job.push_str(&m);
                    self.jobs.insert(job.clone(), m.clone());
                }
                self.apply(&m, e)
            }
        }
    }

    /// 6: every consumer leaves and every job ends; then no copy waits on a consumer or a job.
    fn drain(&mut self) -> Result<(), TestCaseError> {
        let names: Vec<String> = self.rows.keys().cloned().collect();
        for m in &names {
            // the named consumers and `any_event`'s own
            for c in CONSUMERS.iter().copied().chain(["c9"]) {
                self.apply(m, Event::Unwant { consumer: c.into() })?;
            }
        }
        for m in &names {
            for _ in 0..3 {
                match self.rows[m].clone() {
                    CopyState::Building { job, .. } => {
                        self.apply(m, Event::BuildEnded { job, passed: false })?
                    }
                    CopyState::Copying { job, .. } | CopyState::Stopping { job, .. } => {
                        let e = if job.starts_with('b') {
                            Event::BuildEnded { job, passed: false }
                        } else {
                            Event::CopyEnded {
                                job,
                                result: Err(CopyFailure::Stopped),
                            }
                        };
                        self.apply(m, e)?
                    }
                    _ => {}
                }
            }
            let s = &self.rows[m];
            prop_assert!(
                matches!(
                    s,
                    CopyState::Present { .. } | CopyState::Gone { .. } | CopyState::Evicting { .. }
                ),
                "{} still waits: {:?}",
                m,
                s
            );
            prop_assert!(s.consumers().is_empty(), "{} keeps consumers: {:?}", m, s);
        }
        Ok(())
    }
}

/// Event number N of every kind, for a copy whose job is JOB (a job of its own, or another).
fn any_event(n: u8, job: Option<&str>) -> Event {
    let own = job.unwrap_or("x0").to_string();
    match n {
        0 => Event::Want {
            consumer: "c9".into(),
        },
        1 => Event::Unwant {
            consumer: "c9".into(),
        },
        2 => Event::BuildStarted { job: "bx".into() },
        3 => Event::BuildEnded {
            job: "other".into(),
            passed: true,
        },
        4 => Event::CopyStarted {
            job: "kx".into(),
            from: "m9".into(),
            total: 9,
            digest: "sha256:x".into(),
        },
        5 => Event::CopyProgress {
            job: own,
            offset: 1,
        },
        6 => Event::CopyEnded {
            job: "other".into(),
            result: Ok("sha256:x".into()),
        },
        7 => Event::Committed {
            built: built("sha256:any"),
        },
        8 => Event::Held {
            digest: "sha256:any".into(),
        },
        9 => Event::NotHeld,
        10 => Event::EvictPlanned { why: Why::Step(1) },
        11 => Event::EvictRefused { why: "x".into() },
        12 => Event::Evicted { why: Why::Age },
        13 => Event::RunnerRemoved,
        14 => Event::Restart,
        _ => Event::CopyProgress {
            job: "other".into(),
            offset: 7,
        },
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 10_000, ..ProptestConfig::default() })]

    #[test]
    fn random_events_with_restarts_keep_the_invariants(
        machines in 2usize..=4,
        ops in proptest::collection::vec(op(), 0..200),
    ) {
        let mut f = Fleet::new(machines);
        // the anchor any digest a hello lists is one a build made
        f.made.insert("sha256:any".into());
        f.made.insert("sha256:x".into());
        for o in &ops {
            f.step(o)?;
        }
        f.drain()?;
    }
}

/// One state of each kind, as the table's rows read them: consumer `c1`, job `j1`, digest `d1`.
fn states() -> Vec<CopyState> {
    vec![
        CopyState::Wanted { by: set(&["c1"]) },
        CopyState::Building {
            job: "j1".into(),
            by: set(&["c1"]),
        },
        CopyState::Copying {
            job: "j1".into(),
            from: "m1".into(),
            offset: 0,
            total: 10,
            digest: "d1".into(),
            by: set(&["c1"]),
        },
        CopyState::Busy {
            job: "j1".into(),
            item: "i1".into(),
            runner: "m1".into(),
            by: set(&["c1"]),
        },
        CopyState::Present {
            since: 1,
            verified: 1,
            digest: "d1".into(),
            suspect: None,
        },
        CopyState::Evicting {
            why: Why::Quota,
            since: 1,
            digest: "d1".into(),
            wanted: set(&[]),
            suspect: None,
        },
        CopyState::Stopping {
            job: "j1".into(),
            wanted: set(&[]),
            expect: Some("d1".into()),
            made: None,
        },
        CopyState::Gone {
            why: GoneWhy::Unwanted,
            at: 1,
        },
    ]
}

/// Every event the table names, with a name for the table: its own job `j1`, or another `j9`.
fn events() -> Vec<(&'static str, Event)> {
    vec![
        (
            "want",
            Event::Want {
                consumer: "c2".into(),
            },
        ),
        (
            "unwant-last",
            Event::Unwant {
                consumer: "c1".into(),
            },
        ),
        ("build-started", Event::BuildStarted { job: "j2".into() }),
        (
            "build-ended-pass",
            Event::BuildEnded {
                job: "j1".into(),
                passed: true,
            },
        ),
        (
            "build-ended-fail",
            Event::BuildEnded {
                job: "j1".into(),
                passed: false,
            },
        ),
        (
            "build-ended-other",
            Event::BuildEnded {
                job: "j9".into(),
                passed: true,
            },
        ),
        (
            "copy-started",
            Event::CopyStarted {
                job: "j2".into(),
                from: "m1".into(),
                total: 10,
                digest: "d1".into(),
            },
        ),
        (
            "copy-progress",
            Event::CopyProgress {
                job: "j1".into(),
                offset: 5,
            },
        ),
        (
            "copy-progress-other",
            Event::CopyProgress {
                job: "j9".into(),
                offset: 5,
            },
        ),
        (
            "copy-ended-ok",
            Event::CopyEnded {
                job: "j1".into(),
                result: Ok("d1".into()),
            },
        ),
        (
            "copy-ended-mismatch",
            Event::CopyEnded {
                job: "j1".into(),
                result: Ok("d2".into()),
            },
        ),
        (
            "copy-ended-failed",
            Event::CopyEnded {
                job: "j1".into(),
                result: Err(CopyFailure::LinkLost),
            },
        ),
        (
            "copy-ended-other",
            Event::CopyEnded {
                job: "j9".into(),
                result: Ok("d1".into()),
            },
        ),
        ("committed", Event::Committed { built: built("d1") }),
        ("committed-other", Event::Committed { built: built("d2") }),
        (
            "held",
            Event::Held {
                digest: "d1".into(),
            },
        ),
        (
            "held-other",
            Event::Held {
                digest: "d2".into(),
            },
        ),
        ("not-held", Event::NotHeld),
        ("evict-planned", Event::EvictPlanned { why: Why::Quota }),
        (
            "evict-refused",
            Event::EvictRefused {
                why: "pinned".into(),
            },
        ),
        ("evicted", Event::Evicted { why: Why::Quota }),
        (
            "source-mismatch",
            Event::SourceMismatch { got: "d2".into() },
        ),
        ("runner-removed", Event::RunnerRemoved),
        (
            "copy-ended-busy",
            Event::CopyEnded {
                job: "j1".into(),
                result: Err(CopyFailure::Busy {
                    item: "i1".into(),
                    runner: "m1".into(),
                }),
            },
        ),
        ("item-free", Event::ItemFree { item: "i1".into() }),
        ("busy-lost", Event::BusyLost),
        ("restart", Event::Restart),
    ]
}

/// The table (spec §5.4, with this design's rows): the next state's name for STATE and EVENT, or none (refused).
fn table(state: &str, event: &str) -> Option<&'static str> {
    let same = |s: &str| -> &'static str {
        match s {
            "wanted" => "wanted",
            "building" => "building",
            "copying" => "copying",
            "busy" => "busy",
            "present" => "present",
            "evicting" => "evicting",
            "stopping" => "stopping",
            _ => "gone",
        }
    };
    Some(match (state, event) {
        (_, "restart") => same(state),
        ("gone", "runner-removed") => return None,
        (_, "runner-removed") => "gone",
        ("wanted", "want") => "wanted",
        ("wanted", "unwant-last") => "gone",
        ("wanted", "build-started") => "building",
        ("wanted", "copy-started") => "copying",
        ("wanted", "held" | "held-other" | "committed" | "committed-other") => "present",
        ("wanted", "not-held") => "wanted",
        ("building", "want" | "not-held") => "building",
        ("building", "unwant-last") => "stopping",
        ("building", "build-ended-pass" | "build-ended-fail") => "gone",
        ("building", "held" | "held-other" | "committed" | "committed-other") => "present",
        ("copying", "want" | "not-held" | "copy-progress") => "copying",
        ("copying", "unwant-last") => "stopping",
        ("copying", "copy-ended-ok" | "committed" | "held" | "held-other") => "present",
        ("copying", "copy-ended-mismatch" | "copy-ended-failed" | "committed-other") => "gone",
        // the runner's listing is the truth: another digest is the copy's content now (a hello twice gives one row)
        (
            "present",
            "want" | "unwant-last" | "held" | "held-other" | "committed" | "committed-other",
        ) => "present",
        ("present", "evict-planned") => "evicting",
        // a copy from here gave another digest: the copy is marked, never moved
        ("present", "source-mismatch") => "present",
        ("evicting", "source-mismatch") => "evicting",
        ("present", "not-held" | "evicted") => "gone",
        ("evicting", "want" | "unwant-last" | "evict-planned") => "evicting",
        ("evicting", "evict-refused" | "held" | "held-other") => "present",
        ("evicting", "evicted" | "not-held") => "gone",
        ("stopping", "want" | "unwant-last" | "not-held" | "copy-progress") => "stopping",
        ("stopping", "committed" | "committed-other" | "held" | "held-other") => "stopping",
        // nothing was made: the row ends; a copy that ended with the digest it expected is present
        (
            "stopping",
            "build-ended-pass" | "build-ended-fail" | "copy-ended-mismatch" | "copy-ended-failed",
        ) => "gone",
        ("stopping", "copy-ended-ok") => "present",
        ("gone", "want") => "wanted",
        ("gone", "held" | "held-other" | "committed" | "committed-other") => "present",
        ("gone", "unwant-last" | "not-held") => "gone",
        // a copy told busy waits on the runner's `item-free` of its item (one event, asks again once); a lost link or a
        // restart ends it typed; the runner's own word (a listing, a commit) still settles it
        ("copying", "copy-ended-busy") => "busy",
        ("stopping", "copy-ended-busy") => "gone",
        ("busy", "want" | "not-held") => "busy",
        ("busy", "unwant-last" | "busy-lost") => "gone",
        ("busy", "item-free") => "wanted",
        ("busy", "held" | "held-other" | "committed" | "committed-other") => "present",
        _ => return None,
    })
}

#[test]
fn every_state_event_pair_matches_the_table() {
    // [D] pure: all pairs; a refused one changes nothing (the caller keeps the state it had)
    let a = row();
    for s in states() {
        for (name, e) in events() {
            let got = transition(&s, &e, &a, "m0", 50);
            match (table(s.name(), name), got) {
                (Some(want), Ok((next, _))) => {
                    assert_eq!(next.name(), want, "{} + {name}", s.name())
                }
                (None, Err(err)) => {
                    assert_eq!(err.kind(), villa::Kind::Refused, "{} + {name}", s.name())
                }
                (Some(want), Err(err)) => {
                    panic!(
                        "{} + {name}: refused ({err}), the table says {want}",
                        s.name()
                    )
                }
                (None, Ok((next, _))) => {
                    panic!(
                        "{} + {name}: {}, the table refuses it",
                        s.name(),
                        next.name()
                    )
                }
            }
        }
    }
}

#[test]
fn runner_removed_ends_every_non_terminal_state() {
    // [D] pure: every non-terminal copy is gone with its runner, its job stopped and its consumers woken
    for s in states().into_iter().filter(|s| !s.terminal()) {
        let (next, fx) = transition(&s, &Event::RunnerRemoved, &row(), "m0", 9).unwrap();
        assert_eq!(
            next,
            CopyState::Gone {
                why: GoneWhy::RunnerRemoved,
                at: 9
            },
            "from {}",
            s.name()
        );
        if let Some(j) = s.job() {
            assert!(fx.contains(&Effect::StopJob(j.into())), "from {}", s.name());
        }
        if !s.consumers().is_empty() {
            assert!(
                fx.contains(&Effect::Wake(s.consumers())),
                "from {}",
                s.name()
            );
        }
    }
}

#[test]
fn unwant_of_the_last_consumer_stops_then_ends() {
    // [D] pure: a build for nobody is stopped; the copy ends only with the job's end
    let a = row();
    let building = CopyState::Building {
        job: "j1".into(),
        by: set(&["c1", "c2"]),
    };
    let unwant = |c: &str| Event::Unwant { consumer: c.into() };
    let (s, fx) = transition(&building, &unwant("c2"), &a, "m0", 10).unwrap();
    assert_eq!(
        s,
        CopyState::Building {
            job: "j1".into(),
            by: set(&["c1"])
        }
    );
    assert!(fx.is_empty(), "one consumer left: {fx:?}");
    let (s, fx) = transition(&s, &unwant("c1"), &a, "m0", 11).unwrap();
    assert_eq!(
        s,
        CopyState::Stopping {
            job: "j1".into(),
            wanted: set(&[]),
            expect: None,
            made: None
        }
    );
    assert_eq!(fx, vec![Effect::StopJob("j1".into())]);
    // a want meanwhile is kept, and no way starts
    let (s, fx) = transition(
        &s,
        &Event::Want {
            consumer: "c3".into(),
        },
        &a,
        "m0",
        12,
    )
    .unwrap();
    assert_eq!(s.consumers(), set(&["c3"]));
    assert!(fx.is_empty());
    // the job's end ends the row and wakes the kept want, which gets a new life at the next tick
    let (s, fx) = transition(
        &s,
        &Event::BuildEnded {
            job: "j1".into(),
            passed: false,
        },
        &a,
        "m0",
        13,
    )
    .unwrap();
    assert_eq!(
        s,
        CopyState::Gone {
            why: GoneWhy::Unwanted,
            at: 13
        }
    );
    assert_eq!(fx, vec![Effect::Wake(set(&["c3"]))]);
    // a copy stopped the same way ends with the copy's end
    let copying = CopyState::Copying {
        job: "k1".into(),
        from: "m1".into(),
        offset: 4,
        total: 10,
        digest: "d1".into(),
        by: set(&["c1"]),
    };
    let (s, _) = transition(&copying, &unwant("c1"), &a, "m0", 20).unwrap();
    assert!(matches!(s, CopyState::Stopping { .. }), "{s:?}");
    let (s, _) = transition(
        &s,
        &Event::CopyEnded {
            job: "k1".into(),
            result: Err(CopyFailure::Stopped),
        },
        &a,
        "m0",
        21,
    )
    .unwrap();
    assert_eq!(
        s,
        CopyState::Gone {
            why: GoneWhy::Unwanted,
            at: 21
        }
    );
}

#[test]
fn a_want_while_evicting_is_kept_and_served_after() {
    // [D] pure: the want is kept and its pin sent; a refused removal keeps the copy for it, a done one wakes it to replan
    let a = row();
    let present = CopyState::Present {
        since: 1,
        verified: 1,
        digest: "d1".into(),
        suspect: None,
    };
    let (evicting, _) = transition(
        &present,
        &Event::EvictPlanned { why: Why::Step(1) },
        &a,
        "m0",
        5,
    )
    .unwrap();
    let (s, fx) = transition(
        &evicting,
        &Event::Want {
            consumer: "c1".into(),
        },
        &a,
        "m0",
        6,
    )
    .unwrap();
    assert_eq!(
        s,
        CopyState::Evicting {
            why: Why::Step(1),
            since: 1,
            digest: "d1".into(),
            wanted: set(&["c1"]),
            suspect: None,
        }
    );
    assert_eq!(fx, vec![Effect::SendPins("m0".into())]);
    // refused: present again, for the consumer that wants it
    let (kept, fx) = transition(
        &s,
        &Event::EvictRefused {
            why: "a queued pin".into(),
        },
        &a,
        "m0",
        7,
    )
    .unwrap();
    assert_eq!(
        kept,
        CopyState::Present {
            since: 1,
            verified: 7,
            digest: "d1".into(),
            suspect: None,
        }
    );
    assert_eq!(fx, vec![Effect::Wake(set(&["c1"]))]);
    // done: gone, and the consumer replans
    let (gone, fx) = transition(&s, &Event::Evicted { why: Why::Step(1) }, &a, "m0", 8).unwrap();
    assert_eq!(
        gone,
        CopyState::Gone {
            why: GoneWhy::Evicted(Why::Step(1)),
            at: 8
        }
    );
    assert_eq!(fx, vec![Effect::Wake(set(&["c1"]))]);
}

#[test]
fn a_suspect_mark_stays_with_the_content_and_a_restart() {
    // [D] pure (manager's ruling, 2026-12-08: the suspect mark is the store's, through `transition`): a copy whose copy
    // to another machine gave another digest is marked; the mark stays through a restart, a hello with the same digest
    // and a refused eviction, and goes with new content
    let a = row();
    let present = CopyState::Present {
        since: 1,
        verified: 1,
        digest: "d1".into(),
        suspect: None,
    };
    let mismatch = Event::SourceMismatch { got: "d2".into() };
    let (marked, fx) = transition(&present, &mismatch, &a, "m1", 5).unwrap();
    assert!(marked.suspect(), "{marked:?}");
    assert!(fx.is_empty());
    assert_eq!(on_restart(&marked), RestartStep::Keep);
    let (s, _) = transition(&marked, &Event::Restart, &a, "m1", 6).unwrap();
    assert!(s.suspect(), "a restart keeps it");
    let held = |d: &str| Event::Held { digest: d.into() };
    let (s, _) = transition(&s, &held("d1"), &a, "m1", 7).unwrap();
    assert!(s.suspect(), "the same content keeps it");
    let (s, _) = transition(&s, &Event::EvictPlanned { why: Why::Quota }, &a, "m1", 8).unwrap();
    assert!(s.suspect(), "planned: {s:?}");
    let refused = Event::EvictRefused {
        why: "pinned".into(),
    };
    let (s, _) = transition(&s, &refused, &a, "m1", 9).unwrap();
    assert!(s.suspect(), "refused: {s:?}");
    let (s, _) = transition(&s, &held("d3"), &a, "m1", 10).unwrap();
    assert!(!s.suspect(), "new content: {s:?}");
    // only a copy that is there may be marked
    assert!(transition(&absent(), &mismatch, &a, "m1", 11).is_err());
}
