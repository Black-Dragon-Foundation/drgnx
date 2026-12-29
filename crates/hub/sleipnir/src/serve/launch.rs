//! An attempt's start (serve frame loop design, item 2): the owner reads what `start` asks of it, and the checkout, the
//! output folders, the island, the units listing and the launch run on the `serve-attempt` class, holding the attempt;
//! the owner records what they made and tells the hub.

use super::attempts::{self, Meta};
use super::calls::{self, AttemptKey};
use super::phase::{Act, Command, Event, Phase};
use super::platform::{LaunchReq, ViewMount};
use super::results::{Starts, may_not_compile};
use super::units::Hashed;
use super::work::Ctx;
use super::{Next, Pins, Prepared, Serve, SyncIn, UNITS_WAIT_S, listing, now_s, slot};
use crate::jobs::phases;
use forseti::Verdict;
use forseti::classify::infra;
use forseti::phase_row::name;
use forseti::unitkey::UnitView;
use hofr::{Frame, JobRef, OutputSpec, ProgramDigest, Then};
use jord::ownvar::OwnVar;
use std::io::Write;

/// The hub's `units-plan` of an attempt, as its frame holds it.
#[derive(Default)]
pub(super) struct Plan {
    /// The command of the run in place of the job's own.
    pub argv: Option<Vec<String>>,
    /// Every unit has a record: nothing runs, and the attempt passes with no rows.
    pub skip: bool,
    /// `build`: send the digests of the build's programs first and wait for a second plan.
    pub then: Option<Then>,
    /// The resolved view of each unit that runs, written as the view table before the run.
    pub views: Vec<UnitView>,
    /// Why the job makes no pass record, in words for its log.
    pub why: Option<String>,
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
            layers: self.layers,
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

/// Whether the attempt's source SRC holds anything: a listing that failed in an empty folder says nothing of the project
/// (the inputs did not come: five jobs of 2026-12-20).
fn has_tree(b: &saman::Blocking, src: &std::path::Path) -> bool {
    eitri::fs::read_dir(b, src).is_ok_and(|mut d| d.next().is_some())
}

/// The phase NAME that LAP started, ended now, noted in the attempt's folder DIR for job-exec to put into its result. A
/// phase time is a measure: a note that fails is said and the attempt goes on.
fn note_phase(b: &saman::Blocking, dir: &std::path::Path, n: &str, lap: &stund::Lap) {
    if let Err(e) = phases::note(b, dir, phases::row(n, lap)) {
        annall::eline!("sleipnir serve: the phase {n}: {e}");
    }
}

/// What a `start` made of an attempt: parked for the hub's units plan (with the `units` frame), given back to the hub
/// because the result it starts from is not here (its slot and its folder are gone), or launched.
enum Started {
    Parked(Box<Prepared>, Box<Frame>, Option<OutputSpec>),
    GivenBack(forseti::WaitReason),
    Launched(Launched),
}

/// What a launch did.
enum Launched {
    Ok {
        unit: String,
        at: u64,
        meta: Box<Meta>,
        ran_in: Option<String>,
        slot_held: Option<slot::Held>,
        lent: Option<Starts>,
        /// Where a debug job's adapter connects; none for every other job.
        listener: Option<std::sync::Arc<dyn super::stream::Listener>>,
    },
    /// It couldn't start: its result says why (`infra: setup`, or the pack's refusal).
    Failed,
}

/// Why a check's stage that the hub started with no inputs synced did not run (`infra: setup`).
const NO_INPUTS: &str =
    "the stage was started with no inputs synced: it never runs on an empty source";

/// Why a `start` in IMAGE is refused for a job of SPEC: its key names another image by digest, so its result would be recorded
/// for an image that did not run. No image: a hub that kept no reference of the digest (before c59) queued the job.
fn other_image(spec: &forseti::JobSpec, image: Option<&str>) -> Option<String> {
    let key = spec.image_digest()?;
    let Some(image) = image else {
        return Some(format!(
            "the job's key names the image {key}, and the hub's start names none: an older hub queued this job, so start it again"
        ));
    };
    let digest = image.rsplit_once('@').map(|(_, d)| d);
    (digest != Some(key)).then(|| {
        format!("the hub's start names the image {image}, and the job's key names {key}: a job runs in no other image")
    })
}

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
    /// What the runner itself sets for the job.
    own: Vec<OwnVar>,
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
    /// the island, the output folders (mountpoints in the source, and the results that they start from), then the
    /// units listing (the attempt parks for the hub's plan) or the launch. The choice of a result needs the checkout's file
    /// list. When it says that the job waits, nothing of the attempt stays here ([`Started::GivenBack`]).
    fn start(&self, b: &saman::Blocking, s: StartIn) -> Started {
        let StartIn {
            dir,
            mut meta,
            sync,
            ask,
            own,
            jobserver,
            island,
            units,
        } = s;
        let mut slot_held = None;
        let mut git_ro = None;
        let mut tree = vec![];
        // with no layer to write in, the job writes its source, so that one is the attempt's own (`dir/src` is already)
        let layers = self.platform.tree_layers(b);
        let own_tree = meta.spec.writes_tree || !layers;
        let lap = stund::Lap::start();
        let src = match &sync {
            Some(s) => self
                .checkout(b, &dir, &meta, s, own_tree)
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
        let borrow = stund::Lap::start();
        let lent = match src.as_ref() {
            Ok(s) => match self.start_results(b, &dir, &meta, (s, own_tree), tree) {
                Ok(lent) => lent,
                Err(reason) => {
                    // the slot first: the attempt's folder holds the note of it
                    drop(slot_held);
                    self.drop_given_back(b, &dir, &meta);
                    return Started::GivenBack(reason);
                }
            },
            Err(_) => None,
        };
        let borrow = phases::row(name::OUTPUTS_BORROW, &borrow);
        if let Err(e) = phases::note_all(b, &dir, [borrow]) {
            annall::eline!("sleipnir serve: the phase of the output folders: {e}");
        }
        let pooled: Vec<crate::sync::outputs::Pooled> =
            lent.iter().flat_map(Starts::pooled).collect();
        let guard_mib = self.guard_mib(b, meta.grant.mem_cap_mib);
        // what the frames may not ask: a variable (the runner sets its own; the job's are in its spec), and output or
        // recorded keys (a job that an older hub queued)
        let refused = if let Some((name, _)) = ask.env.first() {
            Some((
                format!("the hub's start brings the variable {name}: the runner sets its own"),
                infra::SETUP,
            ))
        } else if matches!(&units, Some((_, Some(_)))) && !self.platform.output_keys() {
            Some((
                "output keys are off until after v1".to_string(),
                infra::PACK,
            ))
        } else if meta.spec.derived.trace.is_some() {
            Some((
                "recorded keys are off until after v1: remove `trace = true`".to_string(),
                infra::PACK,
            ))
        } else {
            other_image(&meta.spec, ask.image.as_deref()).map(|why| (why, infra::SETUP))
        };
        if let Some((why, reason)) = refused {
            self.setup_failed(b, &dir, &meta, &why, reason);
            return Started::Launched(Launched::Failed);
        }
        let prep = Prepared {
            dir,
            meta,
            src,
            layers,
            image: ask.image,
            env: own,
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
            let listed = if !argv.is_empty() {
                match listing::some_unit(self.platform.list_units(b, &req, &argv)) {
                    Ok(text) => Ok(text),
                    // no list: the stage's own failure is its red, any other the runner's; the command never runs
                    // without the list
                    Err(e) => {
                        let (dir, meta) = (&prep.dir, &prep.meta);
                        match listing::red_lines(&e).filter(|_| has_tree(b, &req.src)) {
                            Some(lines) => self.red_unrun(b, dir, meta, lines),
                            None => {
                                let why = format!("the listing of its units: {e}");
                                let reason = forseti::classify::cant_start(&e);
                                self.setup_failed(b, dir, meta, &why, reason);
                            }
                        }
                        return Started::Launched(Launched::Failed);
                    }
                }
            } else if output.is_some() {
                Err(villa::Error::invalid(
                    "the stage has output keys and names no command that lists its units",
                ))
            } else {
                // a stage with declared keys and no units has the one unit, the project
                Ok(String::new())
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
            layers,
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
        meta.test_job = crate::jobs::parse::Parser::reads_rows(&parser);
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
                layers,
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
            // the record keeps the stage's own words (a units plan has put its own in there by now)
            req.meta.spec.command = super::results::command(&meta.spec);
            if let Some(v) = &vplan {
                self.attach_view(b, &mut req, v)?;
            }
            // a debug job's job-exec connects to it as it starts, so `serve` listens first
            let listener = match req.meta.spec.derived.debug {
                Some(_) => Some(self.platform.stream_listen(b, &dir)?),
                None => None,
            };
            Ok((self.platform.launch(b, &req)?, listener))
        });
        note_phase(b, &dir, name::LAUNCH, &lap);
        match launched {
            Ok(((unit, _pid), listener)) => {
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
                    listener,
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
        let table = req.dir.join(jord::viewtable::TABLE_FOLDER);
        jord::viewtable::write_table(b, &table, &classes, &v.views, &v.programs)?;
        if let Some(var) = &v.output.view_hook_env {
            req.env.push(OwnVar::ViewHook {
                name: var.clone(),
                wrapper: jord::viewtable::HELPER.into(),
            });
        }
        // the wrapper's records of the views it could not make: a folder of the attempt's own, writable in the container
        let failures = req.dir.join(jord::viewtable::FAILURES_FOLDER);
        eitri::fs::create_dir_all(b, &failures)
            .map_err(|e| villa::Error::io(format!("{}: {e}", failures.display())))?;
        // the wrapper's records of the programs it hashed: also a folder of the attempt's own
        let seen = req.dir.join(jord::viewtable::SEEN_FOLDER);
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
        let timing = matches!(meta.spec.lane, forseti::Lane::Timing { pinned: Some(_) })
            && self.cfg.island.is_some();
        let own = self
            .cfg
            .island
            .clone()
            .filter(|_| timing)
            .map(OwnVar::Island)
            .into_iter()
            .chain(may_not_compile(&meta.spec).then_some(OwnVar::NoCompile))
            .collect();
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
            own,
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

    /// What attempt R's start call DONE made of it: parked for the units plan, given back to the hub, or launched.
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
            Ok(Started::GivenBack(reason)) => self.give_back(r, reason),
            Ok(Started::Launched(l)) => self.launched(r, l),
            Err(e) => self.refused_start(r, &e),
        }
    }

    /// The hub's PLAN for a parked attempt (`units-plan`). An output-keyed stage builds before it runs, whatever the plan
    /// says but `skip`: its run step builds nothing.
    pub(super) fn units_plan(&mut self, r: &JobRef, plan: Plan) -> Next {
        let key = (r.job.clone(), r.attempt);
        if self.find(r).is_none() {
            return Next::Go;
        }
        let Some(phase) = self.parked.remove(&key) else {
            return Next::Go;
        };
        let ev = Event::Plan {
            at: now_s(),
            skip: plan.skip,
            build: plan.then.is_some(),
            run: Command {
                argv: plan.argv,
                why: plan.why,
            },
        };
        self.phase_step(r, phase, ev, &plan.views)
    }

    /// Attempt R's phase PHASE meets EV: the one transition says the next state (kept in `parked`) and what to do. VIEWS:
    /// the plan's, for a run that follows at once.
    fn phase_step(
        &mut self,
        r: &JobRef,
        phase: Phase<Box<Prepared>>,
        ev: Event,
        views: &[UnitView],
    ) -> Next {
        let (next, acts) = phase.transition(ev);
        if let Some(n) = next {
            self.parked.insert((r.job.clone(), r.attempt), n);
        }
        for act in acts {
            if self.phase_act(r, act, views) == Next::Stop {
                return Next::Stop;
            }
        }
        Next::Go
    }

    /// One act of the phase machine.
    fn phase_act(&mut self, r: &JobRef, act: Act<Box<Prepared>>, views: &[UnitView]) -> Next {
        match act {
            Act::RunBuild => self.build_call(r),
            Act::Hash { digests } => self.hash_call(r, digests),
            Act::Launch {
                run,
                mut prep,
                built,
            } => {
                if let Some(a) = run.argv {
                    prep.meta.spec.command = a;
                }
                // the view of phase B: the table of the plan's views, and the hook that puts the wrapper in front of
                // each test process
                let view = built
                    .filter(|_| !views.is_empty())
                    .map(|(output, programs)| ViewPlan {
                        output,
                        programs,
                        views: views.to_vec(),
                    });
                self.launch_prepared(r, *prep, view, run.why)
            }
            Act::Pass { prep } => self.end_unrun(r, *prep, Verdict::Pass, "units-skip"),
            Act::Red { prep } => self.end_unrun(r, *prep, Verdict::Red, "build-red"),
            // the time box and a stop make it; the cancel (`Serve::cancel`) runs its own through the same kill
            Act::KillRun => {
                let key = (r.job.clone(), r.attempt);
                if let Some(dir) = self.live.get(&key).map(|l| l.dir.clone()) {
                    self.kill(Some(key), None, &dir, r, "timeout");
                }
                Next::Go
            }
            Act::TimedOut { prep } => self.timed_out(r, *prep),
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

    /// Attempt R's build and the listing of its programs took the job's time: it ends as a timeout, as a run does. On the
    /// control class: the killed build still holds the attempt's own.
    fn timed_out(&mut self, r: &JobRef, prep: Prepared) -> Next {
        let key = (r.job.clone(), r.attempt);
        let (dir, meta) = (prep.dir.clone(), prep.meta.clone());
        drop(prep);
        let end = forseti::attempt::Event::Ended {
            at: now_s(),
            cause: forseti::attempt::Cause::Failed,
        };
        if self.attempt_step(&key, end) == Next::Stop {
            return Next::Stop;
        }
        let ctx = self.ctx();
        let k = key.clone();
        self.call(
            &calls::CONTROL,
            "build-timeout",
            Some(key),
            move |b| {
                let line = format!(
                    "sleipnir serve: the build did not end in the job's {} s\n",
                    meta.spec.timeout_s
                );
                append_log(b, &dir, line.as_bytes());
                ctx.write_result(b, &dir, &meta, Verdict::Timeout);
            },
            move |s, _b, done| {
                if let Err(e) = done {
                    annall::eline!("sleipnir serve: {}'s time box: {e}", k.0);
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
        let Some(Phase::Building { prep, output, .. }) = self.parked.get(&key) else {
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
        // none: the attempt was cancelled, or its time was used, while it built; that end is written
        let Some(phase) = self.parked.remove(&key) else {
            return Next::Go;
        };
        match done {
            Ok(ok) => self.phase_step(r, phase, Event::BuildEnded { ok }, &[]),
            Err(e) => self.refused_start(r, &e),
        }
    }

    /// The listing of attempt R's programs, and with DIGESTS their hashing, on the attempt class holding the attempt.
    fn hash_call(&mut self, r: &JobRef, digests: bool) -> Next {
        let key = (r.job.clone(), r.attempt);
        let Some(Phase::Hashing { prep, output, .. }) = self.parked.get(&key) else {
            return Next::Go;
        };
        let Some(req) = prep.req(self.limits.role) else {
            return self.refused_start(r, &villa::Error::unavailable("the attempt has no source"));
        };
        let output = output.clone();
        let ctx = self.ctx();
        let r = r.clone();
        if !digests {
            return self.call(
                &calls::ATTEMPT,
                "list-programs",
                Some(key),
                move |b| ctx.list_programs(b, &req, &output).map(|_| ()),
                move |s, _b, done| s.listed_programs(&r, done.and_then(|d| d)),
            );
        }
        self.call(
            &calls::ATTEMPT,
            "hash",
            Some(key),
            move |b| ctx.hash_programs(b, &req, &output),
            move |s, _b, done| s.hashed(&r, done),
        )
    }

    /// The programs of attempt R are listed, and nothing waits for their digests: it runs. A listing that failed left no
    /// lists for the run step, so the attempt ends `infra: setup` with the reason.
    fn listed_programs(&mut self, r: &JobRef, done: villa::Result<()>) -> Next {
        let Some(phase) = self.parked.remove(&(r.job.clone(), r.attempt)) else {
            return Next::Go;
        };
        if let Err(e) = done {
            return self.refused_start(r, &e);
        }
        let ev = Event::Hashed {
            at: now_s(),
            programs: vec![],
        };
        self.phase_step(r, phase, ev, &[])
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
        if self.phase_step(r, phase, ev, &[]) == Next::Stop {
            return Next::Stop;
        }
        self.send(&frame)
    }

    /// The deadlines of the phases: a parked attempt that the hub did not answer within [`UNITS_WAIT_S`] runs as it is (the
    /// cache is off for it), and a build that took the job's time ends as a timeout.
    pub(super) fn units_unparked(&mut self) -> Next {
        let now = now_s();
        let boxed: Vec<AttemptKey> = self
            .parked
            .iter()
            .filter(|(_, p)| super::wait::build_left(p, now) == Some(0))
            .map(|(k, _)| k.clone())
            .collect();
        for key in boxed {
            if let Some(phase) = self.parked.remove(&key) {
                let r = phase.prep().meta.r.clone();
                if self.phase_step(&r, phase, Event::TimeBox, &[]) == Next::Stop {
                    return Next::Stop;
                }
            }
        }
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
                let why = format!("no plan from the hub in {UNITS_WAIT_S} s");
                annall::eline!(
                    "sleipnir serve: {}: {why} ({}): running it whole",
                    r.job,
                    phase.reason()
                );
                let ev = Event::Deadline { at: now, why };
                if self.phase_step(&r, phase, ev, &[]) == Next::Stop {
                    return Next::Stop;
                }
            }
        }
        Next::Go
    }

    /// Launches the prepared attempt on its class: `started` on success, `infra: setup` otherwise. VIEW: the view table
    /// to write before the run. WHY: the reason that the job makes no pass record, for its log.
    fn launch_prepared(
        &mut self,
        r: &JobRef,
        p: Prepared,
        view: Option<ViewPlan>,
        why: Option<String>,
    ) -> Next {
        let ctx = self.ctx();
        let r = r.clone();
        self.call(
            &calls::ATTEMPT,
            "launch",
            Some((r.job.clone(), r.attempt)),
            move |b| {
                if let Some(why) = why {
                    let line = format!("sleipnir serve: no pass record for this run: {why}\n");
                    append_log(b, &p.dir, line.as_bytes());
                }
                ctx.launch(b, p, view)
            },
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
                listener,
            } => {
                self.images.extend(ran_in);
                let began_as = meta.priority;
                if let Some(l) = self.live.get_mut(&key) {
                    l.meta = *meta;
                    l.runs_from = stund::Pace::sent_at(stund::Instant::now());
                    l.pump = Some(0);
                    // a parked attempt put what it holds in its record already
                    if slot_held.is_some() {
                        l.slot_held = slot_held;
                    }
                    if lent.is_some() {
                        l.pool = lent;
                    }
                }
                // a priority told while it started: its slice began with the weights of its offer's
                if let Some(listener) = listener {
                    self.stream_listening(r, listener);
                }
                self.started_as(r, began_as);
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
