//! test-pattern: property (proptest) over `forseti::room` with the real controller. A model of the hub (a queue, the
//! rooms) and of runners (jobs with a growth curve, other programs that take memory) is driven by random ops; each
//! runner's `state` frames come from `forseti::control::step`, and each start goes through `room::may_start`. After every
//! look of the hub the invariants of the kept room are checked against what that look saw. No real time: the model's
//! clock is a number of ms.

use std::collections::{BTreeMap, BTreeSet};

use forseti::ceiling::{self, Mode};
use forseti::control::{
    Action, Claim, Ctl, Event, Facts, KeyEstimate, Next, Pressure, Push, Running, StateFrame,
    Targets, WhenEmpty, claim, fits, step,
};
use forseti::model::{JobId, MachineRole, Priority};
use forseti::room::{self, Ask, Change, Kept, Lacks, Offer, Room, Seat, Waiter};
use forseti::sizing::SizingSettings;
use proptest::prelude::*;
use proptest::test_runner::{TestCaseError, TestRunner};

const MEM_TOTAL: u64 = 32_768;
const FLOOR: u64 = 1536;
const RESERVE: u64 = 1024;
const WINDOW_MS: u64 = 2000;

#[derive(Clone, Debug)]
struct Job {
    id: JobId,
    prio: u8,
    /// The `mem_p95` of its history; none: it has none.
    p95: Option<u64>,
    /// What this run takes at its end: it can be under or over the estimate.
    top: u64,
    wall_ms: u64,
    run_ms: u64,
    /// The runners that could take it.
    on: Vec<usize>,
    /// A look read its memory.
    read: bool,
}

impl Job {
    fn need(&self) -> u64 {
        let t = (self.run_ms as f64 / self.wall_ms as f64).min(1.0);
        (self.top as f64 * t.sqrt()) as u64
    }

    fn est(&self) -> KeyEstimate {
        KeyEstimate {
            mem_p95_mib: self.p95,
            mem_usual_mib: None,
            wall_p50_s: Some(self.wall_ms as f64 / 1000.0),
            wall_p95_s: Some(self.wall_ms as f64 / 1000.0),
            cpu_p50: None,
            par_peak: Some(2),
            protected: false,
        }
    }
}

/// A job that acts in place on a runner's machine: the runner does not know it.
#[derive(Clone, Debug)]
struct InPlace {
    job: Job,
    server: bool,
}

struct Node {
    name: String,
    ctl: Ctl,
    /// What other programs hold, MiB.
    others: u64,
    /// The memory of a job that ends comes back one window late.
    lags: bool,
    /// What the jobs that ended in this window still hold, MiB.
    late: u64,
    running: Vec<Job>,
    in_place: Vec<InPlace>,
    /// False: a platform that measures no job.
    measures: bool,
    /// The frame it made last, and the one the hub has read.
    made: Option<StateFrame>,
    heard: Option<StateFrame>,
    /// A job took its standing pull: it asks again with its next frame.
    taken: bool,
    /// The next job offered here is refused: this much more goes to other programs before the offer arrives.
    refuses: Option<u64>,
    /// The jobs refused here: the hub offers one again when the free memory covers its need.
    refused: Vec<JobId>,
}

/// How often each state that the tests must reach was reached.
#[derive(Clone, Copy, Debug, Default)]
struct Reached {
    kept_started: u32,
    handover: u32,
    passed: u32,
    back: u32,
    beside: u32,
    refused: u32,
}

impl Reached {
    fn add(&mut self, o: Reached) {
        self.kept_started += o.kept_started;
        self.handover += o.handover;
        self.passed += o.passed;
        self.back += o.back;
        self.beside += o.beside;
        self.refused += o.refused;
    }
}

struct World {
    now: u64,
    nodes: Vec<Node>,
    queue: Vec<Job>,
    rooms: BTreeMap<String, Room>,
    settings: SizingSettings,
    targets: Targets,
    next: u32,
    /// The hub reads no new frame.
    deaf: bool,
    reached: Reached,
    /// The order in which jobs started.
    started: Vec<(JobId, u64)>,
    /// The actions of the runners on running jobs.
    acted: Vec<Action>,
}

fn name(i: usize) -> String {
    format!("r{i}")
}

fn waiter_of(j: &Job) -> Waiter {
    Waiter {
        job: j.id.clone(),
        priority: Priority::from_number(j.prio),
        offers: j
            .on
            .iter()
            .map(|i| Offer {
                runner: name(*i),
                est: j.est(),
                min_mib: 0,
                disk_short: None,
                end_s: j.wall_ms as f64 / 1000.0,
            })
            .collect(),
    }
}

impl World {
    fn new(runners: usize) -> World {
        let settings = SizingSettings {
            dedicated_reserve_mib: RESERVE,
            ..SizingSettings::default()
        };
        let mut w = World {
            now: 1_000_000,
            nodes: (0..runners)
                .map(|i| Node {
                    name: name(i),
                    ctl: Ctl::start(&blank()),
                    others: 2048,
                    lags: false,
                    late: 0,
                    running: vec![],
                    in_place: vec![],
                    measures: true,
                    made: None,
                    heard: None,
                    taken: false,
                    refuses: None,
                    refused: vec![],
                })
                .collect(),
            queue: vec![],
            rooms: BTreeMap::new(),
            settings,
            targets: Targets::default(),
            next: 0,
            deaf: false,
            reached: Reached::default(),
            started: vec![],
            acted: vec![],
        };
        for i in 0..runners {
            let f = w.facts(i);
            w.nodes[i].ctl = Ctl::start(&f);
        }
        w
    }

    fn job(&mut self, prio: u8, p95: Option<u64>, top: u64, wall_s: u64, on: &[usize]) -> Job {
        self.next += 1;
        Job {
            id: JobId(format!("j{}", self.next)),
            prio,
            p95,
            top,
            wall_ms: wall_s * 1000,
            run_ms: 0,
            on: on.to_vec(),
            read: false,
        }
    }

