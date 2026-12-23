//! test-pattern: property (proptest) over `forseti::control::step`. A model machine (jobs with a growth curve, a queue, a
//! swap flag, presence and role) is driven by random ops; after every step the invariants of the allocator design 6.2
//! (rev 4) are checked against the facts the step saw. No real time: the model's clock is a number of ms.

use std::collections::BTreeMap;

use forseti::ceiling::{self, Mode};
use forseti::control::{
    Action, Ctl, Event, Facts, Head, KeyEstimate, Next, Pressure, Reason, RoomHead, Running,
    Signal, State, Targets, admit_room, cache_margin, est_mib, free_for_jobs, owed, step,
};
use forseti::model::{JobId, MachineRole, Priority};
use forseti::sizing::SizingSettings;
use proptest::prelude::*;
use proptest::test_runner::TestCaseError;

const MEM_TOTAL: u64 = 32_768;
const FLOOR: u64 = 1536;
const OTHER: u64 = 2048;
const CORES: u32 = 8;
const WINDOW_MS: u64 = 2000;
const FREEZE_MAX_MS: u64 = 600_000;
const NEAR_END: f64 = 0.9;
const LEVELS: [f64; 10] = [0.0, 0.05, 0.3, 0.8, 1.5, 3.0, 7.0, 15.0, 30.0, 80.0];

#[derive(Clone, Debug)]
struct Plan {
    prio: u8,
    p95: u64,
    rows: bool,
    protected: bool,
    wall_s: u64,
    curve: u8,
    par: u32,
}

#[derive(Clone, Debug)]
enum Op {
    Window([u8; 7], u8),
    Tick(u64),
    Enqueue(Plan),
    Presence(bool),
    RoleFlip,
    Settings,
    Swap(bool),
    WorkOom(bool),
    SettleDone,
    ReRead,
    JobWaiting,
    Restart,
    Head(Option<Plan>),
    UserNeed(u64),
}

fn plan() -> impl Strategy<Value = Plan> {
    (
        1u8..=5,
        100u64..6000,
        0u8..4,
        0u8..8,
        10u64..300,
        0u8..3,
        1u32..9,
    )
        .prop_map(|(prio, p95, norows, prot, wall_s, curve, par)| {
            let rows = norows != 0;
            Plan {
                prio,
                p95: if rows { p95 } else { p95.min(1024) },
                rows,
                protected: rows && prot == 0,
                wall_s,
                curve,
                par,
            }
        })
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        6 => (proptest::array::uniform7(0u8..10), any::<u8>()).prop_map(|(l, p)| Op::Window(l, p)),
        4 => (200u64..5000).prop_map(Op::Tick),
        4 => plan().prop_map(Op::Enqueue),
        1 => any::<bool>().prop_map(Op::Presence),
        1 => Just(Op::RoleFlip),
        1 => Just(Op::Settings),
        1 => any::<bool>().prop_map(Op::Swap),
        1 => any::<bool>().prop_map(Op::WorkOom),
        1 => Just(Op::SettleDone),
        1 => Just(Op::ReRead),
        1 => Just(Op::JobWaiting),
        1 => Just(Op::Restart),
        1 => proptest::option::of(plan()).prop_map(Op::Head),
        1 => (0u64..4000).prop_map(Op::UserNeed),
    ]
}

#[derive(Clone, Debug)]
struct Live {
    id: JobId,
    plan: Plan,
    run_ms: u64,
    slowed: bool,
    frozen_since: Option<u64>,
    frozen_for: Option<Priority>,
    /// The record's freeze count and cooldown (`serve` keeps them in the job's record).
    freezes: u32,
    cool_until: u64,
}

impl Live {
    fn need(&self) -> u64 {
        let t = (self.run_ms as f64 / (self.plan.wall_s * 1000) as f64).min(1.0);
        let shape = match self.plan.curve {
            0 => t,
            1 => t * t * t,
            _ => t.sqrt(),
        };
        (self.plan.p95 as f64 * shape) as u64
    }
}

fn est_of(p: &Plan) -> KeyEstimate {
    KeyEstimate {
        mem_p95_mib: p.rows.then_some(p.p95),
        wall_p50_s: Some(p.wall_s as f64),
        wall_p95_s: Some(p.wall_s as f64),
        cpu_p50: None,
        par_peak: Some(p.par),
        protected: p.protected,
    }
}

struct World {
    now: u64,
    role: MachineRole,
    mode: Mode,
    swap: bool,
    psi: bool,
    user_need: u64,
    settings: SizingSettings,
    targets: Targets,
    running: Vec<Live>,
    queue: Vec<Plan>,
    head: Option<Plan>,
    pressure: Pressure,
    oom_pending: bool,
    next_id: u32,
    ctl: Ctl,
}

