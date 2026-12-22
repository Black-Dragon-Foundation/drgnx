//! An attempt's start (serve frame loop design, item 2): the owner reads what `start` asks of it, and the checkout, the
//! output folders, the island, the units listing and the launch run on the `serve-attempt` class, holding the attempt;
//! the owner records what they made and tells the hub.

use super::attempts::{self, Meta};
use super::calls::{self, AttemptKey};
use super::phase::{Act, Event, Phase};
use super::platform::{LaunchReq, ViewMount};
use super::units::Hashed;
use super::work::Ctx;
use super::{Next, Pins, PoolLent, Prepared, Serve, SyncIn, UNITS_WAIT_S, now_s, slot};
use crate::linux::phases;
use crate::proto::{Frame, JobRef, OutputSpec, ProgramDigest, Then};
use forseti::Verdict;
use forseti::phase_row::name;
use forseti::unitkey::UnitView;
use std::io::Write;

/// The folder of an attempt's view table, in its folder; the container sees it as `/run/drgnx/view.d`.
const VIEW_TABLE: &str = "view.d";

/// What the hub's `units-plan` holds for the run: its command and the views of the units that run.
pub(super) struct Plan {
    argv: Option<Vec<String>>,
    views: Vec<UnitView>,
}

impl Plan {
    /// An event with no plan in it (the build's end, the deadline).
    fn none() -> Plan {
        Plan {
            argv: None,
            views: vec![],
        }
    }
}

/// What phase B needs to make its view: the stage's output spec, what the build made, and the plan's views.
pub(super) struct ViewPlan {
    output: OutputSpec,
    programs: Vec<ProgramDigest>,
    views: Vec<UnitView>,
}

/// Appends BYTES to the attempt's log in DIR (the output of a phase that no job-exec watched). A write that fails is
/// said and the attempt goes on.
pub(super) fn append_log(b: &saman::Blocking, dir: &std::path::Path, bytes: &[u8]) {
    let done = eitri::open_append(b, dir.join(attempts::LOG).as_path(), Some(0o644))
        .map_err(std::io::Error::from)
        .and_then(|mut f| f.write_all(bytes));
    if let Err(e) = done {
        annall::eline!("sleipnir serve: the attempt's log: {e}");
    }
}

impl Prepared {
    /// The launch request of the attempt as it stands, for a call that runs a command in its container; none when it has
    /// no source.
    fn req(&self, role: forseti::MachineRole) -> Option<LaunchReq> {
        let src = self.src.as_ref().ok()?;
        Some(LaunchReq {
            dir: self.dir.clone(),
            meta: self.meta.clone(),
            src: src.clone(),
            image: self.image.clone(),
            env: self.env.clone(),
            net_hosts: self.net_hosts.clone(),
            pins: self.pins.clone(),
            parser: self.parser.clone(),
            git_ro: self.git_ro.clone(),
            jobserver: self.jobserver.clone(),
            pooled: self.pooled.clone(),
            guard_mib: self.guard_mib,
            role,
            view: None,
        })
    }
}

/// The phase NAME that LAP started, ended now, noted in the attempt's folder DIR for job-exec to put into its result. A
/// phase time is a measure: a note that fails is said and the attempt goes on.
fn note_phase(b: &saman::Blocking, dir: &std::path::Path, n: &str, lap: &stund::Lap) {
    if let Err(e) = phases::note(b, dir, phases::row(n, lap)) {
        annall::eline!("sleipnir serve: the phase {n}: {e}");
    }
}

/// What a `start` made of an attempt: parked for the hub's units plan (with the `units` frame), waiting for a pool
/// folder's settle, or launched.
enum Started {
    Parked(Box<Prepared>, Box<Frame>, Option<OutputSpec>),
    Waits(Box<Checked>),
    Launched(Launched),
}

