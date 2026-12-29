//! test-pattern: property (proptest) over `forseti::control::step`. A model machine (jobs with a growth curve, a queue, a
//! swap flag, presence and role) is driven by random ops; after every step the invariants of the allocator design 6.2
//! (rev 4) are checked against the facts the step saw. No real time: the model's clock is a number of ms.

use std::collections::BTreeMap;

use forseti::ceiling::{self, Mode};
use forseti::control::{
    Action, Ctl, Event, Facts, Head, KeyEstimate, Next, Pressure, Push, Reason, RoomHead, Running,
    Signal, State, Targets, admit_room, cache_margin, est_mib, free_for_jobs, holds_for,
    largest_admitted, owed, pause_swap_mib, step,
};
use forseti::model::{JobId, MachineRole, Priority};
use forseti::sizing::SizingSettings;
use proptest::prelude::*;
use proptest::test_runner::{TestCaseError, TestRunner};

const MEM_TOTAL: u64 = 32_768;
const FLOOR: u64 = 1536;
const OTHER: u64 = 2048;
const CORES: u32 = 8;
const WINDOW_MS: u64 = 2000;
const FREEZE_MAX_MS: u64 = 600_000;
const SWAP: u64 = 8192;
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
    /// A keyed job: its memory never goes to swap.
    keyed: bool,
    test: bool,
    /// It writes the one cache that such jobs share: two of them can wait for each other's lock.
    lock: bool,
    /// Its key has a usual need: two thirds of its p95.
    usual: bool,
    /// This run grows up to its p95; a run that is not tall stops at the usual need, if its key has one.
    tall: bool,
    /// Most runs of its key are warm: their median time is far under the time of this run (73 s against 985 s).
    warm: bool,
}

impl Plan {
    fn usual_mib(&self) -> Option<u64> {
        (self.usual && self.rows && !self.keyed).then_some(self.p95 * 2 / 3)
    }