    /// The most that runner I can have for jobs with none of ours there. A machine never has less than no memory free:
    /// what the programs and jobs hold over its total is in swap.
    fn empty(&self, i: usize) -> i64 {
        let n = &self.nodes[i];
        let ours: u64 = n.in_place.iter().map(|p| p.job.need()).sum();
        MEM_TOTAL.saturating_sub(n.others + ours) as i64 - RESERVE as i64
    }

    fn facts(&self, i: usize) -> Facts {
        let n = &self.nodes[i];
        let held: u64 = n.running.iter().map(Job::need).sum();
        let here: u64 = n.in_place.iter().map(|p| p.job.need()).sum();
        // what the jobs need over the memory of the machine is in swap: a look measures only what is resident
        let mut left = MEM_TOTAL.saturating_sub(n.others + n.late + here);
        let resident: Vec<u64> = n
            .running
            .iter()
            .map(|j| {
                let mib = j.need().min(left);
                left -= mib;
                mib
            })
            .collect();
        let waiting = self.queue.iter().any(|j| {
            j.on.contains(&i)
                && !matches!(
                    self.rooms.get(&n.name).and_then(|r| r.passed.get(&j.id)),
                    Some(Lacks::Ceiling { .. })
                )
        });
        Facts {
            now_ms: self.now,
            avail_mib: MEM_TOTAL.saturating_sub(n.others + n.late + held + here),
            floor_mib: FLOOR,
            ceiling_mib: ceiling::machine(MEM_TOTAL, FLOOR, MachineRole::Dedicated, &self.settings),
            waiting,
            running: n
                .running
                .iter()
                .zip(resident)
                .map(|(j, resident)| Running {
                    job: j.id.clone(),
                    priority: Priority::from_number(j.prio),
                    need_mib: if j.read { j.need() } else { j.top },
                    current_mib: j.need(),
                    peak_mib: j.need(),
                    est: j.est(),
                    elapsed_s: j.run_ms as f64 / 1000.0,
                    acted: 0,
                    slowed: false,
                    frozen_since_ms: None,
                    tokens: 1,
                    freezes: 0,
                    cool_until_ms: 0,
                    frozen_signal: None,
                    swap_mib: 0,
                    push: Push::Can,
                    may_swap: true,
                    test_job: false,
                    shares_lock: false,
                    held: false,
                    read_mib: if j.read && n.measures { resident } else { 0 },
                })
                .collect(),
            refused: !n.refused.is_empty(),
            ..blank()
        }
    }

    /// Runner I takes event E: its frame goes to the hub.
    fn runner_step(&mut self, i: usize, e: Event) -> Result<(), TestCaseError> {
        let f = self.facts(i);
        self.stepped(i, f, e)
    }

    /// Runner I refuses JOB at its offer, as when other programs took MORE MiB between its frame and the offer: the
    /// controller steps once with JOB as the pulled job, and the runner keeps nothing of it.
    fn refuse(&mut self, i: usize, job: &Job, more: u64) -> Result<(), TestCaseError> {
        self.reached.refused += 1;
        let n = &mut self.nodes[i];
        n.others += more;
        if !n.refused.contains(&job.id) {
            n.refused.push(job.id.clone());
        }
        let mut f = self.facts(i);
        f.next = Some(Next {
            job: job.id.clone(),
            est: job.est(),
            min_mib: 0,
        });
        self.stepped(i, f, Event::JobWaiting)
    }