/// An attempt whose checkout is made, before its output folders: what a start that waits for a pool folder's settle
/// keeps until the settle's end ([`Serve::settled_starts`]).
pub(super) struct Checked {
    dir: std::path::PathBuf,
    meta: Meta,
    src: villa::Result<std::path::PathBuf>,
    tree: Vec<(String, String)>,
    ask: StartAsk,
    git_ro: Option<slot::GitRo>,
    jobserver: Option<std::path::PathBuf>,
    slot_held: Option<slot::Held>,
    units: Option<UnitsAsked>,
    /// The `outputs-borrow` phase, from the first try.
    borrow: stund::Lap,
    /// The pool folders whose merge or walk the start waits for (none until a borrow met one): the settle scheduler's
    /// demand of the runner's own starts.
    pub(super) waits_for: Vec<String>,
}

impl Checked {
    /// The demand of this waiting start: one job, at its priority and with its dependents, for each folder it waits for.
    pub(super) fn demand(&self) -> Vec<forseti::settle::Demand> {
        self.waits_for
            .iter()
            .map(|f| forseti::settle::Demand {
                folder: f.clone(),
                priority: self.meta.priority,
                dependents: self.meta.spec.derived.dependents,
                waiting: 1,
            })
            .collect()
    }
}

/// How long a start waits for a pool folder's merge or walk before it ends `infra: setup`, seconds. A deadline: the
/// settle's end is the event that wakes the start, and this bound is only for a settle that never comes (a merge that
/// hangs on a disk); the longest merge seen took 211 s (desktop, 2026-12-21).
pub(super) const MERGE_WAIT_S: u64 = 900;

/// What a launch did.
enum Launched {
    Ok {
        unit: String,
        at: u64,
        meta: Box<Meta>,
        ran_in: Option<String>,
        slot_held: Option<slot::Held>,
        lent: Option<PoolLent>,
    },
    /// It couldn't start: its result says why (`infra: setup`, or the pack's refusal).
    Failed,
}

/// Why a check's stage that the hub started with no inputs synced did not run (`infra: setup`).
const NO_INPUTS: &str =
    "the stage was started with no inputs synced: it never runs on an empty source";

/// What `start` asks of an attempt beyond its record.
pub(super) struct StartAsk {
    pub image: Option<String>,
    pub env: Vec<(String, String)>,
    pub net_hosts: Vec<String>,
    pub net: Vec<String>,
    pub pins: Pins,
    pub parser: String,
}

/// The parts of a start the owner hands its call.
struct StartIn {
    dir: std::path::PathBuf,
    meta: Meta,
    sync: Option<SyncIn>,
    ask: StartAsk,
    jobserver: Option<std::path::PathBuf>,
    /// The island set on (its CPUs) or off before the job starts, when that changes.
    island: Option<Option<String>>,
    /// The units command the hub sent for it (`units-ask`).
    units: Option<UnitsAsked>,
}

/// What a `units-ask` says: the listing's command, and the output keys' spec of a stage that has them.
pub(super) type UnitsAsked = (Vec<String>, Option<OutputSpec>);

impl Ctx {
    /// The work of a `start`: the checkout (synced inputs: the slot or a private copy of it; none: an empty source),
    /// the island, the output folders, then the units listing (the attempt parks for the hub's plan) or the launch.
    fn start(&self, b: &saman::Blocking, s: StartIn) -> Started {
        let StartIn {
            dir,
            mut meta,
            sync,
            ask,
            jobserver,
            island,
            units,
        } = s;
        let mut slot_held = None;
        let mut git_ro = None;
        let mut tree = vec![];
        let lap = stund::Lap::start();
        let src = match &sync {
            Some(s) => self
                .checkout(b, &dir, &meta, s)
                .map(|c| {
                    meta.slot = Some(c.slot);
                    slot_held = c.held;
                    git_ro = c.git_ro;
                    tree = c.tree;
                    meta.no_trace = c.no_trace;
                    c.src
                })
                .map_err(villa::Error::unavailable),
            // a check's stage (a pack job that builds no artifact) reads its tree's synced inputs: started with none, it
            // would run on the attempt's empty source and fail as the project's own error
            None if meta.spec.derived.expand && meta.spec.derived.build.is_none() => {
                Err(villa::Error::unavailable(NO_INPUTS))
            }
            None => Ok(dir.join("src")),
        };
        if sync.is_some() {
            note_phase(b, &dir, name::CHECKOUT, &lap);
        }
        // the slot instance and its build dir join the disk register, or are used again
        if let Some((_, n)) = meta.slot.as_deref().and_then(slot::split_instance) {
            self.register_slot(b, &meta.spec, n);
        }
        // work leaves the island before the timing job starts on it
        if let Some(on) = island
            && let Err(e) = self.platform.island(b, on.as_deref())
        {
            annall::eline!("sleipnir serve: the timing island: {e}");
        }
        self.borrow_and_launch(
            b,
            Checked {
                dir,
                meta,
                src,
                tree,
                ask,
                git_ro,
                jobserver,
                slot_held,
                units,
                borrow: stund::Lap::start(),
                waits_for: vec![],
            },
        )
    }