impl World {
    fn new(dedicated: bool, present: bool, swap: bool, psi: bool, reserve: u64) -> World {
        let settings = SizingSettings {
            reserve_mib: Some(reserve),
            ..SizingSettings::default()
        };
        let mut w = World {
            now: 1_000_000,
            role: if dedicated {
                MachineRole::Dedicated
            } else {
                MachineRole::Shared
            },
            mode: if present { Mode::Present } else { Mode::Away },
            swap,
            psi,
            user_need: 0,
            settings,
            targets: Targets::default(),
            running: vec![],
            queue: vec![],
            head: None,
            pressure: Pressure::default(),
            oom_pending: false,
            next_id: 0,
            ctl: Ctl::start(&Facts {
                now_ms: 0,
                role: MachineRole::Shared,
                mode: Mode::Away,
                avail_mib: 0,
                floor_mib: 0,
                ceiling_mib: 0,
                user_need_mib: 0,
                swap: false,
                cores: CORES,
                pressure: Pressure::default(),
                running: vec![],
                next: None,
                head: None,
                waiting: false,
                psi: true,
            }),
        };
        let f = w.facts();
        w.ctl = Ctl::start(&f);
        w
    }

    fn id(&mut self) -> JobId {
        self.next_id += 1;
        JobId(format!("j{}", self.next_id))
    }

    fn facts(&self) -> Facts {
        let need: u64 = self.running.iter().map(Live::need).sum();
        Facts {
            now_ms: self.now,
            role: self.role,
            mode: self.mode,
            avail_mib: (MEM_TOTAL - OTHER).saturating_sub(need),
            floor_mib: FLOOR,
            ceiling_mib: ceiling::machine(MEM_TOTAL, FLOOR, self.role, &self.settings),
            user_need_mib: self.user_need,
            swap: self.swap,
            cores: CORES,
            pressure: self.pressure.clone(),
            running: self
                .running
                .iter()
                .map(|l| Running {
                    job: l.id.clone(),
                    priority: Priority::from_number(l.plan.prio),
                    need_mib: l.need(),
                    current_mib: l.need(),
                    peak_mib: l.need(),
                    est: est_of(&l.plan),
                    elapsed_s: l.run_ms as f64 / 1000.0,
                    acted: 0,
                    slowed: l.slowed,
                    frozen_since_ms: l.frozen_since,
                    frozen_for: l.frozen_for,
                    tokens: u32::from(l.frozen_since.is_none()),
                    freezes: l.freezes,
                    cool_until_ms: l.cool_until,
                })
                .collect(),
            next: self.queue.first().map(|p| Next {
                job: JobId("next".into()),
                est: est_of(p),
                min_mib: 0,
            }),
            head: self.head.as_ref().map(|p| Head {
                job: JobId("head".into()),
                est: est_of(p),
                drain_here: true,
            }),
            waiting: !self.queue.is_empty(),
            psi: self.psi,
        }
    }

    /// The hub's head that waits for room: the first queued job of the highest priority.
    fn room_head(&self) -> Option<RoomHead> {
        self.queue.iter().min_by_key(|p| p.prio).map(|p| RoomHead {
            prio: Priority::from_number(p.prio),
            need_mib: if p.rows { p.p95 } else { cache_margin(0) },
        })
    }

    /// One step with its checks, then the actions applied to the model; returns the actions.
    fn feed(&mut self, e: &Event) -> Result<Vec<Action>, TestCaseError> {
        let f = self.facts();
        let c = self.ctl.clone();
        let (n, acts) = step(&c, &f, e, &self.targets, &self.settings);
        check(&c, &f, e, &n, &acts, &self.targets, &self.settings)?;
        self.ctl = n;
        for a in &acts {
            match a {
                Action::Pull { .. } => self.start_pulled(&f),
                Action::Slow { job, .. } => self.set(job, |l| l.slowed = true),
                Action::Unslow { job } => self.set(job, |l| l.slowed = false),
                Action::Freeze { job, for_prio, .. } => {
                    let now = self.now;
                    let why = *for_prio;
                    self.set(job, |l| {
                        l.frozen_since = Some(now);
                        l.frozen_for = why;
                        l.freezes += 1;
                    });
                }
                Action::Thaw { job } => self.set(job, |l| {
                    l.frozen_since = None;
                    l.frozen_for = None;
                }),
                Action::Cool { job, until_ms } => {
                    let until = *until_ms;
                    self.set(job, |l| l.cool_until = until);
                }
                Action::Shed { job } | Action::KillPresent { job } => {
                    self.running.retain(|l| l.id != *job);
                }
                _ => {}
            }
        }
        Ok(acts)
    }