    /// The most that this run needs.
    fn top(&self) -> u64 {
        self.usual_mib().filter(|_| !self.tall).unwrap_or(self.p95)
    }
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
    /// Whether a reclaim moves what it is asked for, or nothing.
    Moves(bool),
    /// Windows in a row in which only the disk is full of work, at this level.
    Disk(u8, u8),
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
        (
            0u8..5,
            any::<bool>(),
            0u8..4,
            any::<bool>(),
            any::<bool>(),
            any::<bool>(),
        ),
    )
        .prop_map(|(prio, p95, norows, prot, wall_s, curve, par, more)| {
            let (keyed, test, lock, usual, tall, warm) = more;
            let rows = norows != 0;
            Plan {
                prio,
                p95: if rows { p95 } else { p95.min(1024) },
                rows,
                protected: rows && prot == 0,
                wall_s,
                curve,
                par,
                keyed: keyed == 0,
                test,
                lock: lock == 0,
                usual,
                tall,
                warm,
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
        1 => any::<bool>().prop_map(Op::Moves),
        1 => (8u8..10, 10u8..40).prop_map(|(l, n)| Op::Disk(l, n)),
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
    /// The pressure its freeze was for.
    signal: Option<Signal>,
    /// What it has in swap; it comes back when the job runs again.
    swapped: u64,
    /// Its last reclaim moved nothing.
    dry: bool,
}

impl Live {
    fn new(id: JobId, plan: Plan) -> Live {
        Live {
            id,
            plan,
            run_ms: 0,
            slowed: false,
            frozen_since: None,
            frozen_for: None,
            freezes: 0,
            cool_until: 0,
            signal: None,
            swapped: 0,
            dry: false,
        }
    }

    /// The memory it holds: what it needs, less what is in swap.
    fn held(&self) -> u64 {
        self.need().saturating_sub(self.swapped)
    }

    /// MIB MiB of it are pushed to swap, if this machine MOVES anything and the job may use swap.
    fn push(&mut self, mib: u64, moves: bool) {
        let moved = if moves && !self.plan.keyed {
            mib.min(self.held())
        } else {
            0
        };
        self.swapped += moved;
        self.dry = moved == 0;
    }

    /// MS ms pass: a job that runs goes on, and has its memory back.
    fn run(&mut self, ms: u64) {
        if self.frozen_since.is_none() {
            self.run_ms += ms;
            self.swapped = 0;
        }
    }

    fn need(&self) -> u64 {
        let t = (self.run_ms as f64 / (self.plan.wall_s * 1000) as f64).min(1.0);
        let shape = match self.plan.curve {
            0 => t,
            1 => t * t * t,
            _ => t.sqrt(),
        };
        (self.plan.top() as f64 * shape) as u64
    }
}

fn est_of(p: &Plan) -> KeyEstimate {
    KeyEstimate {
        mem_p95_mib: p.rows.then_some(p.p95),
        mem_usual_mib: p.usual_mib().filter(|_| !p.protected),
        wall_p50_s: Some(if p.warm {
            p.wall_s as f64 * 73.0 / 985.0
        } else {
            p.wall_s as f64
        }),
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
    moves: bool,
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
    /// How many jobs near their end were paused for memory beside another.
    late: usize,
    /// The invariant that every step is checked against, beside those of [`check`].
    watch: Watch,
    ctl: Ctl,
}

/// The invariants of a started job (a job that started goes before a job that waits).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Watch {
    #[default]
    None,
    /// A waiting job changes who starts, never what happens to a job that runs.
    WaitingChangesNothing,
    /// After each step one job runs, or an action lets one go on.
    OneRuns,
    /// No step has an action and its opposite for one job.
    NoUndo,
}

/// The actions of ACTS on a job that runs or is paused.
fn on_jobs(acts: &[Action]) -> Vec<Action> {
    acts.iter()
        .filter(|a| {
            matches!(
                a,
                Action::Slow { .. }
                    | Action::Unslow { .. }
                    | Action::Freeze { .. }
                    | Action::Reclaim { .. }
                    | Action::Thaw { .. }
                    | Action::Shed { .. }
                    | Action::KillPresent { .. }
            )
        })
        .cloned()
        .collect()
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
            moves: true,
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
            late: 0,
            watch: Watch::None,
            ctl: Ctl::start(&Facts {
                now_ms: 0,
                role: MachineRole::Shared,
                mode: Mode::Away,
                avail_mib: 0,
                floor_mib: 0,
                ceiling_mib: 0,
                user_need_mib: 0,
                swap_free_mib: 0,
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
        let need: u64 = self.running.iter().map(Live::held).sum();
        let swapped: u64 = self.running.iter().map(|l| l.swapped).sum();
        let locks = self.running.iter().filter(|l| l.plan.lock).count();
        Facts {
            now_ms: self.now,
            role: self.role,
            mode: self.mode,
            avail_mib: (MEM_TOTAL - OTHER).saturating_sub(need),
            floor_mib: FLOOR,
            ceiling_mib: ceiling::machine(MEM_TOTAL, FLOOR, self.role, &self.settings),
            user_need_mib: self.user_need,
            swap_free_mib: if self.swap {
                SWAP.saturating_sub(swapped)
            } else {
                0
            },
            cores: CORES,
            pressure: self.pressure.clone(),
            running: self
                .running
                .iter()
                .map(|l| Running {
                    job: l.id.clone(),
                    priority: Priority::from_number(l.plan.prio),
                    need_mib: l.held(),
                    current_mib: l.held(),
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
                    frozen_signal: l.frozen_since.and(l.signal),
                    swap_mib: l.swapped,
                    push: if l.dry { Push::Dry } else { Push::Can },
                    may_swap: !l.plan.keyed,
                    test_job: l.plan.test,
                    shares_lock: l.plan.lock && locks > 1,
                    read_mib: l.held(),
                    held: false,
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
        let swap = pause_swap_mib(&self.facts());
        self.queue.iter().min_by_key(|p| p.prio).map(|p| RoomHead {
            prio: Priority::from_number(p.prio),
            need_mib: est_of(p).counted_mib(swap).unwrap_or(cache_margin(0)),
        })
    }

    /// One step with its checks, then the actions applied to the model; returns the actions.
    fn feed(&mut self, e: &Event) -> Result<Vec<Action>, TestCaseError> {
        let f = self.facts();
        let c = self.ctl.clone();
        let (n, acts) = step(&c, &f, e, &self.targets, &self.settings);
        check(&c, &f, e, &n, &acts, &self.targets, &self.settings)?;
        self.watched(&c, &f, e, &acts)?;
        self.ctl = n;
        self.late += acts
            .iter()
            .filter(|a| {
                matches!(a, Action::Freeze { job, for_prio: None, reclaim_mib, .. } if *reclaim_mib > 0
                    && f.running.len() > 1
                    && f.running.iter().any(|r| r.job == *job && near_end(r)))
            })
            .count();
        for a in &acts {
            match a {
                Action::Pull { .. } => self.start_pulled(&f)?,
                Action::Slow { job, .. } => self.set(job, |l| l.slowed = true),
                Action::Unslow { job } => self.set(job, |l| l.slowed = false),
                Action::Freeze {
                    job,
                    for_prio,
                    reclaim_mib,
                    ..
                } => {
                    let (now, moves) = (self.now, self.moves);
                    let (why, mib) = (*for_prio, *reclaim_mib);
                    let signal = match &self.ctl.state {
                        State::Freeze {
                            reason: Reason::Over { signal, .. },
                            ..
                        } => Some(*signal),
                        _ => None,
                    };
                    self.set(job, |l| {
                        l.frozen_since = Some(now);
                        l.frozen_for = why;
                        l.signal = signal;
                        l.freezes += 1;
                        if mib > 0 {
                            l.push(mib, moves);
                        }
                    });
                }
                Action::Reclaim { job, mib } => {
                    let (moves, mib) = (self.moves, *mib);
                    self.set(job, |l| l.push(mib, moves));
                }
                Action::Thaw { job } => self.set(job, |l| {
                    l.frozen_since = None;
                    l.frozen_for = None;
                    l.dry = false;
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

    /// The watched invariant for one step of C on F and E that gave ACTS.
    fn watched(&self, c: &Ctl, f: &Facts, e: &Event, acts: &[Action]) -> Result<(), TestCaseError> {
        match self.watch {
            Watch::None => {}
            Watch::WaitingChangesNothing => {
                let (mut alone, mut facts) = (c.clone(), f.clone());
                alone.room_head = None;
                alone.room = None;
                facts.head = None;
                facts.next = None;
                facts.waiting = false;
                let e = match e {
                    Event::Head(_) => &Event::Head(None),
                    e => e,
                };
                let (_, without) = step(&alone, &facts, e, &self.targets, &self.settings);
                prop_assert_eq!(
                    on_jobs(acts),
                    on_jobs(&without),
                    "a waiting job changes the actions on running jobs"
                );
            }
            Watch::OneRuns => {
                let all = !f.running.is_empty()
                    && f.running.iter().all(|r| {
                        let frozen = r.frozen_since_ms.is_some();
                        let freeze = acts
                            .iter()
                            .any(|a| matches!(a, Action::Freeze { job, .. } if *job == r.job));
                        let thaw = acts
                            .iter()
                            .any(|a| matches!(a, Action::Thaw { job } if *job == r.job));
                        (frozen && !thaw) || freeze
                    });
                prop_assert!(!all, "no job runs and none goes on: {acts:?}");
            }
            Watch::NoUndo => {
                for r in &f.running {
                    let has = |want: fn(&Action) -> Option<&JobId>| {
                        acts.iter().filter_map(want).any(|j| *j == r.job)
                    };
                    let slowed = has(|a| match a {
                        Action::Slow { job } => Some(job),
                        _ => None,
                    });
                    let unslowed = has(|a| match a {
                        Action::Unslow { job } => Some(job),
                        _ => None,
                    });
                    let frozen = has(|a| match a {
                        Action::Freeze { job, .. } => Some(job),
                        _ => None,
                    });
                    let thawed = has(|a| match a {
                        Action::Thaw { job } => Some(job),
                        _ => None,
                    });
                    prop_assert!(
                        !(slowed && unslowed) && !(frozen && thawed),
                        "an action and its opposite for {:?}: {acts:?}",
                        r.job
                    );
                }
            }
        }
        Ok(())
    }

    /// The job of a pull: the draining head, else the first of the queue; beside a job that is frozen for memory, the first
    /// one that the hub's rule lets in there and that the runner's admission takes.
    fn start_pulled(&mut self, f: &Facts) -> Result<(), TestCaseError> {
        let drain = f.head.as_ref().is_some_and(|h| h.drain_here);
        let paused: Vec<Priority> = paused_for_memory(f).map(|r| r.priority).collect();
        let plan = if !paused.is_empty() {
            let frame = self.ctl.sent.clone().expect("a step sends its state");
            let at = self.queue.iter().position(|p| {
                let (est, prio) = (est_of(p), Priority::from_number(p.prio));
                holds_for(&frame, &JobId("q".into()), prio, &est, true).is_none()
                    && admit_room(&est, 0, &frame).is_ok()
            });
            let plan = at.map(|i| self.queue.remove(i));
            if let Some(p) = &plan {
                let prio = Priority::from_number(p.prio);
                prop_assert!(
                    paused.iter().all(|a| prio > *a),
                    "invariant 15: only a more important job starts beside a paused one: {prio:?} {paused:?}"
                );
            }
            plan
        } else if drain {
            self.head.take()
        } else if self.queue.is_empty() {
            None
        } else {
            Some(self.queue.remove(0))
        };
        if let Some(plan) = plan {
            let id = self.id();
            self.running.push(Live::new(id, plan));
        }
        Ok(())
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
            l.run(ms);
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
                    per_job_disk: self
                        .running
                        .iter()
                        .enumerate()
                        .map(|(i, j)| (j.id.clone(), 10.0 * (i + 1) as f64))
                        .collect(),
                };
                self.now += WINDOW_MS;
                for l in &mut self.running {
                    l.run(WINDOW_MS);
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
            Op::Moves(m) => {
                self.moves = *m;
                Ok(())
            }
            Op::Disk(level, windows) => {
                for _ in 0..*windows {
                    self.apply(&Op::Window([0, 0, 0, 0, 0, *level, 0], 0))?;
                }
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
fn hold_over(
    tg: &forseti::control::StageTargets,
    f: &Facts,
    s: &SizingSettings,
    mode: Mode,
    c: &Ctl,
) -> bool {
    let mut hold = tg.hold.clone();
    if f.running.is_empty() && mode == Mode::Away {
        hold.remove(&Signal::IoFullSystem);
    }
    if let State::Hold(Reason::Over { signal, .. }) = &c.state
        && let (Some(target), Some(band)) = (hold.get_mut(signal), tg.hold_band.get(signal))
    {
        *target -= band;
    }
    // the machine's own memory pressure holds a start only at a shortage
    hold.retain(|sig, _| acts_for(*sig, f, s));
    stage_over(&hold, f, true)
}

/// The jobs of F that the controller froze for memory.
fn paused_for_memory(f: &Facts) -> impl Iterator<Item = &Running> {
    f.running.iter().filter(|r| {
        r.frozen_since_ms.is_some()
            && r.frozen_for.is_none()
            && r.frozen_signal != Some(Signal::IoFullSystem)
    })
}

/// The jobs of F that the controller froze for the disk.
fn paused_for_disk(f: &Facts) -> impl Iterator<Item = &Running> {
    f.running.iter().filter(|r| {
        r.frozen_since_ms.is_some()
            && r.frozen_for.is_none()
            && r.frozen_signal == Some(Signal::IoFullSystem)
    })
}

/// The growth R may still have, frozen or not: up to the figure that counts here, and up to its p95 for a run that is
/// already over that figure or that was frozen before.
fn growth(r: &Running, f: &Facts) -> u64 {
    if r.est.wall_p95_s.is_some_and(|w| r.elapsed_s >= w) {
        return 0;
    }
    let (seen, usual) = (r.need_mib.max(r.peak_mib), est_mib(&r.est, f));
    let top = if seen > usual || r.freezes > 0 {
        r.est.mem_p95_mib.unwrap_or(usual)
    } else {
        usual
    };
    top.saturating_sub(seen)
}

/// Free for jobs by what the jobs of F really hold, with nothing taken off for what they may still need: what the
/// shortage rules read.
fn held_free(f: &Facts, s: &SizingSettings) -> i64 {
    let (free, terms) = free_for_jobs(f, s);
    free + terms.owed_mib as i64
}

fn near_end(r: &Running) -> bool {
    r.est.wall_p50_s.is_some_and(|w| {
        let past = r.est.wall_p95_s.is_some_and(|p| r.elapsed_s >= p.max(w));
        r.elapsed_s >= NEAR_END * w && !past
    })
}

/// A shortage of memory pauses a job also near its end when it holds more than the need of its start: the figure that counts
/// and its cache margin.
fn over_start_at_a_shortage(r: &Running, f: &Facts, s: &SizingSettings) -> bool {
    let e = est_mib(&r.est, f);
    let need = e + e.div_ceil(10).max(s.cache_margin_mib);
    held_free(f, s) < s.cache_margin_mib as i64 && r.need_mib + r.swap_mib > need
}

/// The jobs of F that a freeze for memory can help, on a machine with no user at it (the design, 5.3.5). A cooldown takes
/// none out: it only says who goes first.
fn helped<'a>(f: &'a Facts, s: &SizingSettings) -> Vec<&'a Running> {
    let margin = s.cache_margin_mib as i64;
    let lack = (margin + margin / 4 - held_free(f, s)).max(1) as u64;
    let runs = |r: &&Running| r.frozen_since_ms.is_none();
    if f.running.iter().filter(runs).count() < 2 {
        return vec![];
    }
    f.running
        .iter()
        .filter(runs)
        .filter(|r| r.need_mib > 0 && !r.est.protected)
        .filter(|r| !near_end(r) || over_start_at_a_shortage(r, f, s))
        .filter(|r| r.may_swap && !r.shares_lock)
        .filter(|r| f.swap_free_mib >= r.need_mib.min(lack))
        .collect()
}

/// The value of S as the design defines it (5.3.2): with PSI, the memory row is the most stalled of the cgroups outside
/// the work slice and the jobs, never the system's file.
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

/// Whether a stage may act on a job for S (the design, 5.3.5): the machine's own memory pressure acts only when what the
/// jobs hold leaves less than the cache margin free.
fn acts_for(sig: Signal, f: &Facts, s: &SizingSettings) -> bool {
    !f.psi
        || !matches!(sig, Signal::MemSomeSystem | Signal::MemFullWork)
        || held_free(f, s) < s.cache_margin_mib as i64
}

/// The others at a slow target of TG: the user session's signals, and the memory row at a shortage.
fn others_over(tg: &forseti::control::StageTargets, f: &Facts, s: &SizingSettings) -> bool {
    tg.slow.iter().any(|(sg, tv)| {
        (sg.senses_others() || *sg == Signal::MemSomeSystem)
            && acts_for(*sg, f, s)
            && value(*sg, f) >= *tv
    })
}

fn proj(f: &Facts, s: &SizingSettings) -> u64 {
    f.running.iter().map(|r| r.need_mib).sum::<u64>() + owed(f, s)
}

fn fits(f: &Facts, s: &SizingSettings, cand: &KeyEstimate) -> bool {
    let (free, _) = free_for_jobs(f, s);
    let e = est_mib(cand, f);
    // with no job's memory on the machine, the need counts up to what an empty machine admits
    let most = if f.ceiling_mib > 0 && proj(f, s) == 0 && e <= f.ceiling_mib {
        largest_admitted(f.ceiling_mib, s.cache_margin_mib)
    } else {
        u64::MAX
    };
    let need = (e + cache_margin(e)).min(most);
    free > need as i64 && proj(f, s) + e <= f.ceiling_mib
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
                !hold_over(tg, f, s, mode, c),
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
                    || (stage_over(&tg.freeze, f, false)
                        && (f.swap_free_mib == 0
                            || in_cd
                            || after_freeze
                            || f.running.iter().any(|r| !r.may_swap))),
                "invariant 4: the one-job kill needs a stalled user session and no freeze to use"
            );
        }
    }

    // 16. the pause before the stop (the design, 5.3.5): one act in a window; a job is shed only when no freeze helps, and
    // never for the disk; what is frozen for memory can go to swap, and another job runs
    let ends = acts
        .iter()
        .filter(|a| {
            matches!(
                a,
                Action::Shed { .. }
                    | Action::KillPresent { .. }
                    | Action::Freeze { for_prio: None, .. }
            )
        })
        .count();
    prop_assert!(ends <= 1, "invariant 16: one act in a window: {acts:?}");
    let critical = f.pressure.pct.contains_key(&Signal::MemCritical);
    for a in acts {
        match a {
            Action::Shed { .. } if !critical => {
                prop_assert!(
                    helped(f, s)
                        .iter()
                        .all(|r| c.unended.contains(&r.job) || c.refused.contains(&r.job)),
                    "invariant 16: a job is shed only when no freeze can help"
                );
                prop_assert!(
                    !matches!(
                        &n.state,
                        State::Shed {
                            reason: Reason::Over {
                                signal: Signal::IoFullSystem,
                                ..
                            },
                            ..
                        }
                    ),
                    "invariant 16: the disk's pressure never sheds"
                );
            }
            Action::Freeze {
                job,
                reclaim_mib,
                for_prio,
                ..
            } => {
                let r = f.running.iter().find(|r| r.job == *job).unwrap();
                if *reclaim_mib > 0 {
                    prop_assert!(f.swap_free_mib > 0, "invariant 12: no freeze without swap");
                    prop_assert!(r.may_swap, "invariant 16: a keyed job never gives memory");
                }
                if for_prio.is_none() && mode == Mode::Away {
                    prop_assert!(
                        f.running
                            .iter()
                            .any(|o| o.job != *job && o.frozen_since_ms.is_none()),
                        "invariant 16: the last job that runs is never frozen"
                    );
                    prop_assert!(!r.shares_lock, "invariant 16: not one that holds a lock");
                }
            }
            Action::Reclaim { job, mib } => {
                prop_assert!(
                    paused_for_memory(f).any(|r| r.job == *job && r.push == Push::Can),
                    "invariant 16: a reclaim is for a job frozen for memory"
                );
                prop_assert!(*mib > 0 && *mib <= 1024, "invariant 16: one step: {mib}");
            }
            _ => {}
        }
    }
    // every freeze for pressure ends at `freeze-max`: one job in each window, the machine with no user lets it go on
    let past = |r: &Running| {
        r.frozen_since_ms
            .is_some_and(|t| f.now_ms.saturating_sub(t) >= FREEZE_MAX_MS)
    };
    if window
        && mode == Mode::Away
        && (paused_for_memory(f).any(past) || paused_for_disk(f).any(past))
    {
        prop_assert!(
            acts.iter().any(|a| matches!(a, Action::Thaw { .. })),
            "invariant 16: past freeze-max a job goes on"
        );
    }
    // 15. while a job stays frozen for memory the state is no `Fill`, and a start says over which priority
    let stays = paused_for_memory(f).any(|r| {
        !acts
            .iter()
            .any(|a| matches!(a, Action::Thaw { job } | Action::Shed { job } | Action::KillPresent { job } if *job == r.job))
    });
    if stays && !calm {
        prop_assert!(
            n.state != State::Fill,
            "invariant 15: a paused job keeps the machine out of Fill"
        );
        if !pulls.is_empty() {
            let above = n.sent.as_ref().and_then(|s| s.above);
            prop_assert!(
                above.is_some() && above == paused_for_memory(f).map(|r| r.priority).max(),
                "invariant 15: a start beside a paused job names the priority it must be over: {above:?}"
            );
        }
    }

    // 5. owed, from the formula: the growth of each job that is not frozen for pressure, and the swap of each one that was
    // frozen and runs again
    let paused = |r: &&Running| r.frozen_since_ms.is_some() && r.frozen_for.is_none();
    let grow: u64 = f
        .running
        .iter()
        .filter(|r| !paused(r))
        .map(|r| growth(r, f))
        .sum();
    let back: u64 = f
        .running
        .iter()
        .filter(|r| r.frozen_since_ms.is_none() && r.freezes > 0)
        .map(|r| r.swap_mib)
        .sum();
    let want = (grow as f64 * s.owed_share) as u64 + back;
    prop_assert_eq!(owed(f, s), want, "invariant 5: owed");

    // 6. work-conserving
    let in_open_state = matches!(
        c.state,
        State::Fill
            | State::Hold(
                Reason::Over { .. }
                    | Reason::NoFit { .. }
                    | Reason::OverCeiling { .. }
                    | Reason::Settle
                    | Reason::Drain { .. }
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
        && !hold_over(tg, f, s, mode, c)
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
            prop_assert!(
                frozen || r.need_mib > 0,
                "invariant 7: a job that holds no memory is never shed, frozen or killed"
            );
            if !frozen && f.running.len() > 1 {
                let pause = matches!(a, Action::Freeze { for_prio: None, reclaim_mib, .. } if *reclaim_mib > 0)
                    && mode == Mode::Away;
                prop_assert!(
                    !near_end(r) || (pause && over_start_at_a_shortage(r, f, s)),
                    "invariant 7: a near-end job is not acted on while another runs, but for a pause at a shortage when it holds more than its start was given"
                );
            }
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
            "invariant 8: a mode, role or settings event slows and ends no job"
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
    // a job frozen for pressure and a disk that fills are looked at after each window too
    let watched = paused_for_memory(f).next().is_some()
        || paused_for_disk(f).next().is_some()
        || matches!(&n.state, State::Freeze { reason, .. } if !matches!(reason, Reason::PriorityRoom { .. }))
        || n.disk_windows > 0;
    let wants = (!matches!(n.state, State::Fill) && f.waiting) || watched;
    if window {
        prop_assert_eq!(
            arms,
            usize::from(wants),
            "invariant 9: one re-read per window, only while there is something to look at again"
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
                prop_assert!(f.swap_free_mib > 0, "P3: no priority freeze without swap");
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
            let acting = |targets: &BTreeMap<Signal, f64>| {
                targets
                    .iter()
                    .any(|(sg, tv)| acts_for(*sg, f, s) && value(*sg, f) >= *tv)
            };
            let direct = acting(&tg.shed) || acting(&tg.freeze);
            // the others: the user session's signals at their slow targets, and at a shortage the memory row (outside
            // the work slice and the jobs) at the slow target of memory some
            let delayed = matches!(c.state, State::Slow { windows, .. } if windows + 1 >= 4)
                && others_over(tg, f, s);
            let disk = matches!(a, Action::Freeze { reclaim_mib: 0, .. })
                && tg
                    .disk_freeze
                    .is_some_and(|d| value(Signal::IoFullSystem, f) >= d.over);
            prop_assert!(
                direct || delayed || disk || critical,
                "invariant 11: a shed or freeze needs a shed target, or the others after four slow windows"
            );
        }
    }

    // 12. a thaw needs the pressure under the hold target AND memory
    for a in acts {
        if let Action::Thaw { job } = a {
            let r = f.running.iter().find(|r| r.job == *job).unwrap();
            // P4: past `freeze-max` a job thaws, whatever the memory (priority never kills); a room whose freeze freed
            // nothing gives its jobs back
            let room_over = r.frozen_for.is_some() && c.room.is_some() && n.room.is_none();
            if past(r) || room_over {
                continue;
            }
            // no circle of waits: a job that others can wait for, or that is alone, goes on at once
            let for_disk = r.frozen_signal == Some(Signal::IoFullSystem);
            let alone = !f.running.iter().any(|o| o.frozen_since_ms.is_none());
            if r.frozen_for.is_none()
                && (for_disk || mode == Mode::Away)
                && (alone || r.shares_lock)
            {
                continue;
            }
            if r.frozen_for.is_none() && for_disk {
                let io = value(Signal::IoFullSystem, f);
                let windows = r.frozen_since_ms.map_or(0, |t| (f.now_ms - t) / WINDOW_MS);
                prop_assert!(
                    io < 40.0 || windows >= 5,
                    "invariant 12: a disk pause ends at a calm disk or after its look: {io} {windows}"
                );
                continue;
            }
            // it asks for what it has in swap and what it may still grow, never for what it still holds
            let ask = r.swap_mib + growth(r, f) + cache_margin(r.est.mem_p95_mib.unwrap_or(0));
            if r.frozen_for.is_none() && mode == Mode::Away {
                prop_assert!(
                    free_for_jobs(f, s).0 > ask as i64,
                    "invariant 12: a thaw needs memory"
                );
                continue;
            }
            prop_assert!(
                !hold_over(tg, f, s, mode, c),
                "invariant 12: a thaw needs the pressure under the hold targets"
            );
            prop_assert!(f.avail_mib > ask, "invariant 12: a thaw needs memory");
        }
    }
    // the cooldown is the job's record's: each thaw (and each refused freeze) gives one, for `serve` to write. A job in its
    // cooldown is frozen only for a shortage of memory, and only when no job of its priority or a lower one is out of it
    for a in acts {
        if let Action::Thaw { job } = a {
            prop_assert!(
                acts.iter()
                    .any(|x| matches!(x, Action::Cool { job: j, until_ms } if j == job && *until_ms > f.now_ms)),
                "invariant 12: a thaw starts the job's cooldown"
            );
        }
        if let Action::Freeze {
            job,
            reclaim_mib,
            for_prio,
            ..
        } = a
        {
            let r = f.running.iter().find(|r| r.job == *job).unwrap();
            let for_memory = mode == Mode::Away && for_prio.is_none() && *reclaim_mib > 0;
            let other = |o: &&Running| {
                o.priority <= r.priority
                    && o.cool_until_ms <= f.now_ms
                    && !c.unended.contains(&o.job)
                    && !c.refused.contains(&o.job)
            };
            prop_assert!(
                r.cool_until_ms <= f.now_ms || (for_memory && !helped(f, s).iter().any(other)),
                "invariant 12: the cooldown chooses between jobs of one priority"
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

    // 14. a slow of the pressure rules needs the others at a slow target, and the machine's own pressure counts only at a
    // shortage (the design, 5.3.2 and 5.3.5); a memory hold names the others' value (never the system's own file)
    if n.room.is_none() && acts.iter().any(|a| matches!(a, Action::Slow { .. })) {
        prop_assert!(
            others_over(tg, f, s),
            "invariant 14: no slow for memory pressure while memory is free"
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

/// [D] (the manager, 2026-12-24: two builds that start together, one is frozen, goes on, and is frozen again) Two tall builds
/// whose usual needs fit together and whose real needs do not: no build is stopped, both end, and the cooldown bounds the
/// freezes to one for each `freeze-max` of the run and one more for each build. The builds reach the one exception of
/// invariant 7 (a job near its end that holds more than its start was given is paused), which the short jobs of
/// `controller_invariants` do not.
#[test]
fn two_builds_that_start_together_take_turns_and_both_end() {
    let pairs = (
        14_500u64..16_000,
        (100u64..1500, 100u64..1500),
        (0u8..3, 0u8..3),
        any::<bool>(),
        any::<bool>(),
    );
    let late = std::cell::Cell::new(0);
    let mut runner = TestRunner::new(ProptestConfig {
        source_file: Some(file!()),
        ..ProptestConfig::with_cases(2000)
    });
    let held = runner.run(&pairs, |(p95, walls, curves, moves, warm)| {
        let w = two_builds(p95, walls, curves, moves, warm)?;
        late.set(late.get() + w.late);
        Ok(())
    });
    if let Err(e) = held {
        panic!("{e}\n{runner}");
    }
    assert!(
        late.get() > 0,
        "no build near its end that holds more than its start was given was paused"
    );
}

/// The run of two tall builds of P95 MiB with their WALLS and CURVES, to the end of both.
fn two_builds(
    p95: u64,
    walls: (u64, u64),
    curves: (u8, u8),
    moves: bool,
    warm: bool,
) -> Result<World, TestCaseError> {
    let mut w = World::new(true, false, true, true, 1024);
    w.moves = moves;
    let build = |wall_s, curve| Plan {
        prio: 3,
        p95,
        rows: true,
        protected: false,
        wall_s,
        curve,
        par: 4,
        keyed: false,
        test: false,
        lock: false,
        usual: true,
        tall: true,
        warm,
    };
    w.queue = vec![build(walls.0, curves.0), build(walls.1, curves.1)];
    for _ in 0..4 {
        w.apply(&Op::Window([0; 7], 0))?;
    }
    prop_assert!(w.queue.is_empty(), "both start: {:?}", w.ctl.state);
    let (mut freezes, mut stopped, mut windows) = (0, 0, 0u64);
    while !w.running.is_empty() && windows < 6000 {
        let short = held_free(&w.facts(), &w.settings) < w.settings.cache_margin_mib as i64;
        let before: u32 = w.running.iter().map(|l| l.freezes).sum();
        let ids = w.running.len();
        let ended = w
            .running
            .iter()
            .filter(|l| l.run_ms + WINDOW_MS >= l.plan.wall_s * 1000 && l.frozen_since.is_none())
            .count();
        let level = if short { 9 } else { 0 };
        w.apply(&Op::Window([level, level, 0, 0, 0, 0, 0], 0))?;
        let after: u32 = w.running.iter().map(|l| l.freezes).sum();
        freezes += after.saturating_sub(before);
        stopped += (ids - w.running.len()).saturating_sub(ended);
        windows += 1;
    }
    prop_assert!(w.running.is_empty(), "both builds end");
    if moves {
        prop_assert_eq!(stopped, 0, "no build is stopped");
    }
    let most = 2 + windows * WINDOW_MS / FREEZE_MAX_MS;
    prop_assert!(
        u64::from(freezes) <= most,
        "{} freezes in {} windows, at most {}",
        freezes,
        windows,
        most
    );
    Ok(w)
}

/// [D] (the ruling of 2026-12-29: a job in its cooldown is paused before any job is ended) Three large builds that do not fit
/// together, each in its cooldown for the whole run: in each window one of them goes on, none is ended, and each ends within
/// the time that they need one after the other. So no two of them change places with no work done.
#[test]
fn three_jobs_that_are_always_in_their_cooldown_all_end_in_the_time_of_their_work() {
    let cases = (
        10_800u64..12_000,
        proptest::array::uniform3(100u64..900),
        proptest::array::uniform3(0u8..3),
        proptest::array::uniform3(3u8..=5),
    );
    let paused = std::cell::Cell::new(0u32);
    let mut runner = TestRunner::new(ProptestConfig {
        source_file: Some(file!()),
        ..ProptestConfig::with_cases(1000)
    });
    let held = runner.run(&cases, |(p95, walls, curves, prios)| {
        paused.set(paused.get() + always_cooling(p95, walls, curves, prios)?);
        Ok(())
    });
    if let Err(e) = held {
        panic!("{e}\n{runner}");
    }
    assert!(paused.get() > 0, "no job was paused in its cooldown");
}

/// The run of three builds of P95 MiB with their WALLS, CURVES and PRIOS, each in its cooldown at each step: the number of
/// pauses.
fn always_cooling(
    p95: u64,
    walls: [u64; 3],
    curves: [u8; 3],
    prios: [u8; 3],
) -> Result<u32, TestCaseError> {
    let mut w = World::new(true, false, true, true, 1024);
    for ((wall_s, curve), prio) in walls.into_iter().zip(curves).zip(prios) {
        let plan = Plan {
            prio,
            p95,
            rows: true,
            protected: false,
            wall_s,
            curve,
            par: 4,
            keyed: false,
            test: false,
            lock: false,
            usual: true,
            tall: true,
            warm: false,
        };
        let id = w.id();
        w.running.push(Live::new(id, plan));
    }
    // the windows of the work of all three, one after the other, and one for each end
    let bound: u64 = walls
        .iter()
        .map(|s| (s * 1000).div_ceil(WINDOW_MS))
        .sum::<u64>()
        + 3;
    let (mut windows, mut pauses) = (0, 0);
    while !w.running.is_empty() {
        prop_assert!(
            windows < bound,
            "a job waits longer than all the work: {bound}"
        );
        for l in &mut w.running {
            l.cool_until = w.now + FREEZE_MAX_MS;
        }
        let before: BTreeMap<JobId, (u64, u64, u32)> = w
            .running
            .iter()
            .map(|l| (l.id.clone(), (l.run_ms, l.plan.wall_s * 1000, l.freezes)))
            .collect();
        let short = held_free(&w.facts(), &w.settings) < w.settings.cache_margin_mib as i64;
        let level = if short { 9 } else { 0 };
        w.apply(&Op::Window([level, level, 0, 0, 0, 0, 0], 0))?;
        windows += 1;
        let mut went_on = false;
        for (id, (ran, wall, freezes)) in before {
            match w.running.iter().find(|l| l.id == id) {
                Some(l) => {
                    went_on |= l.run_ms > ran;
                    pauses += l.freezes - freezes;
                }
                None => {
                    prop_assert!(ran + WINDOW_MS >= wall, "{id:?} was ended");
                    went_on = true;
                }
            }
        }
        prop_assert!(went_on, "window {windows}: no job goes on");
    }
    Ok(pauses)
}

/// A build of priority PRIO that needs up to P95 MiB and runs WALL_S seconds.
fn build_of(prio: u8, p95: u64, wall_s: u64) -> Plan {
    Plan {
        prio,
        p95,
        rows: true,
        protected: false,
        wall_s,
        curve: 2,
        par: 4,
        keyed: false,
        test: false,
        lock: false,
        usual: false,
        tall: true,
        warm: false,
    }
}

impl World {
    /// A running job of PLAN that did PART percent of its time.
    fn put(&mut self, plan: Plan, part: u64) {
        let id = self.id();
        let run_ms = plan.wall_s * 10 * part;
        self.running.push(Live {
            run_ms,
            ..Live::new(id, plan)
        });
    }

    /// PLAN waits in the hub's queue, which tells its head.
    fn waits(&mut self, plan: Plan) -> Result<(), TestCaseError> {
        self.queue.push(plan);
        self.deliver(Event::JobWaiting)?;
        self.deliver(Event::Head(self.room_head()))
    }

    /// N calm windows.
    fn calm(&mut self, n: u64) -> Result<(), TestCaseError> {
        for _ in 0..n {
            self.apply(&Op::Window([0; 7], 0))?;
        }
        Ok(())
    }
}

/// The night of 28 December: two lower builds that hold about 9,900 MiB each, and then an urgent build that needs 21,238.
fn night(watch: Watch) -> Result<World, TestCaseError> {
    let mut w = World::new(true, false, true, true, 1024);
    w.put(build_of(3, 11_000, 3000), 80);
    w.put(build_of(3, 11_000, 3000), 80);
    w.calm(2)?;
    w.watch = watch;
    w.waits(build_of(1, 19_300, 3000))?;
    Ok(w)
}

fn holds(run: Result<(), TestCaseError>) {
    if let Err(e) = run {
        panic!("{e}");
    }
}

/// [D] The urgent build waits and the two builds go on as if it did not.
#[test]
fn a_waiting_urgent_build_changes_nothing_on_the_running_builds() {
    holds((|| night(Watch::WaitingChangesNothing)?.calm(30))());
}

/// [D] While the urgent build waits, one build runs: not five pauses in a row with all standing still.
#[test]
fn with_an_urgent_build_waiting_one_build_always_runs() {
    holds((|| night(Watch::OneRuns)?.calm(900))());
}

/// [D] A second urgent build, while a first one runs that grows and a small lower job runs beside: no step slows and
/// unslows, or pauses and lets go, one job.
#[test]
fn no_action_is_undone_in_the_same_step() {
    holds((|| {
        let mut w = World::new(true, false, true, true, 1024);
        w.put(build_of(3, 11_000, 3000), 80);
        w.calm(2)?;
        w.watch = Watch::NoUndo;
        w.waits(build_of(1, 24_000, 3000))?;
        w.calm(4)?;
        w.queue.clear();
        w.put(build_of(1, 16_000, 3000), 1);
        w.put(build_of(3, 5000, 3000), 80);
        w.waits(build_of(1, 14_000, 3000))?;
        w.calm(40)
    })());
}

/// [D] A job that the controller paused goes on by `freeze-max` and one look, also when the urgent build started and
/// nothing else waits.
#[test]
fn a_paused_job_goes_on_by_freeze_max_when_nothing_waits() {
    holds((|| {
        let mut w = night(Watch::None)?;
        w.calm(3)?;
        w.queue.clear();
        w.put(build_of(1, 19_300, 3000), 1);
        w.deliver(Event::Head(None))?;
        for _ in 0..(FREEZE_MAX_MS / WINDOW_MS + 5) {
            w.tick(WINDOW_MS)?;
        }
        prop_assert!(
            w.running.iter().all(|l| l.frozen_since.is_none()),
            "a job is still paused after freeze-max"
        );
        Ok(())
    })());
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]

    /// [D] After each step one job runs or goes on, over random traces.
    #[test]
    fn after_each_step_one_job_runs(
        swap in any::<bool>(),
        ops in proptest::collection::vec(op(), 1..60),
    ) {
        let mut w = World::new(true, false, swap, true, 1024);
        w.watch = Watch::OneRuns;
        for o in &ops {
            w.apply(o)?;
        }
    }

    /// [D] A job that waits changes who starts, never what happens to a job that runs, over random traces.
    #[test]
    fn a_waiting_job_changes_no_action_on_a_running_job(
        swap in any::<bool>(),
        ops in proptest::collection::vec(op(), 1..60),
    ) {
        let mut w = World::new(true, false, swap, true, 1024);
        w.watch = Watch::WaitingChangesNothing;
        for o in &ops {
            w.apply(o)?;
        }
    }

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
        // frozen. With PSI the system's own file reads 80 % (the c41 fault): it never holds a start and keeps no slow (the
        // design, 5.3.2 and 5.3.5)
        w.queue.clear();
        w.head = None;
        w.pressure = Pressure::default();
        w.deliver(Event::Head(None))?;
        let own = if psi { 9 } else { 0 };
        for i in 0..330 {
            // a paused job may wait for the memory of the others until they end, or until `freeze-max` (300 windows)
            if i >= 80 && w.running.iter().all(|l| l.frozen_since.is_none()) {
                break;
            }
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
            let plan = Plan { p95: *need, rows: true, ..job.clone() };
            w.running.push(Live {
                run_ms: job.wall_s * 1000,
                ..Live::new(JobId(format!("r{i}")), plan)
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