    /// The rest of a start once its checkout is made (C): the output folders (mountpoints in the source, and the pool's
    /// folders for the pooled outputs), then the units listing (the attempt parks for the hub's plan) or the launch. A
    /// pool folder that waits for its merge or its walk gives no folder now: the attempt waits for the settle's end
    /// ([`Started::Waits`]) and never builds in a folder of its own for it. The `outputs-borrow` phase runs from the first
    /// try to the borrow.
    fn borrow_and_launch(&self, b: &saman::Blocking, mut c: Checked) -> Started {
        let lent = match c.src.as_ref() {
            Ok(s) => match self.lend(b, &c.dir, &c.meta, s, c.tree.clone()) {
                Ok(lent) => lent,
                Err(super::work::MergeWaits(folders)) => {
                    c.waits_for = folders;
                    return Started::Waits(Box::new(c));
                }
            },
            Err(_) => None,
        };
        let Checked {
            dir,
            meta,
            src,
            ask,
            git_ro,
            jobserver,
            slot_held,
            units,
            borrow,
            ..
        } = c;
        note_phase(b, &dir, name::OUTPUTS_BORROW, &borrow);
        let pooled: Vec<crate::sync::outputs::Pooled> = lent
            .iter()
            .flat_map(|p| p.leases.iter().map(crate::sync::outputs::Lease::pooled))
            .collect();
        let guard_mib = self.guard_mib(b, meta.grant.mem_cap_mib);
        let prep = Prepared {
            dir,
            meta,
            src,
            image: ask.image,
            env: ask.env,
            net_hosts: ask.net_hosts,
            net: ask.net,
            pins: ask.pins,
            parser: ask.parser,
            git_ro,
            jobserver,
            pooled,
            guard_mib,
            lent,
            slot_held,
            view: None,
        };
        // a stage that keeps pass records per unit: list its units in the attempt's own container, tell the hub, and
        // wait for its plan (`units-plan`) before the job runs
        if let (Some((argv, output)), Some(req)) = (units, prep.req(self.limits.role)) {
            let listed = if argv.is_empty() {
                Ok(String::new())
            } else {
                self.platform.list_units(b, &req, &argv)
            };
            let r = prep.meta.r.clone();
            let frame = match listed {
                Ok(text) => Frame::units_listed(r, text, None),
                Err(e) => Frame::units_listed(r, String::new(), Some(e.to_string())),
            };
            return Started::Parked(Box::new(prep), Box::new(frame), output);
        }
        Started::Launched(self.launch(b, prep, None))
    }