    fn set(&mut self, job: &JobId, g: impl FnOnce(&mut Live)) {
        if let Some(l) = self.running.iter_mut().find(|l| l.id == *job) {
            g(l);
        }
    }

    fn start_pulled(&mut self, f: &Facts) {
        let drain = f.head.as_ref().is_some_and(|h| h.drain_here);
        let plan = if drain {
            self.head.take()
        } else if self.queue.is_empty() {
            None
        } else {
            Some(self.queue.remove(0))
        };
        if let Some(plan) = plan {
            let id = self.id();
            self.running.push(Live {
                id,
                plan,
                run_ms: 0,
                slowed: false,
                frozen_since: None,
                frozen_for: None,
                freezes: 0,
                cool_until: 0,
            });
        }
    }

    /// Deliver E and the events it causes (a kill is followed by `Killed`; the armed deadlines fire when due).
    fn deliver(&mut self, e: Event) -> Result<(), TestCaseError> {
        let mut todo = vec![e];
        let mut guard = 0;
        while let Some(e) = todo.pop() {
            guard += 1;
            prop_assert!(guard < 200, "events do not end");
            let acts = self.feed(&e)?;
            for a in acts {
                match a {
                    Action::Shed { job } | Action::KillPresent { job } => {
                        todo.push(Event::Killed(job));
                    }
                    Action::Pull { .. } => {
                        // a second start in the same window: the next step sees the first one's full estimate
                        if matches!(
                            e,
                            Event::Window | Event::JobWaiting | Event::ReRead | Event::SettleDone
                        ) && guard < 20
                            && !self.queue.is_empty()
                        {
                            todo.push(Event::JobWaiting);
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }

    fn tick(&mut self, ms: u64) -> Result<(), TestCaseError> {
        self.now += ms;
        for l in &mut self.running {
            if l.frozen_since.is_none() {
                l.run_ms += ms;
            }
        }
        let ended: Vec<JobId> = self
            .running
            .iter()
            .filter(|l| l.run_ms >= l.plan.wall_s * 1000)
            .map(|l| l.id.clone())
            .collect();
        self.running.retain(|l| l.run_ms < l.plan.wall_s * 1000);
        for j in ended {
            self.deliver(Event::JobEnded(j))?;
        }
        if self.ctl.settle_until_ms.is_some_and(|t| t <= self.now) {
            self.deliver(Event::SettleDone)?;
        }
        if self.ctl.reread_at_ms.is_some_and(|t| t <= self.now) {
            self.deliver(Event::ReRead)?;
        }
        Ok(())
    }

    fn apply(&mut self, o: &Op) -> Result<(), TestCaseError> {
        match o {
            Op::Window(l, seed) => {
                let sigs = [
                    Signal::MemSomeSystem,
                    Signal::MemFullWork,
                    Signal::MemSomeUser,
                    Signal::CpuSomeUser,
                    Signal::CpuSomeWork,
                    Signal::IoFullSystem,
                    Signal::MemSomeOutside,
                ];
                self.pressure = Pressure {
                    pct: sigs
                        .iter()
                        .zip(l)
                        .map(|(s, i)| (*s, LEVELS[usize::from(*i)]))
                        // a machine with no pressure file says critical of itself
                        .chain(
                            (!self.psi && seed & 0x80 != 0).then_some((Signal::MemCritical, 20.0)),
                        )
                        .collect(),
                    per_job_mem_some: self
                        .running
                        .iter()
                        .enumerate()
                        .map(|(i, j)| {
                            (
                                j.id.clone(),
                                LEVELS[(usize::from(*seed) >> (i % 4)) % LEVELS.len()],
                            )
                        })
                        .collect(),
                };
                self.now += WINDOW_MS;
                for l in &mut self.running {
                    if l.frozen_since.is_none() {
                        l.run_ms += WINDOW_MS;
                    }
                }
                let ended: Vec<JobId> = self
                    .running
                    .iter()
                    .filter(|l| l.run_ms >= l.plan.wall_s * 1000)
                    .map(|l| l.id.clone())
                    .collect();
                self.running.retain(|l| l.run_ms < l.plan.wall_s * 1000);
                for j in ended {
                    self.deliver(Event::JobEnded(j))?;
                }
                self.deliver(Event::Window)
            }
            Op::Tick(ms) => self.tick(*ms),
            Op::Enqueue(p) => {
                self.queue.push(p.clone());
                self.deliver(Event::JobWaiting)?;
                self.deliver(Event::Head(self.room_head()))
            }
            Op::Presence(p) => {
                self.mode = if *p { Mode::Present } else { Mode::Away };
                self.deliver(Event::Presence(self.mode))
            }
            Op::RoleFlip => {
                self.role = if self.role == MachineRole::Shared {
                    MachineRole::Dedicated
                } else {
                    MachineRole::Shared
                };
                self.deliver(Event::Role(self.role))
            }
            Op::Settings => self.deliver(Event::Settings),
            Op::Swap(s) => {
                self.swap = *s;
                Ok(())
            }
            Op::WorkOom(g) => {
                self.oom_pending = *g;
                self.deliver(Event::WorkEvents { oom_grew: *g })
            }
            Op::SettleDone => self.deliver(Event::SettleDone),
            Op::ReRead => self.deliver(Event::ReRead),
            Op::JobWaiting => self.deliver(Event::JobWaiting),
            Op::Restart => {
                let f = self.facts();
                let a = Ctl::start(&f);
                prop_assert_eq!(&a, &Ctl::start(&f), "restart is idempotent");
                prop_assert!(
                    !matches!(a.state, State::Fill),
                    "a start holds one window (state rules)"
                );
                let slowed: Vec<_> = f
                    .running
                    .iter()
                    .filter(|r| r.slowed)
                    .map(|r| r.job.clone())
                    .collect();
                prop_assert_eq!(
                    a.slowed.clone(),
                    slowed,
                    "start reads the slowed jobs from the facts"
                );
                prop_assert_eq!(a.room_head, None, "the head is not stored");
                self.ctl = a;
                // the hub sends its head again after the hello
                self.deliver(Event::Head(self.room_head()))
            }
            Op::Head(h) => {
                self.head = h.clone();
                Ok(())
            }
            Op::UserNeed(n) => {
                self.user_need = *n;
                Ok(())
            }
        }
    }
}

fn stage_over(map: &BTreeMap<Signal, f64>, f: &Facts, skip_others: bool) -> bool {
    map.iter().any(|(s, t)| {
        if skip_others && matches!(s, Signal::MemSomeOtherJobs | Signal::MemSomeOutside) {
            return false;
        }
        value(*s, f) >= *t
    })
}

/// Whether a hold target of TG holds a start after the state of C, on a machine in MODE: the IO pressure of a machine that
/// runs no job of ours and has no user at it holds nothing (that IO is not ours, and the hold would leave the machine
/// idle), and a hold that C holds for ends only under its target less its band.
fn hold_over(tg: &forseti::control::StageTargets, f: &Facts, mode: Mode, c: &Ctl) -> bool {
    let mut hold = tg.hold.clone();
    if f.running.is_empty() && mode == Mode::Away {
        hold.remove(&Signal::IoFullSystem);
    }
    if let State::Hold(Reason::Over { signal, .. }) = &c.state
        && let (Some(target), Some(band)) = (hold.get_mut(signal), tg.hold_band.get(signal))
    {
        *target -= band;
    }
    stage_over(&hold, f, true)
}

/// The value of S as the design defines it (5.3.2): with PSI, the memory row is the others' (outside the work slice and
/// the jobs that are not slowed), never the system's file.
fn value(s: Signal, f: &Facts) -> f64 {
    if !f.psi && s != Signal::MemSomeSystem {
        return 0.0;
    }
    if f.psi && s == Signal::MemSomeSystem {
        let outside = f
            .pressure
            .pct
            .get(&Signal::MemSomeOutside)
            .copied()
            .unwrap_or(0.0);
        return outside.max(value(Signal::MemSomeOtherJobs, f));
    }
    if s == Signal::MemSomeOtherJobs {
        return f
            .running
            .iter()
            .filter(|r| !r.slowed)
            .map(|r| {
                f.pressure
                    .per_job_mem_some
                    .get(&r.job)
                    .copied()
                    .unwrap_or(0.0)
            })
            .fold(0.0, f64::max);
    }
    f.pressure.pct.get(&s).copied().unwrap_or(0.0)
}

/// The others at a slow target of TG: the user session's signals, and the memory row.
fn others_over(tg: &forseti::control::StageTargets, f: &Facts) -> bool {
    tg.slow.iter().any(|(sg, tv)| {
        (sg.senses_others() || *sg == Signal::MemSomeSystem) && value(*sg, f) >= *tv
    })
}

/// A claimant of a slow (the design, 5.3.5): the others' pressure, or a waiting job (the next job, the room head) whose
/// need is more than `free for jobs`.
fn claimant(tg: &forseti::control::StageTargets, f: &Facts, s: &SizingSettings, c: &Ctl) -> bool {
    let (free, _) = free_for_jobs(f, s);
    let lacks = |need: u64| (need + cache_margin(need)) as i64 > free;
    let cand = match &f.head {
        Some(h) if h.drain_here => Some(&h.est),
        _ => f.next.as_ref().map(|x| &x.est),
    };
    others_over(tg, f)
        || cand.is_some_and(|e| lacks(est_mib(e, f)))
        || c.room_head
            .is_some_and(|h| h.takes_room() && lacks(h.need_mib))
}

fn proj(f: &Facts, s: &SizingSettings) -> u64 {
    f.running.iter().map(|r| r.need_mib).sum::<u64>() + owed(f, s)
}

fn fits(f: &Facts, s: &SizingSettings, cand: &KeyEstimate) -> bool {
    let (free, _) = free_for_jobs(f, s);
    let e = est_mib(cand, f);
    free > (e + cache_margin(e)) as i64 && proj(f, s) + e <= f.ceiling_mib
}

fn named(a: &Action) -> Option<&JobId> {
    match a {
        Action::Shed { job } | Action::Freeze { job, .. } | Action::KillPresent { job } => {
            Some(job)
        }
        _ => None,
    }
}

/// The invariants of the design, 6.2, after one step.
fn check(
    c: &Ctl,
    f: &Facts,
    e: &Event,
    n: &Ctl,
    acts: &[Action],
    t: &Targets,
    s: &SizingSettings,
) -> Result<(), TestCaseError> {
    let mode = if f.role == MachineRole::Dedicated {
        Mode::Away
    } else {
        f.mode
    };
    let tg = t.of(f.role, mode);
    let calm = matches!(e, Event::Presence(_) | Event::Role(_) | Event::Settings);
    let window = matches!(e, Event::Window | Event::ReRead);
    let pulls: Vec<_> = acts
        .iter()
        .filter(|a| matches!(a, Action::Pull { .. }))
        .collect();
    prop_assert!(pulls.len() <= 1, "one pull per step");

    // state rules: Fill and Hold carry no slowed job; the state types carry their reasons
    if matches!(n.state, State::Fill | State::Hold(_)) {
        prop_assert!(
            n.slowed.is_empty(),
            "no slowed job outside Slow, Shed and Freeze: {:?}",
            n.state
        );
    }

    // 1. a start never takes the machine over the ceiling
    // 2. no start while a hold target of the mode is over; 3. settle by effect
    if !pulls.is_empty() {
        let cand = match &f.head {
            Some(h) if h.drain_here => Some(&h.est),
            _ => f.next.as_ref().map(|x| &x.est),
        };
        if let Some(cand) = cand {
            prop_assert!(
                fits(f, s, cand),
                "invariant 1/3: a start fits (free and ceiling)"
            );
            // one room formula: the job the controller pulls is never refused for room by the runner's admission,
            // which reads the state frame the controller sends (the manager's call, 2026-12-20)
            let frame = n.sent.as_ref().expect("a step sends its state");
            prop_assert_eq!(
                admit_room(cand, 0, frame),
                Ok(()),
                "admission and the state frame never disagree: {:?}",
                frame
            );
            prop_assert!(
                !hold_over(tg, f, mode, c),
                "invariant 2: no start over a hold target"
            );
            if cand.mem_p95_mib.is_none() {
                prop_assert!(
                    c.settle_until_ms.is_none() || matches!(e, Event::SettleDone),
                    "invariant 3: one no-rows start per window (the settle deadline's own event ends the wait)"
                );
                prop_assert!(
                    acts.iter().any(|a| matches!(a, Action::ArmSettle { .. })),
                    "invariant 3: a no-rows start arms the settle"
                );
            }
        }
    }

    // 4. present: no Shed; a kill only by the one-job rule
    for a in acts {
        if matches!(a, Action::Shed { .. }) {
            prop_assert!(mode == Mode::Away, "invariant 4: present never sheds");
        }
        if let Action::KillPresent { job } = a {
            let past = f.running.iter().any(|r| {
                r.job == *job
                    && r.frozen_since_ms
                        .is_some_and(|s| f.now_ms.saturating_sub(s) >= FREEZE_MAX_MS)
            });
            let in_cd = f.running.iter().any(|r| r.cool_until_ms > f.now_ms);
            let after_freeze = matches!(c.state, State::Freeze { .. });
            let critical = f.pressure.pct.contains_key(&Signal::MemCritical);
            prop_assert!(
                past || critical
                    || (stage_over(&tg.freeze, f, false) && (!f.swap || in_cd || after_freeze)),
                "invariant 4: the one-job kill needs a stalled user session and no freeze to use"
            );
        }
        if matches!(a, Action::Freeze { .. }) {
            prop_assert!(f.swap, "invariant 12: no freeze without swap");
        }
    }

    // 5. owed, from the formula
    let want: f64 = f
        .running
        .iter()
        .filter(|r| r.est.wall_p95_s.is_none_or(|w| r.elapsed_s < w))
        .map(|r| est_mib(&r.est, f).saturating_sub(r.need_mib) as f64)
        .sum();
    prop_assert_eq!(owed(f, s), want as u64, "invariant 5: owed");

    // 6. work-conserving
    let in_open_state = matches!(
        c.state,
        State::Fill
            | State::Hold(
                Reason::Over { .. } | Reason::NoFit { .. } | Reason::Settle | Reason::Drain { .. }
            )
    );
    let cand = match &f.head {
        Some(h) if h.drain_here => Some(&h.est),
        _ => f.next.as_ref().map(|x| &x.est),
    };
    if let Some(cand) = cand
        && in_open_state
        && f.psi
        && !calm
        && !matches!(e, Event::WorkEvents { oom_grew: true })
        && !hold_over(tg, f, mode, c)
        && !stage_over(&tg.slow, f, true)
        && !stage_over(&tg.shed, f, true)
        && !stage_over(&tg.freeze, f, true)
        && !(cand.mem_p95_mib.is_none() && c.settle_until_ms.is_some())
        && fits(f, s, cand)
        && c.slowed.is_empty()
        && !f.running.iter().any(|r| r.frozen_since_ms.is_some())
    {
        prop_assert!(
            !pulls.is_empty(),
            "invariant 6: work-conserving: the next job fits and all targets are under"
        );
    }

    // 7. protected and near-end jobs
    for a in acts {
        if let Some(j) = named(a) {
            let r = f.running.iter().find(|r| r.job == *j);
            prop_assert!(r.is_some(), "an action names a running job");
            let r = r.unwrap();
            prop_assert!(
                !r.est.protected,
                "invariant 7: a protected job is never shed, frozen or killed"
            );
            let frozen = r.frozen_since_ms.is_some();
            if !frozen && f.running.len() > 1 {
                let near = r
                    .est
                    .wall_p50_s
                    .is_some_and(|w| r.elapsed_s >= NEAR_END * w);
                prop_assert!(
                    !near,
                    "invariant 7: a near-end job is not acted on while another runs"
                );
            }
        }
        if let Action::Slow {
            job,
            memory_high_mib,
        } = a
        {
            let r = f.running.iter().find(|r| r.job == *job).unwrap();
            prop_assert!(
                *memory_high_mib >= r.current_mib,
                "invariant 11: memory.high never below memory.current"
            );
        }
    }

    // 8. a calm event writes no memory property and acts on no job
    if calm {
        prop_assert!(
            !acts.iter().any(|a| matches!(
                a,
                Action::Slow { .. }
                    | Action::Unslow { .. }
                    | Action::Shed { .. }
                    | Action::Freeze { .. }
                    | Action::KillPresent { .. }
            )),
            "invariant 8: a mode, role or settings event writes no memory.high and ends no job"
        );
        if matches!(e, Event::Presence(_) | Event::Role(_)) {
            let w = acts.iter().find_map(|a| match a {
                Action::RunnerWeights { cpu, io } => Some((*cpu, *io)),
                _ => None,
            });
            prop_assert_eq!(
                w,
                Some((tg.runner_weight, tg.runner_weight)),
                "invariant 8: the weights"
            );
            prop_assert!(
                acts.iter().any(|a| matches!(a, Action::Tokens { .. })),
                "invariant 8: the tokens"
            );
        }
    }

    // 9. the re-read
    let arms = acts
        .iter()
        .filter(|a| matches!(a, Action::ArmReRead { .. }))
        .count();
    prop_assert!(arms <= 1, "invariant 9: at most one re-read per step");
    let wants = !matches!(n.state, State::Fill) && f.waiting;
    if window {
        prop_assert_eq!(
            arms,
            usize::from(wants),
            "invariant 9: one re-read per window, only while not Fill and a job waits"
        );
    } else if wants {
        // a look that is no window arms one when none was armed: a refused job never waits with no re-read
        prop_assert_eq!(
            arms,
            usize::from(c.reread_at_ms.is_none()),
            "invariant 9: a job that waits always has a re-read armed"
        );
        prop_assert!(
            n.reread_at_ms.is_some(),
            "invariant 9: a waiting job's re-read"
        );
    }
    if !wants {
        prop_assert_eq!(
            arms,
            0,
            "invariant 9: no re-read in Fill or with no job waiting"
        );
        prop_assert_eq!(n.reread_at_ms, None);
    }

    // 10. the drain: a pull under drain_here is for the head and the head fits
    if let Some(h) = &f.head
        && h.drain_here
        && !pulls.is_empty()
    {
        prop_assert!(
            fits(f, s, &h.est),
            "invariant 10: the draining runner pulls only when the head fits"
        );
    }

    // P1-P3 (the priority-room design, 8): a slow or freeze for a head names only a job of a lower priority than an
    // urgent or gate head, a priority freeze needs swap, and priority never kills
    for a in acts {
        let room_job = match a {
            Action::Freeze {
                job,
                for_prio: Some(p),
                ..
            } => Some((job, *p)),
            Action::Slow { job, .. } => n.room.as_ref().map(|r| (job, r.prio)),
            _ => None,
        };
        if let Some((job, p)) = room_job {
            let r = f.running.iter().find(|r| r.job == *job).unwrap();
            let h = n.room_head;
            prop_assert!(
                h.is_some_and(|h| h.takes_room() && h.prio == p),
                "P1: a room act needs an urgent or gate head of that priority: {h:?}"
            );
            prop_assert!(
                r.priority < p,
                "P1: a room act names a job of a lower priority"
            );
            if matches!(a, Action::Freeze { .. }) {
                prop_assert!(f.swap, "P3: no priority freeze without swap");
                // rule 3: the candidates can free what the head lacks
                let h = h.unwrap();
                let (free, _) = free_for_jobs(f, s);
                let cands: u64 = f
                    .running
                    .iter()
                    .filter(|r| r.priority < p && !r.est.protected)
                    .map(|r| r.need_mib)
                    .sum();
                prop_assert!(
                    cands as i64 >= (h.need_mib + cache_margin(h.need_mib)) as i64 - free,
                    "P3: a priority freeze only when the candidates can free the head's need"
                );
            }
        }
        if let Action::Shed { job } | Action::KillPresent { job } = a {
            prop_assert!(
                !f.running
                    .iter()
                    .any(|r| r.job == *job && r.frozen_for.is_some()),
                "P2: priority never kills: a priority-frozen job is not killed"
            );
        }
    }

    // 11. slow does not feed shed
    for a in acts {
        if matches!(
            a,
            Action::Shed { .. } | Action::Freeze { for_prio: None, .. }
        ) {
            let direct = stage_over(&tg.shed, f, true) || stage_over(&tg.freeze, f, true);
            // the others: the user session's signals at their slow targets, and the memory row (outside the work slice
            // and the jobs that are not slowed) at the slow target of memory some
            let delayed = matches!(c.state, State::Slow { windows, .. } if windows + 1 >= 4)
                && others_over(tg, f);
            prop_assert!(
                direct || delayed || f.pressure.pct.contains_key(&Signal::MemCritical),
                "invariant 11: a shed or freeze needs a shed target, or the others after four slow windows"
            );
        }
    }

    // 12. a thaw needs the pressure under the hold target AND memory
    for a in acts {
        if let Action::Thaw { job } = a {
            let r = f.running.iter().find(|r| r.job == *job).unwrap();
            // P4: a priority freeze past `freeze-max` thaws, whatever the memory (priority never kills)
            let past_max = r
                .frozen_since_ms
                .is_some_and(|s| f.now_ms.saturating_sub(s) >= FREEZE_MAX_MS);
            if r.frozen_for.is_some() && past_max {
                continue;
            }
            prop_assert!(
                !stage_over(&tg.hold, f, true),
                "invariant 12: a thaw needs the pressure under the hold targets"
            );
            prop_assert!(
                f.avail_mib > r.need_mib + cache_margin(r.est.mem_p95_mib.unwrap_or(0)),
                "invariant 12: a thaw needs memory"
            );
        }
    }
    // the cooldown is the job's record's: each thaw (and each refused freeze) gives one, for `serve` to write, and no
    // freeze takes a job whose record is in its cooldown
    for a in acts {
        if let Action::Thaw { job } = a {
            prop_assert!(
                acts.iter()
                    .any(|x| matches!(x, Action::Cool { job: j, until_ms } if j == job && *until_ms > f.now_ms)),
                "invariant 12: a thaw starts the job's cooldown"
            );
        }
        if let Action::Freeze { job, .. } = a {
            prop_assert!(
                !f.running
                    .iter()
                    .any(|r| r.job == *job && r.cool_until_ms > f.now_ms),
                "invariant 12: no freeze in a cooldown"
            );
        }
    }
    if let Event::FreezeFailed(job) = e {
        prop_assert!(
            acts.iter()
                .any(|x| matches!(x, Action::Cool { job: j, .. } if j == job)),
            "invariant 12: a refused freeze cools its job down"
        );
    }

    // 13. tokens: the free cores after every step, whatever the pressure (5.3.4, approved by the user 2026-12-21); an
    // action only on a change (or a mode event)
    let cap = CORES
        .saturating_sub(ceiling::reserve(f.role, mode, f.user_need_mib, s).threads)
        .max(1);
    prop_assert_eq!(n.tokens, cap, "invariant 13: the tokens are the free cores");
    if let Some(Action::Tokens { total }) = acts.iter().find(|a| matches!(a, Action::Tokens { .. }))
    {
        prop_assert_eq!(*total, cap, "invariant 13: the action says the free cores");
    }

    // 14. our own slow is not machine pressure (the design, 5.3.2 and 5.3.5): a slow of the pressure rules needs a
    // claimant, and a memory hold names the others' value (the system's own file and a slowed slice's stall never count)
    if n.room.is_none() && acts.iter().any(|a| matches!(a, Action::Slow { .. })) {
        prop_assert!(
            claimant(tg, f, s, n),
            "invariant 14: no slow without a claimant"
        );
    }
    if window
        && f.psi
        && let State::Hold(Reason::Over {
            signal: Signal::MemSomeSystem,
            pct,
            ..
        }) = &n.state
    {
        let others = value(Signal::MemSomeSystem, f);
        prop_assert!(
            (pct - others).abs() < 1e-9,
            "invariant 14: a memory hold reads only the others: {pct} against {others}"
        );
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]

    /// [D] The controller's invariants (design 6.2) over random job mixes, pressure traces, presence and role changes,
    /// restarts included; and it returns to `Fill` when the pressure stays calm.
    #[test]
    fn controller_invariants(
        dedicated in any::<bool>(),
        present in any::<bool>(),
        swap in any::<bool>(),
        psi in prop::bool::weighted(0.8),
        reserve in 1024u64..6000,
        ops in proptest::collection::vec(op(), 1..60),
    ) {
        let mut w = World::new(dedicated, present, swap, psi, reserve);
        for o in &ops {
            w.apply(o)?;
        }
        // calm: no pressure of the others, nothing waits; the controller must come back to Fill with nothing slowed or
        // frozen. With PSI the system's own file reads 80 % (the stall of our own slowed slices, the c41 fault): it never
        // holds a start and keeps no slow, because no claimant is left (the design, 5.3.2 and 5.3.5)
        w.queue.clear();
        w.head = None;
        w.pressure = Pressure::default();
        w.deliver(Event::Head(None))?;
        let own = if psi { 9 } else { 0 };
        for _ in 0..80 {
            w.apply(&Op::Window([own, 0, 0, 0, 0, 0, 0], 0))?;
        }
        prop_assert_eq!(&w.ctl.state, &State::Fill, "every trace reaches Fill when the pressure is calm");
        prop_assert!(w.ctl.slowed.is_empty());
        prop_assert!(w.running.iter().all(|l| l.frozen_since.is_none()), "every frozen job thaws");
    }

    /// [D] One room formula (the manager's call, 2026-12-20): for any machine and any job, the runner's admission, read
    /// from the `state` frame the controller sends, says the job fits exactly when the controller's start rule does.
    #[test]
    fn admission_and_the_state_frame_never_disagree(
        dedicated in any::<bool>(),
        present in any::<bool>(),
        avail in 0u64..30_000,
        reserve in 1024u64..6000,
        needs in proptest::collection::vec(0u64..6000, 0..5),
        job in plan(),
    ) {
        let mut w = World::new(dedicated, present, false, true, reserve);
        for (i, need) in needs.iter().enumerate() {
            w.running.push(Live {
                id: JobId(format!("r{i}")),
                plan: Plan { p95: *need, rows: true, ..job.clone() },
                run_ms: job.wall_s * 1000,
                slowed: false,
                frozen_since: None,
                frozen_for: None,
                freezes: 0,
                cool_until: 0,
            });
        }
        let mut f = w.facts();
        f.avail_mib = avail;
        let c = Ctl { state: State::Fill, ..Ctl::start(&f) };
        let (n, _) = step(&c, &f, &Event::Window, &w.targets, &w.settings);
        let frame = n.sent.expect("a step sends its state");
        let est = est_of(&job);
        prop_assert_eq!(
            admit_room(&est, 0, &frame).is_ok(),
            fits(&f, &w.settings, &est),
            "the frame: {:?}",
            frame
        );
    }
}