    fn stepped(&mut self, i: usize, f: Facts, e: Event) -> Result<(), TestCaseError> {
        let (ctl, acts) = step(&self.nodes[i].ctl, &f, &e, &self.targets, &self.settings);
        let empty = self.empty(i);
        let n = &mut self.nodes[i];
        n.ctl = ctl;
        for a in acts {
            match a {
                Action::Send(frame) => {
                    if let Some(w) = frame.when_empty {
                        prop_assert!(
                            w.free_mib <= empty,
                            "free when empty {} is over the empty runner's {empty}: our own jobs raised it",
                            w.free_mib
                        );
                    }
                    n.made = Some(frame);
                    n.taken = false;
                }
                Action::Freeze { .. } | Action::Shed { .. } | Action::KillPresent { .. } => {
                    self.acted.push(a);
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn seats(&self) -> BTreeMap<String, Seat> {
        self.nodes
            .iter()
            .filter_map(|n| {
                let frame = n.heard.clone()?;
                let pull_mib = (!n.taken && frame.takes_pulls()).then_some(frame.free_for_jobs_mib);
                Some((
                    n.name.clone(),
                    Seat {
                        frame,
                        pull_mib,
                        running: n.running.iter().map(|j| j.id.clone()).collect(),
                        in_place: n.in_place.iter().any(|p| !p.server),
                        ends: vec![],
                    },
                ))
            })
            .collect()
    }

    /// The waiting jobs in the order of the queue: the more urgent first, then the older.
    fn order(&self) -> Vec<Job> {
        let mut q = self.queue.clone();
        q.sort_by_key(|j| j.prio);
        q
    }

    /// One look of the hub's one writer, checked.
    fn look(&mut self) -> Result<(), TestCaseError> {
        let seats = self.seats();
        let waiters: Vec<Waiter> = self.order().iter().map(waiter_of).collect();
        let (rooms, changes) = room::step(
            &self.rooms,
            room::Event::Look {
                seats: &seats,
                waiters: &waiters,
            },
            self.now / 1000,
        );
        self.check(&seats, &rooms, &changes)?;
        self.rooms = rooms;
        Ok(())
    }

    fn check(
        &mut self,
        seats: &BTreeMap<String, Seat>,
        rooms: &BTreeMap<String, Room>,
        changes: &[Change],
    ) -> Result<(), TestCaseError> {
        for c in changes {
            match c {
                Change::Back { .. } => self.reached.back += 1,
                Change::Passed { runner, job, lacks } => {
                    self.reached.passed += 1;
                    if matches!(lacks, Lacks::Memory { .. }) {
                        let w = seats[runner].frame.when_empty;
                        prop_assert!(
                            w.is_some_and(|w| w.settled),
                            "I12: {job} passed for memory on a runner that is not settled: {w:?}"
                        );
                        prop_assert!(
                            !seats[runner].in_place,
                            "I12: {job}: a job acts in place there"
                        );
                    }
                }
                _ => {}
            }
        }
        let mut holds = BTreeSet::new();
        for (runner, room) in rooms {
            if let Some(k) = &room.kept {
                prop_assert!(
                    holds.insert(k.job.clone()),
                    "I9: {} keeps room twice",
                    k.job
                );
                prop_assert!(
                    !room.passed.contains_key(&k.job),
                    "{} is passed and kept",
                    k.job
                );
                prop_assert!(
                    seats.contains_key(runner),
                    "{runner} is gone and keeps room"
                );
            }
        }
        for (runner, seat) in seats {
            let room = rooms.get(runner).cloned().unwrap_or_default();
            let free = seat.pull_mib.unwrap_or(seat.frame.free_for_jobs_mib);
            let frame = if seat.running.is_empty() {
                seat.frame.clone()
            } else {
                seat.frame.beside_a_job()
            };
            let order = self.order();
            let could = order.iter().filter(|j| {
                j.on.iter().any(|i| name(*i) == *runner) && !room.passed.contains_key(&j.id)
            });
            // I11: what fits the empty runner by its figures is not passed there
            for (job, lacks) in &room.passed {
                let Some(j) = self.queue.iter().find(|j| j.id == *job) else {
                    continue;
                };
                if let (Lacks::Memory { .. }, Some(w)) = (lacks, seat.frame.when_empty) {
                    let mut empty = seat.frame.clone();
                    empty.need_mib = 0;
                    empty.terms.owed_mib = 0;
                    prop_assert!(
                        fits(&j.est(), 0, &empty, w.free_mib).is_err(),
                        "I11: {job} fits the empty {runner} ({} MiB) and is passed",
                        w.free_mib
                    );
                }
            }
            // I8: the first job that the runner could take and that has no room elsewhere keeps room when it does not fit
            let elsewhere: BTreeSet<&JobId> = rooms
                .iter()
                .filter(|(r, _)| *r != runner)
                .filter_map(|(_, r)| r.kept.as_ref().map(|k| &k.job))
                .collect();
            let first = could
                .into_iter()
                .find(|j| !elsewhere.contains(&j.id))
                // a job that another runner could take may start or keep room there: it says nothing of this one
                .filter(|j| {
                    j.on.iter().all(|i| {
                        let other = &name(*i);
                        other == runner || !seats.contains_key(other)
                    })
                });
            if let Some(j) = first
                && fits(&j.est(), 0, &frame, free).is_err()
            {
                let kept = room.kept.as_ref();
                prop_assert!(
                    kept.is_some_and(|k| k.priority >= Priority::from_number(j.prio)),
                    "I8: {} does not fit {runner} and no room is kept for it: {kept:?}",
                    j.id
                );
            }
            // I7: on an empty, settled runner a kept job fits
            if let Some(k) = &room.kept
                && seat.running.is_empty()
                && !seat.in_place
                && seat.frame.when_empty.is_some_and(|w| w.settled)
                && let Some(j) = self.queue.iter().find(|j| j.id == k.job)
            {
                prop_assert!(
                    fits(&j.est(), 0, &frame, free).is_ok(),
                    "I7: {} keeps the empty {runner} and does not fit it",
                    j.id
                );
            }
        }
        Ok(())
    }

    /// I5: a start while room is kept for another job, of the same or a higher priority than this one, follows the rule
    /// of 4.3.
    fn may_pass(&self, runner: &str, seat: &Seat, job: &Job) -> Result<bool, TestCaseError> {
        let Some(k) = self.rooms.get(runner).and_then(|r| r.kept.as_ref()) else {
            return Ok(false);
        };
        if k.job == job.id || Priority::from_number(job.prio) > k.priority {
            return Ok(false);
        }
        let kept = self
            .queue
            .iter()
            .find(|j| j.id == k.job)
            .expect("kept waits");
        let mine = claim(&job.est(), 0, &seat.frame);
        let theirs = claim(&kept.est(), 0, &seat.frame);
        let beside: Vec<_> = k
            .beside
            .iter()
            .filter(|(j, _)| seat.running.contains(j))
            .map(|(_, c)| *c)
            .collect();
        let since = mine.est_mib + beside.iter().map(|c| c.est_mib).sum::<u64>();
        let (need, est) = (theirs.need_mib + since, theirs.est_mib + since);
        let free = seat.frame.when_empty.map_or(0, |w| w.free_mib);
        prop_assert!(
            (need as i64) < free && est <= seat.frame.ceiling_mib,
            "I5: {} passes the room of {}: {need} MiB of {free} free when empty, {est} of the ceiling",
            job.id,
            k.job
        );
        Ok(true)
    }

    /// Start each job that a standing pull gets.
    fn pulls(&mut self) -> Result<(), TestCaseError> {
        loop {
            self.look()?;
            let seats = self.seats();
            let pick = seats.iter().find_map(|(runner, seat)| {
                let free = seat.pull_mib?;
                let frame = if seat.running.is_empty() {
                    seat.frame.clone()
                } else {
                    seat.frame.beside_a_job()
                };
                let mut order = self.order();
                room::kept_first(&self.rooms, &mut order, |j| {
                    (&j.id, Priority::from_number(j.prio))
                });
                let node = self.nodes.iter().find(|n| n.name == *runner)?;
                order
                    .into_iter()
                    .filter(|j| j.on.iter().any(|i| name(*i) == *runner))
                    // a job refused here is offered again when the free memory covers its need
                    .filter(|j| {
                        let need = frame.need_here(claim(&j.est(), 0, &frame).need_mib);
                        !node.refused.contains(&j.id) || free >= need as i64
                    })
                    .find(|j| {
                        room::may_start(
                            self.rooms.get(runner),
                            room::Ask {
                                job: &j.id,
                                priority: Priority::from_number(j.prio),
                                est: &j.est(),
                                min_mib: 0,
                                frame: &frame,
                                free_mib: free,
                                running: &seat.running,
                                now_s: self.now / 1000,
                            },
                        )
                        .is_ok()
                    })
                    .map(|j| (runner.clone(), j))
            });
            let Some((runner, job)) = pick else {
                return Ok(());
            };
            let at = self
                .nodes
                .iter()
                .position(|n| n.name == runner)
                .expect("a seat is a node");
            if let Some(more) = self.nodes[at].refuses.take() {
                self.refuse(at, &job, more)?;
                // the runner's newer state comes before its refusal, on the one stream
                if !self.deaf {
                    self.nodes[at].heard = self.nodes[at].made.clone();
                }
                continue;
            }
            self.nodes[at].refused.retain(|j| *j != job.id);
            let seat = &seats[&runner];
            if self.may_pass(&runner, seat, &job)? {
                self.reached.beside += 1;
            }
            let kept = self.rooms.get(&runner).and_then(|r| r.kept.as_ref());
            let was_kept = kept.is_some_and(|k| k.job == job.id);
            let claim = claim(&job.est(), 0, &seat.frame);
            let (rooms, changes) = room::step(
                &self.rooms,
                room::Event::Started {
                    runner: &runner,
                    job: &job.id,
                    claim,
                },
                self.now / 1000,
            );
            self.check(&BTreeMap::new(), &BTreeMap::new(), &changes)?;
            self.rooms = rooms;
            self.queue.retain(|j| j.id != job.id);
            self.started.push((job.id.clone(), self.now));
            let n = self
                .nodes
                .iter_mut()
                .find(|n| n.name == runner)
                .expect("a seat is a node");
            n.running.push(job);
            n.taken = true;
            if was_kept {
                self.reached.kept_started += 1;
                self.look()?;
                if self.rooms.get(&runner).is_some_and(|r| r.kept.is_some()) {
                    self.reached.handover += 1;
                }
            }
        }
    }

    /// One window of 2 s: jobs grow and end, each runner looks, the hub reads and places.
    fn window(&mut self) -> Result<(), TestCaseError> {
        self.now += WINDOW_MS;
        for i in 0..self.nodes.len() {
            let n = &mut self.nodes[i];
            n.late = 0;
            for p in &mut n.in_place {
                p.job.run_ms += WINDOW_MS;
            }
            n.in_place
                .retain(|p| p.server || p.job.run_ms < p.job.wall_ms);
            for j in &mut n.running {
                j.run_ms += WINDOW_MS;
            }
            let ended: Vec<(JobId, u64)> = n
                .running
                .iter()
                .filter(|j| j.run_ms >= j.wall_ms)
                .map(|j| (j.id.clone(), j.need()))
                .collect();
            n.running.retain(|j| j.run_ms < j.wall_ms);
            if n.lags {
                n.late = ended.iter().map(|(_, mib)| mib).sum();
            }
            for (j, _) in ended {
                self.runner_step(i, Event::JobEnded(j))?;
            }
            for j in &mut self.nodes[i].running {
                j.read = true;
            }
            self.runner_step(i, Event::Window)?;
        }
        if !self.deaf {
            for n in &mut self.nodes {
                if n.made.is_some() {
                    n.heard = n.made.clone();
                }
            }
        }
        self.pulls()
    }

    fn windows(&mut self, n: u64) -> Result<(), TestCaseError> {
        for _ in 0..n {
            self.window()?;
        }
        Ok(())
    }

    fn submit(&mut self, job: Job) -> Result<(), TestCaseError> {
        self.queue.push(job);
        for i in 0..self.nodes.len() {
            self.runner_step(i, Event::JobWaiting)?;
        }
        Ok(())
    }

    fn restart_hub(&mut self) {
        self.rooms.clear();
        for n in &mut self.nodes {
            n.heard = None;
            n.ctl.sent = None;
        }
    }

    fn start_of(&self, id: &JobId) -> Option<u64> {
        self.started.iter().find(|(j, _)| j == id).map(|(_, t)| *t)
    }

    fn kept(&self, runner: usize) -> Option<&JobId> {
        self.rooms
            .get(&name(runner))
            .and_then(|r| r.kept.as_ref())
            .map(|k| &k.job)
    }
}

fn blank() -> Facts {
    Facts {
        now_ms: 0,
        role: MachineRole::Dedicated,
        mode: Mode::Away,
        avail_mib: 0,
        floor_mib: 0,
        ceiling_mib: 0,
        user_need_mib: 0,
        swap_free_mib: 8192,
        cores: 8,
        pressure: Pressure::default(),
        running: vec![],
        next: None,
        waiting: false,
        refused: false,
        psi: true,
    }
}

#[derive(Clone, Debug)]
enum Op {
    Window(u8),
    Submit {
        prio: u8,
        p95: u64,
        shape: u8,
        wall_s: u64,
        on: u8,
    },
    Others(usize, u64),
    Here {
        p95: u64,
        server: bool,
    },
    Deaf(bool),
    HubRestart,
    RunnerRestart(usize),
    /// The next job offered to the runner is refused there.
    Refuse(usize, u64),
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        8 => (1u8..40).prop_map(Op::Window),
        5 => (1u8..5, prop_oneof![500u64..6000, 9000u64..27_000], 0u8..4, 4u64..200, 0u8..3)
            .prop_map(|(prio, p95, shape, wall_s, on)| Op::Submit { prio, p95, shape, wall_s, on }),
        2 => (0usize..2, prop_oneof![500u64..3000, 6000u64..20_000]).prop_map(|(r, m)| Op::Others(r, m)),
        1 => (500u64..6000, any::<bool>()).prop_map(|(p95, server)| Op::Here { p95, server }),
        1 => any::<bool>().prop_map(Op::Deaf),
        1 => Just(Op::HubRestart),
        1 => (0usize..2).prop_map(Op::RunnerRestart),
        2 => (0usize..2, 100u64..20_000).prop_map(|(r, more)| Op::Refuse(r, more)),
    ]
}

impl World {
    fn apply(&mut self, o: &Op) -> Result<(), TestCaseError> {
        match o {
            Op::Window(n) => self.windows(u64::from(*n)),
            Op::Submit {
                prio,
                p95,
                shape,
                wall_s,
                on,
            } => {
                let on: &[usize] = match on {
                    0 => &[0],
                    1 => &[1],
                    _ => &[0, 1],
                };
                // under, at and over the estimate, and with no estimate
                let (est, top) = match shape {
                    0 => (Some(*p95), *p95 / 2),
                    1 => (Some(*p95), *p95),
                    2 => (Some(*p95), *p95 * 11 / 10),
                    _ => (None, *p95 / 4),
                };
                let j = self.job(*prio, est, top, *wall_s, on);
                self.submit(j)
            }
            Op::Others(r, m) => {
                self.nodes[*r].others = *m;
                Ok(())
            }
            Op::Here { p95, server } => {
                let j = self.job(3, Some(*p95), *p95, 60, &[0]);
                self.nodes[0].in_place.push(InPlace {
                    job: j,
                    server: *server,
                });
                Ok(())
            }
            Op::Deaf(d) => {
                self.deaf = *d;
                Ok(())
            }
            Op::HubRestart => {
                self.restart_hub();
                Ok(())
            }
            Op::RunnerRestart(i) => {
                let f = self.facts(*i);
                self.nodes[*i].ctl = Ctl::start(&f);
                Ok(())
            }
            Op::Refuse(i, more) => {
                self.nodes[*i].refuses = Some(*more);
                Ok(())
            }
        }
    }

    /// No new job and nothing changes: each waiting job starts, or each runner that could take it says why it cannot.
    fn settle(&mut self) -> Result<(), TestCaseError> {
        self.deaf = false;
        for n in &mut self.nodes {
            n.in_place.retain(|p| !p.server);
            n.refuses = None;
        }
        self.windows(1500)?;
        for j in &self.queue {
            prop_assert!(
                j.on.iter().all(|i| self
                    .rooms
                    .get(&name(*i))
                    .is_some_and(|r| r.passed.contains_key(&j.id))),
                "I6, I10: {} waits and no event ends it: {:?}",
                j.id,
                self.rooms
            );
        }
        Ok(())
    }
}

fn holds(run: Result<(), TestCaseError>) {
    if let Err(e) = run {
        panic!("{e}");
    }
}

/// [D] The invariants of the kept room over random traces, and each state that they are about is reached.
#[test]
fn room_invariants_hold_over_random_traces() {
    let reached = std::cell::Cell::new(Reached::default());
    let mut runner = TestRunner::new(ProptestConfig {
        source_file: Some(file!()),
        ..ProptestConfig::with_cases(400)
    });
    let held = runner.run(
        &(
            1usize..3,
            any::<bool>(),
            proptest::collection::vec(op(), 4..50),
        ),
        |(runners, measures, ops)| {
            let mut w = World::new(runners.max(2));
            w.nodes[1].measures = measures;
            for o in &ops {
                w.apply(o)?;
            }
            w.settle()?;
            let mut all = reached.get();
            all.add(w.reached);
            reached.set(all);
            Ok(())
        },
    );
    if let Err(e) = held {
        panic!("{e}\n{runner}");
    }
    let r = reached.get();
    assert!(
        r.kept_started > 0
            && r.handover > 0
            && r.passed > 0
            && r.back > 0
            && r.beside > 0
            && r.refused > 0,
        "a state was never reached: {r:?}"
    );
}

/// [D] A trace that the random ones found: the programs and the jobs that act in place hold 1 MiB more than the machine
/// has. The runner reads no memory free then, not less, and "free when empty" stays at minus the reserve.
#[test]
fn more_than_the_machine_holds_leaves_no_memory_free_and_not_less() {
    holds((|| {
        let mut w = World::new(2);
        w.nodes[1].measures = false;
        let here = |p95| Op::Here { p95, server: true };
        for o in [
            here(3643),
            here(5478),
            Op::Others(0, 19_218),
            here(4430),
            Op::Window(30),
        ] {
            w.apply(&o)?;
        }
        w.settle()
    })());
}

/// [D] The night of 28 December: two lower builds run, and an urgent build needs 21,238 MiB. Nothing is paused, the
/// room is kept at once, and the urgent build starts when both have ended.
#[test]
fn the_night_of_two_builds_and_an_urgent_one() {
    holds((|| {
        let mut w = World::new(1);
        let a = w.job(3, Some(11_000), 9900, 683, &[0]);
        let b = w.job(3, Some(11_000), 9900, 706, &[0]);
        w.submit(a.clone())?;
        w.submit(b.clone())?;
        w.windows(10)?;
        prop_assert_eq!(w.queue.len(), 0, "both builds run");
        // the estimate and its margin are 21,238 MiB
        let p1 = w.job(1, Some(19_307), 19_000, 600, &[0]);
        w.submit(p1.clone())?;
        w.windows(1)?;
        prop_assert_eq!(w.kept(0), Some(&p1.id), "room is kept at once");
        // a small lower job does not take the kept room
        let small = w.job(3, Some(9000), 9000, 600, &[0]);
        w.submit(small.clone())?;
        w.windows(500)?;
        let (p, s) = (w.start_of(&p1.id), w.start_of(&small.id));
        prop_assert!(p.is_some(), "the urgent build started");
        prop_assert!(s.is_none_or(|s| Some(s) > p), "the small job went first");
        let last = w.started[0].1 + 706_000;
        prop_assert!(
            p.is_some_and(|p| p <= last + 3 * WINDOW_MS),
            "{p:?} after {last}"
        );
        prop_assert!(
            w.acted.is_empty(),
            "a running job was acted on: {:?}",
            w.acted
        );
        Ok(())
    })());
}

/// [D] A job that does not fit on the empty runner, because other programs hold the memory, is passed; they give it back
/// while a stream of small jobs never leaves the runner empty; it gets its room and starts.
#[test]
fn a_passed_job_that_fits_again_starts_though_the_runner_is_never_empty() {
    holds((|| {
        let mut w = World::new(1);
        w.nodes[0].others = 14_000;
        w.windows(2)?;
        let big = w.job(2, Some(20_000), 19_000, 30, &[0]);
        w.submit(big.clone())?;
        w.windows(5)?;
        prop_assert_eq!(w.kept(0), None, "no room for a job that cannot fit");
        prop_assert!(w.rooms["r0"].passed.contains_key(&big.id), "it is passed");
        let smalls = |w: &mut World| -> Result<(), TestCaseError> {
            let s = w.job(3, Some(1000), 900, 20, &[0]);
            w.submit(s)?;
            w.windows(4)
        };
        for _ in 0..3 {
            smalls(&mut w)?;
        }
        w.nodes[0].others = 2048;
        for _ in 0..20 {
            smalls(&mut w)?;
        }
        prop_assert!(
            w.start_of(&big.id).is_some(),
            "it never started: {:?}",
            w.rooms
        );
        Ok(())
    })());
}

/// [D] The memory of a large build comes back one look after its end: the next large job is not passed for that.
#[test]
fn memory_that_comes_back_one_look_late_passes_no_job() {
    holds((|| {
        let mut w = World::new(1);
        let a = w.job(3, Some(20_000), 20_000, 20, &[0]);
        w.submit(a)?;
        w.windows(3)?;
        let b = w.job(3, Some(20_000), 20_000, 20, &[0]);
        w.submit(b.clone())?;
        w.nodes[0].lags = true;
        // to the window in which A ends: the runner is empty and its memory is not back yet
        while !w.nodes[0].running.is_empty() {
            w.window()?;
        }
        prop_assert_eq!(w.nodes[0].late, 20_000, "the memory did not come back late");
        prop_assert!(
            !w.rooms["r0"].passed.contains_key(&b.id),
            "one look at an empty runner is not enough"
        );
        w.windows(3)?;
        prop_assert!(w.start_of(&b.id).is_some());
        Ok(())
    })());
}

/// [D] A job that only one runner can take keeps no room on the other, and a job keeps room on one runner only.
#[test]
fn a_job_that_one_runner_can_take_holds_up_nothing_on_the_other() {
    holds((|| {
        let mut w = World::new(2);
        for i in 0..2 {
            let a = w.job(3, Some(15_000), 15_000, 100, &[i]);
            w.submit(a)?;
        }
        w.windows(5)?;
        let one = w.job(2, Some(22_000), 21_000, 60, &[1]);
        let any = w.job(3, Some(22_000), 21_000, 60, &[0, 1]);
        w.submit(one.clone())?;
        w.submit(any.clone())?;
        w.windows(2)?;
        prop_assert_eq!(w.kept(1), Some(&one.id));
        prop_assert_eq!(
            w.kept(0),
            Some(&any.id),
            "the next job keeps the other room"
        );
        Ok(())
    })());
}

/// [D] A server acts in place and does not keep a job out of `passed`; a job with a planned end does.
#[test]
fn a_server_beside_a_passed_job_does_not_keep_it_out_and_an_in_place_job_does() {
    holds((|| {
        for server in [true, false] {
            let mut w = World::new(1);
            let here = w.job(3, Some(14_000), 14_000, 600, &[0]);
            w.nodes[0].in_place.push(InPlace {
                job: Job {
                    run_ms: here.wall_ms,
                    ..here
                },
                server,
            });
            w.nodes[0].in_place[0].job.run_ms = 0;
            w.nodes[0].in_place[0].job.wall_ms = 600_000;
            w.windows(2)?;
            w.nodes[0].others = 14_000;
            let big = w.job(2, Some(20_000), 19_000, 30, &[0]);
            w.submit(big.clone())?;
            w.windows(5)?;
            let passed = w.rooms["r0"].passed.contains_key(&big.id);
            prop_assert_eq!(passed, server, "server: {}", server);
        }
        Ok(())
    })());
}

// The rules one by one: what `step` and `may_start` answer to figures set by hand.

/// The frame of a runner with no job: FREE MiB free now, EMPTY MiB with none of ours, and CEILING.
fn frame_of(free: i64, empty: i64, ceiling: u64) -> StateFrame {
    let mut w = World::new(1);
    w.windows(2).expect("two quiet windows");
    let mut frame = w.seats()["r0"].frame.clone();
    frame.free_for_jobs_mib = free;
    frame.ceiling_mib = ceiling;
    frame.when_empty = Some(WhenEmpty {
        free_mib: empty,
        settled: true,
    });
    frame
}

fn est_of(p95: u64) -> KeyEstimate {
    World::new(1).job(3, Some(p95), p95, 60, &[0]).est()
}

/// Whether a job of priority PRIO and 10,000 MiB may start where the room is kept for the job `kept` (priority 3,
/// 10,000 MiB), beside which `x` of 20,000 MiB started; X_RUNS: it still runs.
fn asks(frame: &StateFrame, prio: u8, x_runs: bool) -> bool {
    let x = JobId("x".into());
    let room = Room {
        kept: Some(Kept {
            job: JobId("kept".into()),
            priority: Priority::P3,
            claim: claim(&est_of(10_000), 0, frame),
            since_s: 1,
            opens_s: None,
            beside: vec![(x.clone(), claim(&est_of(20_000), 0, frame))],
        }),
        passed: BTreeMap::new(),
    };
    let est = est_of(10_000);
    let running = if x_runs { vec![x] } else { vec![] };
    let ask = Ask {
        job: &JobId("mine".into()),
        priority: Priority::from_number(prio),
        est: &est,
        min_mib: 0,
        frame,
        free_mib: frame.free_for_jobs_mib,
        running: &running,
        now_s: 0,
    };
    room::may_start(Some(&room), ask).is_ok()
}

/// What must be free on the empty runner and under the ceiling for the asking job to pass the kept one: the kept job
/// with its margin and the asking one without it; the two estimates.
fn two_claims(frame: &StateFrame) -> (u64, u64) {
    let c = claim(&est_of(10_000), 0, frame);
    (c.need_mib + c.est_mib, 2 * c.est_mib)
}

/// [D] Only a job of a strictly higher priority takes the room of a kept job that leaves it nothing.
#[test]
fn only_a_more_important_job_starts_into_the_kept_room() {
    let frame = frame_of(1_000_000, 1, 1_000_000);
    assert!(!asks(&frame, 3, false), "the same priority");
    assert!(!asks(&frame, 4, false), "a lower priority");
    assert!(asks(&frame, 2, false), "a higher priority");
}

/// [D] A job beside a kept one leaves the margin of the kept start free, and not its own.
#[test]
fn a_job_beside_a_kept_one_leaves_the_kept_margin() {
    let (need, est) = two_claims(&frame_of(1_000_000, 1, 1_000_000));
    assert!(est < need, "a start asks for a margin");
    let at = |empty: u64| asks(&frame_of(1_000_000, empty as i64, 1_000_000), 3, false);
    assert!(!at(need), "nothing to spare is not enough");
    assert!(at(need + 1));
}

/// [D] A job beside a kept one leaves both estimates under the ceiling.
#[test]
fn a_job_beside_a_kept_one_stays_under_the_ceiling() {
    let (_, est) = two_claims(&frame_of(1_000_000, 1, 1_000_000));
    let at = |ceiling: u64| asks(&frame_of(1_000_000, 1_000_000, ceiling), 3, false);
    assert!(!at(est - 1));
    assert!(at(est));
}

/// [D] The jobs that started beside the kept one count while they run.
#[test]
fn the_jobs_beside_a_kept_one_count_while_they_run() {
    let (need, _) = two_claims(&frame_of(1_000_000, 1, 1_000_000));
    let frame = frame_of(1_000_000, need as i64 + 1, 1_000_000);
    assert!(asks(&frame, 3, false), "x has ended");
    assert!(!asks(&frame, 3, true), "x takes the room");
}

/// The rooms after a look at NOW_S at runners r0.. with 5,000 MiB free of 30,000, and at JOBS in the queue's order.
fn rooms_after(
    before: &BTreeMap<String, Room>,
    runners: usize,
    waiters: &[Waiter],
    now_s: u64,
) -> BTreeMap<String, Room> {
    let seats: BTreeMap<String, Seat> = (0..runners)
        .map(|i| {
            let seat = Seat {
                frame: frame_of(5000, 30_000, 30_000),
                pull_mib: None,
                running: vec![],
                in_place: false,
                ends: vec![],
            };
            (name(i), seat)
        })
        .collect();
    let event = room::Event::Look {
        seats: &seats,
        waiters,
    };
    room::step(before, event, now_s).0
}

fn kept_on<'a>(rooms: &'a BTreeMap<String, Room>, runner: &str) -> Option<&'a str> {
    rooms[runner].kept.as_ref().map(|k| k.job.0.as_str())
}

/// Two jobs of 20,000 MiB: `j1` of priority 3 and `j2` of priority PRIO.
fn two_large(prio: u8, on: &[usize]) -> (Waiter, Waiter) {
    let mut w = World::new(1);
    let a = w.job(3, Some(20_000), 20_000, 60, on);
    let b = w.job(prio, Some(20_000), 20_000, 60, on);
    (waiter_of(&a), waiter_of(&b))
}

/// [D] A job of the same priority does not take the room away, also when it is now ahead in the queue.
#[test]
fn the_kept_job_goes_before_the_others_of_its_priority() {
    let (first, later) = two_large(3, &[0]);
    let rooms = rooms_after(&BTreeMap::new(), 1, std::slice::from_ref(&first), 100);
    assert_eq!(kept_on(&rooms, "r0"), Some("j1"));
    let rooms = rooms_after(&rooms, 1, &[later, first], 102);
    assert_eq!(kept_on(&rooms, "r0"), Some("j1"));
}

/// [D] A job of a higher priority takes the room at once.
#[test]
fn a_more_important_job_takes_the_room_at_once() {
    let (first, urgent) = two_large(1, &[0]);
    let rooms = rooms_after(&BTreeMap::new(), 1, std::slice::from_ref(&first), 100);
    let rooms = rooms_after(&rooms, 1, &[first, urgent], 102);
    assert_eq!(kept_on(&rooms, "r0"), Some("j2"));
}

/// [D] A job keeps the room of one runner only: of the one where it ends first.
#[test]
fn a_job_keeps_the_room_where_it_ends_first() {
    let (mut job, _) = two_large(3, &[0, 1]);
    job.offers[0].end_s = 500.0;
    job.offers[1].end_s = 100.0;
    let rooms = rooms_after(&BTreeMap::new(), 2, &[job], 100);
    assert_eq!(kept_on(&rooms, "r0"), None);
    assert_eq!(kept_on(&rooms, "r1"), Some("j1"));
}

/// [D] A job that lacks disk on a runner is passed there at once, and is back at the first look whose disk covers it.
#[test]
fn a_job_that_lacks_disk_is_passed_until_the_disk_covers_it() {
    let (mut job, _) = two_large(3, &[0]);
    job.offers[0].disk_short = Some((50_000, 10_000));
    let rooms = rooms_after(&BTreeMap::new(), 1, std::slice::from_ref(&job), 100);
    assert_eq!(kept_on(&rooms, "r0"), None);
    assert!(matches!(
        rooms["r0"].passed.get(&job.job),
        Some(Lacks::Disk { .. })
    ));
    job.offers[0].disk_short = None;
    let rooms = rooms_after(&rooms, 1, std::slice::from_ref(&job), 102);
    assert!(rooms["r0"].passed.is_empty());
    assert_eq!(kept_on(&rooms, "r0"), Some("j1"));
}

/// [D] A runner that is gone keeps nothing, and the job takes the room of another one.
#[test]
fn a_runner_that_is_gone_keeps_no_room() {
    let (only_r1, _) = two_large(3, &[1]);
    let (both, _) = two_large(3, &[0, 1]);
    let rooms = rooms_after(&BTreeMap::new(), 2, &[only_r1], 100);
    assert_eq!(kept_on(&rooms, "r1"), Some("j1"));
    let rooms = rooms_after(&rooms, 1, &[both], 102);
    assert!(!rooms.contains_key("r1"));
    assert_eq!(kept_on(&rooms, "r0"), Some("j1"));
}

/// [D] A job that can start on one runner keeps no room on another.
#[test]
fn a_job_that_can_start_somewhere_keeps_no_room() {
    let (job, _) = two_large(3, &[0, 1]);
    let seats: BTreeMap<String, Seat> = [5000, 25_000]
        .into_iter()
        .enumerate()
        .map(|(i, free)| {
            let seat = Seat {
                frame: frame_of(free, 30_000, 30_000),
                pull_mib: None,
                running: vec![],
                in_place: false,
                ends: vec![],
            };
            (name(i), seat)
        })
        .collect();
    let event = room::Event::Look {
        seats: &seats,
        waiters: std::slice::from_ref(&job),
    };
    let (rooms, _) = room::step(&BTreeMap::new(), event, 100);
    assert_eq!(kept_on(&rooms, "r0"), None);
    assert_eq!(kept_on(&rooms, "r1"), None);
}

/// [D] After a restart of the hub no lower job starts into the room before the first frame, and the job gets it again.
#[test]
fn a_restart_of_the_hub_keeps_the_room_for_the_same_job() {
    holds((|| {
        let mut w = World::new(1);
        let a = w.job(3, Some(12_000), 12_000, 100, &[0]);
        w.submit(a)?;
        w.windows(5)?;
        let big = w.job(2, Some(22_000), 21_000, 30, &[0]);
        let small = w.job(3, Some(8000), 8000, 30, &[0]);
        w.submit(big.clone())?;
        w.windows(1)?;
        w.submit(small.clone())?;
        w.restart_hub();
        w.windows(5)?;
        prop_assert_eq!(w.kept(0), Some(&big.id));
        prop_assert_eq!(w.start_of(&small.id), None);
        Ok(())
    })());
}

/// A kept job of 21,000 MiB at time 100, on a runner of 25,000 MiB with 15,000 free while one job that usually ends at
/// END holds 10,000. Whether a job of MIB with a p95 time of WALL_S may start now.
fn in_the_gap(end: Option<u64>, mib: u64, wall_s: f64) -> bool {
    let frame = frame_of(15_000, 25_000, 25_000);
    let x = JobId("x".into());
    let large = Waiter {
        job: JobId("large".into()),
        priority: Priority::P3,
        offers: vec![Offer {
            runner: "r0".into(),
            est: est_of(21_000),
            min_mib: 0,
            disk_short: None,
            end_s: 500.0,
        }],
    };
    let seat = Seat {
        frame: frame.clone(),
        pull_mib: Some(15_000),
        running: vec![x.clone()],
        in_place: false,
        ends: vec![(end, 10_000)],
    };
    let seats: BTreeMap<String, Seat> = [(name(0), seat)].into_iter().collect();
    let event = room::Event::Look {
        seats: &seats,
        waiters: std::slice::from_ref(&large),
    };
    let (rooms, _) = room::step(&BTreeMap::new(), event, 100);
    assert_eq!(kept_on(&rooms, "r0"), Some("large"));
    let mut est = est_of(mib);
    est.wall_p95_s = Some(wall_s);
    let ask = Ask {
        job: &JobId("short".into()),
        priority: Priority::P3,
        est: &est,
        min_mib: 0,
        frame: &frame,
        free_mib: 15_000,
        running: std::slice::from_ref(&x),
        now_s: 100,
    };
    room::may_start(rooms.get("r0"), ask).is_ok()
}

/// [D] A job that ends before the kept job can have its memory runs in the meantime; one that is too long or too large
/// does not, and with no known end of the running job none does.
#[test]
fn a_short_job_runs_until_the_kept_job_can_start() {
    assert!(in_the_gap(Some(200), 5000, 76.0));
    assert!(
        in_the_gap(Some(200), 5000, 100.0),
        "it ends as the room opens"
    );
    assert!(!in_the_gap(Some(200), 5000, 101.0), "too long");
    assert!(!in_the_gap(Some(200), 16_000, 10.0), "too large");
    assert!(!in_the_gap(None, 5000, 10.0), "no known end");
}

/// The order that [`room::kept_first`] leaves of QUEUE (job and priority), with the rooms of the runners r0.. kept for
/// KEPT, one each.
fn ordered(kept: &[(&str, u8)], queue: &[(&str, u8)]) -> Vec<String> {
    let rooms: BTreeMap<String, Room> = kept
        .iter()
        .enumerate()
        .map(|(i, (job, prio))| {
            let kept = Kept {
                job: JobId(job.to_string()),
                priority: Priority::from_number(*prio),
                claim: Claim {
                    need_mib: 1,
                    est_mib: 1,
                },
                since_s: 0,
                opens_s: None,
                beside: vec![],
            };
            let room = Room {
                kept: Some(kept),
                ..Room::default()
            };
            (name(i), room)
        })
        .collect();
    let mut order: Vec<(JobId, Priority)> = queue
        .iter()
        .map(|(job, prio)| (JobId(job.to_string()), Priority::from_number(*prio)))
        .collect();
    room::kept_first(&rooms, &mut order, |(job, priority)| (job, *priority));
    order.into_iter().map(|(job, _)| job.0).collect()
}

/// [D] A kept job goes before the jobs of its priority, never before one of a strictly higher priority.
#[test]
fn a_kept_job_never_goes_before_a_more_important_one() {
    let queue = [("urgent", 1), ("short", 2), ("kept", 2), ("low", 3)];
    assert_eq!(
        ordered(&[("kept", 2)], &queue),
        ["urgent", "kept", "short", "low"]
    );
}

/// [D] Two jobs that keep a room each keep the queue's order between them.
#[test]
fn two_kept_jobs_keep_the_queues_order() {
    let queue = [("short", 2), ("first", 2), ("second", 2)];
    assert_eq!(
        ordered(&[("second", 2), ("first", 2)], &queue),
        ["first", "second", "short"]
    );
}