    /// Launches the prepared attempt P: its record says its unit and start; one that can't start ends `infra: setup` (or `infra: pack`), never runs some other way.
    fn launch(&self, b: &saman::Blocking, p: Prepared, vplan: Option<ViewPlan>) -> Launched {
        let Prepared {
            dir,
            mut meta,
            src,
            image,
            env,
            net_hosts,
            net,
            pins,
            parser,
            git_ro,
            jobserver,
            guard_mib,
            pooled,
            lent,
            slot_held,
            view,
        } = p;
        let ran_in = image.clone();
        let lap = stund::Lap::start();
        let launched = src.and_then(|src| {
            // the runner's own check of the hub's hosts, whatever the hub sent (a pack job: only what its entry declares
            // and the project's `net` list covers)
            crate::net::check_launch_hosts(
                meta.spec.derived.expand,
                &meta.spec.derived.hosts,
                &net_hosts,
                &net,
            )?;
            let mut req = LaunchReq {
                dir: dir.clone(),
                meta: meta.clone(),
                src,
                image,
                env,
                net_hosts,
                pins,
                parser,
                git_ro,
                jobserver,
                pooled,
                guard_mib,
                role: self.limits.role,
                view,
            };
            if let Some(v) = &vplan {
                self.attach_view(b, &mut req, v)?;
            }
            self.platform.launch(b, &req)
        });
        note_phase(b, &dir, name::LAUNCH, &lap);
        match launched {
            Ok((unit, _pid)) => {
                let at = now_s();
                meta.unit = Some(unit.clone());
                if let Err(e) = meta.record.step(forseti::attempt::Event::Launch { at }) {
                    annall::eline!("sleipnir serve: {e}");
                }
                if let Err(e) = attempts::write_meta(b, &dir, &meta) {
                    annall::eline!("sleipnir serve: the attempt's record: {e}");
                }
                Launched::Ok {
                    unit,
                    at,
                    meta: Box::new(meta),
                    ran_in,
                    slot_held,
                    lent,
                }
            }
            Err(why) => {
                self.setup_failed(
                    b,
                    &dir,
                    &meta,
                    &why.to_string(),
                    forseti::classify::cant_start(&why),
                );
                Launched::Failed
            }
        }
    }
}

impl Ctx {
    /// Phase B's view: the table of the plan's views (the runner writes what the plan holds and computes no entry), the
    /// mount of its folder in REQ, and the preset's hook variable that puts the wrapper in front of each test process.
    fn attach_view(
        &self,
        b: &saman::Blocking,
        req: &mut LaunchReq,
        v: &ViewPlan,
    ) -> villa::Result<()> {
        let mut classes = self.platform.view_classes(b, req)?.ok_or_else(|| {
            villa::Error::unavailable("this runner makes no view for the attempt")
        })?;
        classes.skip_args = v.output.view_skip_args.clone();
        let table = req.dir.join(VIEW_TABLE);
        crate::viewtable::write_table(b, &table, &classes, &v.views, &v.programs)?;
        if let Some(var) = &v.output.view_hook_env {
            req.env.push((var.clone(), crate::viewtable::HELPER.into()));
        }
        // the wrapper's records of the views it could not make: a folder of the attempt's own, writable in the container
        let failures = req.dir.join(crate::viewtable::FAILURES_FOLDER);
        eitri::fs::create_dir_all(b, &failures)
            .map_err(|e| villa::Error::io(format!("{}: {e}", failures.display())))?;
        // the wrapper's records of the programs it hashed: also a folder of the attempt's own
        let seen = req.dir.join(crate::viewtable::SEEN_FOLDER);
        eitri::fs::create_dir_all(b, &seen)
            .map_err(|e| villa::Error::io(format!("{}: {e}", seen.display())))?;
        req.view = Some(ViewMount {
            table,
            failures,
            seen,
        });
        Ok(())
    }
}

impl<W: Write + 'static> Serve<W> {
    /// The hub's `start` for attempt R: a job that takes part in the machine's jobserver waits for its pool while it is
    /// made ([`Serve::jobserver_open`]); then [`Serve::start_with`].
    pub(super) fn start(&mut self, b: &saman::Blocking, r: &JobRef, ask: StartAsk) -> Next {
        let Some(l) = self.find(r) else {
            annall::eline!("sleipnir serve: start for an attempt not admitted here: {r:?}");
            return Next::Go;
        };
        if !l.meta.spec.derived.jobserver {
            return self.start_with(r, ask, None);
        }
        // its own fifo: made with the job's first start, kept with the job until its end
        match self.pool_jobs.get(&r.job).and_then(|e| e.fifo_path()) {
            Some(fifo) => self.start_with(r, ask, Some(fifo)),
            None => self.pool_open(b, r.clone(), ask),
        }
    }

    /// Attempt R starts as ASK says, with the jobserver's fifo JOBSERVER when it takes part: on the attempt class,
    /// holding the attempt.
    pub(super) fn start_with(
        &mut self,
        r: &JobRef,
        ask: StartAsk,
        jobserver: Option<std::path::PathBuf>,
    ) -> Next {
        let Some(l) = self.find(r) else {
            return Next::Go;
        };
        // an attempt cancelled or ended while it waited for the jobserver does not start
        if l.meta.started().is_some() || l.fetching || l.ended() {
            return Next::Go;
        }
        let (dir, meta, sync) = (l.dir.clone(), l.meta.clone(), l.sync.clone());
        let mut ask = ask;
        let timing = matches!(meta.spec.lane, forseti::Lane::Timing { pinned: Some(_) })
            && self.cfg.island.is_some();
        if let Some(island) = self.cfg.island.clone().filter(|_| timing) {
            // its harness checks its CPUs by this before it measures
            ask.env.push(("DRGNX_PERF_ISLAND".into(), island));
        }
        // the island goes on for a timing job before it starts (set here as asked: the call sets it)
        let island = if timing { self.island_change() } else { None };
        let key: AttemptKey = (r.job.clone(), r.attempt);
        let units = self.units_ask.remove(&key);
        let ctx = self.ctx();
        let job = StartIn {
            dir,
            meta,
            sync,
            ask,
            jobserver,
            island,
            units,
        };
        let r = r.clone();
        self.call(
            &calls::ATTEMPT,
            "start",
            Some(key.clone()),
            move |b| ctx.start(b, job),
            move |s, _b, done| s.start_ended(&r, done),
        )
    }

    /// What attempt R's start call DONE made of it: parked for the units plan, waiting for a pool folder's settle, or
    /// launched.
    fn start_ended(&mut self, r: &JobRef, done: villa::Result<Started>) -> Next {
        let key: AttemptKey = (r.job.clone(), r.attempt);
        match done {
            Ok(Started::Parked(mut prep, frame, output)) => {
                // what the attempt holds is in its record already, so a cancel or an end while it waits lets go
                if let Some(l) = self.live.get_mut(&key) {
                    l.slot_held = prep.slot_held.take();
                    l.pool = prep.lent.take();
                    l.meta.slot = prep.meta.slot.clone();
                }
                self.parked.insert(
                    key,
                    super::phase::Phase::ParkedListed {
                        prep,
                        since: now_s(),
                        output,
                    },
                );
                self.send(&frame)
            }
            Ok(Started::Waits(mut c)) => {
                // its slot is the attempt's while it waits, so a cancel lets it go; the settle it waits for is owed now
                // (the loop starts it at its next turn, so a settle that ended before this answer is never missed), and
                // its end, with a folder that settled, starts it again
                match self.live.get_mut(&key) {
                    Some(l) => {
                        l.slot_held = c.slot_held.take();
                        l.meta.slot = c.meta.slot.clone();
                    }
                    None => return Next::Go,
                }
                self.waiting_starts.insert(key, (c, now_s()));
                self.settle_due = true;
                Next::Go
            }
            Ok(Started::Launched(l)) => self.launched(r, l),
            Err(e) => self.refused_start(r, &e),
        }
    }

    /// A settle ended and a folder came free: every start that waits for one tries its borrow again on the attempt class
    /// (one that still meets a settling folder waits again).
    pub(super) fn settled_starts(&mut self) -> Next {
        let keys: Vec<AttemptKey> = self
            .waiting_starts
            .keys()
            .filter(|k| !self.busy(k))
            .cloned()
            .collect();
        for key in keys {
            let Some((c, _)) = self.waiting_starts.remove(&key) else {
                continue;
            };
            let r = c.meta.r.clone();
            let ctx = self.ctx();
            let next = self.call(
                &calls::ATTEMPT,
                "start",
                Some(key),
                move |b| ctx.borrow_and_launch(b, *c),
                move |s, _b, done| s.start_ended(&r, done),
            );
            if next == Next::Stop {
                return Next::Stop;
            }
        }
        Next::Go
    }

    /// The starts that waited [`MERGE_WAIT_S`] for a pool folder's settle end `infra: setup`: a settle that never ends
    /// (a merge that hangs) does not hold an attempt for ever, and the attempt still builds nothing in a folder of its own.
    pub(super) fn starts_given_up(&mut self) -> Next {
        let now = now_s();
        let late: Vec<AttemptKey> = self
            .waiting_starts
            .iter()
            .filter(|(k, (_, since))| now.saturating_sub(*since) >= MERGE_WAIT_S && !self.busy(k))
            .map(|(k, _)| k.clone())
            .collect();
        for key in late {
            let Some((c, _)) = self.waiting_starts.remove(&key) else {
                continue;
            };
            let r = c.meta.r.clone();
            let ctx = self.ctx();
            let next = self.call(
                &calls::ATTEMPT,
                "start",
                Some(key),
                move |b| {
                    let why = format!(
                        "its pool folder's merge or walk did not end in {MERGE_WAIT_S} s: the start gave up"
                    );
                    ctx.setup_failed(b, &c.dir, &c.meta, &why, forseti::classify::infra::SETUP);
                    Launched::Failed
                },
                move |s, _b, done| match done {
                    Ok(l) => s.launched(&r, l),
                    Err(e) => s.refused_start(&r, &e),
                },
            );
            if next == Next::Stop {
                return Next::Stop;
            }
        }
        Next::Go
    }

    /// The hub's plan for a parked attempt (`units-plan`): its command in place of the job's own, or nothing to run
    /// (`skip`: every unit has a record, so the attempt passes with no rows), or the job as it is.
    ///
    /// THEN `build`: the plan asks for the build first (the attempt builds, lists and hashes its programs and waits for a
    /// second plan; a runner that makes no views runs the job whole instead). VIEWS: the resolved view of each unit that
    /// runs, written as the view table before the run.
    pub(super) fn units_plan(
        &mut self,
        r: &JobRef,
        argv: Option<Vec<String>>,
        skip: bool,
        then: Option<Then>,
        views: Vec<UnitView>,
    ) -> Next {
        let key = (r.job.clone(), r.attempt);
        if self.find(r).is_none() {
            return Next::Go;
        }
        let Some(phase) = self.parked.remove(&key) else {
            return Next::Go;
        };
        let ev = Event::Plan {
            skip,
            build: then.is_some(),
            argv: argv.is_some(),
            can_build: self.platform.can_view(),
        };
        self.phase_step(r, phase, ev, Plan { argv, views })
    }

    /// Attempt R's phase PHASE meets EV: the one transition says the next state (kept in `parked`) and what to do.
    fn phase_step(
        &mut self,
        r: &JobRef,
        phase: Phase<Box<Prepared>>,
        ev: Event,
        plan: Plan,
    ) -> Next {
        let (next, acts) = phase.transition(ev);
        if let Some(n) = next {
            self.parked.insert((r.job.clone(), r.attempt), n);
        }
        for act in acts {
            if self.phase_act(r, act, &plan) == Next::Stop {
                return Next::Stop;
            }
        }
        Next::Go
    }

    /// One act of the phase machine.
    fn phase_act(&mut self, r: &JobRef, act: Act<Box<Prepared>>, plan: &Plan) -> Next {
        match act {
            Act::RunBuild => self.build_call(r),
            Act::Hash => self.hash_call(r),
            Act::Launch {
                argv,
                mut prep,
                built,
            } => {
                if argv && let Some(a) = plan.argv.clone() {
                    prep.meta.spec.command = a;
                }
                // the view of phase B: the table of the plan's views, and the hook that puts the wrapper in front of
                // each test process
                let view =
                    built
                        .filter(|_| argv && !plan.views.is_empty())
                        .map(|(output, programs)| ViewPlan {
                            output,
                            programs,
                            views: plan.views.clone(),
                        });
                self.launch_prepared(r, *prep, view)
            }
            Act::Pass { prep } => self.end_unrun(r, *prep, Verdict::Pass, "units-skip"),
            Act::Red { prep } => self.end_unrun(r, *prep, Verdict::Red, "build-red"),
            // only a stop makes it, and the cancel (`Serve::cancel`) runs it through the one kill
            Act::KillRun => Next::Go,
            // the cancel writes the result; what the wait held goes with the prepared launch
            Act::Cancelled { prep } => {
                drop(prep);
                Next::Go
            }
        }
    }

    /// Attempt R ends with VERDICT and no run (every unit has a record, or the build was red): its result is written on
    /// the attempt class, then its log is sent.
    fn end_unrun(
        &mut self,
        r: &JobRef,
        prep: Prepared,
        verdict: Verdict,
        label: &'static str,
    ) -> Next {
        let key = (r.job.clone(), r.attempt);
        let (dir, meta) = (prep.dir.clone(), prep.meta.clone());
        let ctx = self.ctx();
        let k = key.clone();
        self.call(
            &calls::ATTEMPT,
            label,
            Some(key),
            move |b| {
                ctx.write_result(b, &dir, &meta, verdict);
                // what the parked attempt held goes with its end
                drop(prep);
            },
            move |s, _b, done| {
                if let Err(e) = done {
                    annall::eline!("sleipnir serve: {}'s {label}: {e}", k.0);
                }
                if let Some(l) = s.live.get_mut(&k) {
                    l.pump = Some(0);
                }
                Next::Go
            },
        )
    }

    /// Phase A of attempt R: the stage's build, on the attempt class holding the attempt.
    fn build_call(&mut self, r: &JobRef) -> Next {
        let key = (r.job.clone(), r.attempt);
        let Some(Phase::Building { prep, output }) = self.parked.get(&key) else {
            return Next::Go;
        };
        let Some(req) = prep.req(self.limits.role) else {
            return self.refused_start(r, &villa::Error::unavailable("the attempt has no source"));
        };
        let output = output.clone();
        let ctx = self.ctx();
        let r = r.clone();
        self.call(
            &calls::ATTEMPT,
            "build",
            Some(key),
            move |b| ctx.run_build(b, &req, &output),
            move |s, _b, done| s.build_ended(&r, done.and_then(|d| d)),
        )
    }

    /// The build of attempt R ended (OK: exit 0). A build that could not run ends the attempt `infra: setup`.
    fn build_ended(&mut self, r: &JobRef, done: villa::Result<bool>) -> Next {
        let key = (r.job.clone(), r.attempt);
        // none: the attempt was cancelled while it built; the cancel wrote its end
        let Some(phase) = self.parked.remove(&key) else {
            return Next::Go;
        };
        match done {
            Ok(ok) => self.phase_step(r, phase, Event::BuildEnded { ok }, Plan::none()),
            Err(e) => self.refused_start(r, &e),
        }
    }

    /// The hashing of attempt R's programs, on the attempt class holding the attempt.
    fn hash_call(&mut self, r: &JobRef) -> Next {
        let key = (r.job.clone(), r.attempt);
        let Some(Phase::Hashing { prep, output }) = self.parked.get(&key) else {
            return Next::Go;
        };
        let Some(req) = prep.req(self.limits.role) else {
            return self.refused_start(r, &villa::Error::unavailable("the attempt has no source"));
        };
        let output = output.clone();
        let ctx = self.ctx();
        let r = r.clone();
        self.call(
            &calls::ATTEMPT,
            "hash",
            Some(key),
            move |b| ctx.hash_programs(b, &req, &output),
            move |s, _b, done| s.hashed(&r, done),
        )
    }

    /// The programs of attempt R are hashed: the second `units` goes to the hub and the attempt waits for its plan.
    fn hashed(&mut self, r: &JobRef, done: villa::Result<Hashed>) -> Next {
        let key = (r.job.clone(), r.attempt);
        let Some(phase) = self.parked.remove(&key) else {
            return Next::Go;
        };
        let h = done.unwrap_or_else(|e| Hashed {
            programs: vec![],
            no_key: vec![],
            err: Some(e.to_string()),
        });
        let frame = Frame::units_built(r.clone(), h.programs.clone(), h.no_key, h.err);
        let ev = Event::Hashed {
            at: now_s(),
            programs: h.programs,
        };
        if self.phase_step(r, phase, ev, Plan::none()) == Next::Stop {
            return Next::Stop;
        }
        self.send(&frame)
    }

    /// Parked attempts the hub never answered within [`UNITS_WAIT_S`] run as they are: the cache is off for them.
    pub(super) fn units_unparked(&mut self) -> Next {
        let now = now_s();
        let late: Vec<AttemptKey> = self
            .parked
            .iter()
            .filter(|(k, p)| {
                p.since()
                    .is_some_and(|since| now.saturating_sub(since) > UNITS_WAIT_S)
                    && !self.busy(k)
            })
            .map(|(k, _)| k.clone())
            .collect();
        for key in late {
            if let Some(phase) = self.parked.remove(&key) {
                let r = phase.prep().meta.r.clone();
                annall::eline!(
                    "sleipnir serve: {}: no units plan from the hub ({}): running it whole",
                    r.job,
                    phase.reason()
                );
                if self.phase_step(&r, phase, Event::Deadline, Plan::none()) == Next::Stop {
                    return Next::Stop;
                }
            }
        }
        Next::Go
    }

    /// Launches the prepared attempt on its class: `started` on success, `infra: setup` otherwise. VIEW: the view table
    /// to write before the run.
    fn launch_prepared(&mut self, r: &JobRef, p: Prepared, view: Option<ViewPlan>) -> Next {
        let ctx = self.ctx();
        let r = r.clone();
        self.call(
            &calls::ATTEMPT,
            "launch",
            Some((r.job.clone(), r.attempt)),
            move |b| ctx.launch(b, p, view),
            move |s, _b, done| match done {
                Ok(l) => s.launched(&r, l),
                Err(e) => s.refused_start(&r, &e),
            },
        )
    }

    /// Attempt R's launch did L: on success its record and the images here; the hub hears
    /// `started`. A failed one has its result: its log is sent, then its end.
    fn launched(&mut self, r: &JobRef, l: Launched) -> Next {
        let key = (r.job.clone(), r.attempt);
        match l {
            Launched::Ok {
                unit,
                at,
                meta,
                ran_in,
                slot_held,
                lent,
            } => {
                self.images.extend(ran_in);
                if let Some(l) = self.live.get_mut(&key) {
                    l.meta = *meta;
                    l.pump = Some(0);
                    // a parked attempt put what it holds in its record already
                    if slot_held.is_some() {
                        l.slot_held = slot_held;
                    }
                    if lent.is_some() {
                        l.pool = lent;
                    }
                }
                self.send(&Frame::Started {
                    r: r.clone(),
                    unit,
                    at,
                })
            }
            Launched::Failed => {
                if let Some(l) = self.live.get_mut(&key) {
                    l.pump = Some(0);
                }
                let end = forseti::attempt::Event::Ended {
                    at: now_s(),
                    cause: forseti::attempt::Cause::Failed,
                };
                self.attempt_step(&key, end)
            }
        }
    }

    /// Attempt R's start was refused by its class (E: it is full): the attempt ends `infra: setup` saying so, never
    /// waits on the loop.
    fn refused_start(&mut self, r: &JobRef, e: &villa::Error) -> Next {
        let key = (r.job.clone(), r.attempt);
        self.setup_failed(&key, &format!("its start: {e}"))
    }
}
