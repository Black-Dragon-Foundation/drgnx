//! This machine as a runner (docs/develop/hub.md, "Runners: the queue"; design §6.8.1, Calls 6 and 7): in process,
//! with `forseti`'s admission instead of a fixed number of slots.
//!
//! - **Linux** ([`Admission::Live`]): `forseti::admit` over `sleipnir::linux::probe` (memory, pressure, disk, power,
//!   the other schedulers' reservations) under the `workstation` profile, and a reservation of its own per job in the
//!   reservation protocol, as scheduler `drgnx-hub`.
//! - **A macOS hub** ([`Admission::Fixed`]): `Limits::fixed_slots(4)`, admission by count.
//!
//! A probe that can't read the machine falls back to the fixed count, saying so once. The user's servers (no time
//! box) never come here: they start at once and count only in the memory the probe reads.
//!
//! The laptop is a light runner (§4.8, [`local_limits`]): the workstation profile with light jobs only, 2 GiB kept for
//! its user and the app gate; its ladder ([`LocalRunner::ladder`]) evicts our newest job when the machine is in
//! danger, and its disk guard is a runner's ([`LocalRunner::disk_pass`]: the same register, `plan` and `apply`, in
//! process, over the hub's job folder).

use forseti::disk::{DiskReport, DiskRules, Evicted, Pins};
use forseti::{
    Expected, Grant, Job, LastStart, Limits, MachineState, Priority, Profile, Psi, RunningJob,
    WaitReason,
};
use sleipnir::sync::guard;
use sleipnir::sync::register::Register;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// The scheduler name of the hub's own reservations.
pub const SCHEDULER: &str = "drgnx-hub";
/// The slots of a hub that admits by count.
pub const FIXED_SLOTS: u32 = 4;
/// How long one disk pass here may size items: it runs under the queue's lock.
const MEASURE_BUDGET: std::time::Duration = std::time::Duration::from_millis(200);

/// This machine's limits: the workstation profile's as a light runner's ([`Limits::light_runner`]), the rules the
/// in-process `serve` takes too.
pub fn local_limits(mem_total_mib: u64, cores: u32) -> Limits {
    Limits::for_profile(Profile::Workstation, mem_total_mib, cores).light_runner()
}

/// The ladder on M under LIMITS (the workstation's: no pauses) from STATE: the new state, and the ids of our jobs to
/// stop and requeue now ([`forseti::ladder::step`]: one step, then a settle).
pub fn ladder_on(
    state: &forseti::Ladder,
    m: &MachineState,
    limits: &Limits,
    s: &forseti::SizingSettings,
    now: u64,
) -> (forseti::Ladder, Vec<String>, forseti::StepOut) {
    let jobs: Vec<forseti::LadderJob> = m
        .running
        .iter()
        .map(|rj| forseti::LadderJob {
            job: rj.clone(),
            grew_mib: rj.current_mib.saturating_sub(rj.reserve_mib),
            evictions: 0,
            paused: false,
            user_paused: false,
        })
        .collect();
    let psi3 = |v: f64| forseti::Psi3 {
        avg10: v,
        avg60: v,
        avg300: v,
    };
    let signals = forseti::Signals {
        some: psi3(m.psi.mem_some10),
        full: forseti::Psi3::default(),
        app_some: m.psi.app_mem_some10.map(psi3),
        fall_mib_s: 0.0,
        platform: None,
        over_high_s: None,
    };
    let (next, out) = forseti::ladder::step(
        state,
        &forseti::LadderIn {
            m,
            limits,
            s,
            signals,
            jobs: &jobs,
            now,
        },
    );
    let ids = out
        .act
        .iter()
        .filter_map(|(a, _)| match a {
            forseti::Action::Kill(id) | forseti::Action::Evict(id) => Some(id.0.clone()),
            _ => None,
        })
        .collect();
    (next, ids, out)
}

/// What this machine's ladder decided at one look: the jobs to stop and requeue, the jobs it proposes to freeze for other
/// programs' load (the job store's writer decides, [`ladder_freezes`]), and the machine as it read it (available memory
/// and the floor the thaw rule reads), none when it read nothing.
#[derive(Debug, Default)]
pub struct LocalLadder {
    pub evict: Vec<String>,
    pub freeze: Vec<(String, crate::runners::job::phase::FrozenWhy)>,
    pub reading: Option<(u64, u64)>,
}

/// The ids of our jobs the ladder step OUT proposes to freeze for other programs' memory load: the store's writer decides
/// the freeze (`Event::Froze`), and its effect freezes the job's unit here.
pub fn ladder_freezes(out: &forseti::StepOut) -> Vec<String> {
    ladder_froze(out).into_iter().map(|(id, _)| id).collect()
}

/// [`ladder_freezes`], each with the typed reason the job store keeps (the numbers the ladder read).
pub fn ladder_froze(
    out: &forseti::StepOut,
) -> Vec<(String, crate::runners::job::phase::FrozenWhy)> {
    out.act
        .iter()
        .filter_map(|(a, why)| match (a, why) {
            (
                forseti::Action::Pause(id),
                forseti::LadderWhy::ExternalLoad {
                    available_mib,
                    floor_mib,
                    ours_mib,
                    others_mib,
                },
            ) => Some((
                id.0.clone(),
                crate::runners::job::phase::FrozenWhy::ExternalLoad {
                    available_mib: *available_mib,
                    floor_mib: *floor_mib,
                    ours_mib: *ours_mib,
                    others_mib: *others_mib,
                },
            )),
            _ => None,
        })
        .collect()
}

/// The memory ladder's state as `jobs --once` shows it under the machine: its level and how many of our jobs run.
pub fn ladder_text(level: forseti::Level, running: usize) -> String {
    let level = match level {
        forseti::Level::Normal => "normal",
        forseti::Level::Tight => "tight",
        forseti::Level::Pressure => "pressure",
        forseti::Level::Danger => "danger",
    };
    let jobs = match running {
        0 => "no jobs running".to_string(),
        1 => "1 job running".to_string(),
        n => format!("{n} jobs running"),
    };
    format!("memory ladder: {level}, {jobs}")
}

/// One disk pass over REG at NOW: the plan for DF's reading and PINS, carried out with the pins' active items as what
/// is in use (re-checked before each removal), DF re-read for the floor and IO for the pacing. What it did.
pub fn pass_on(
    b: &saman::Blocking,
    reg: &mut Register,
    df: &mut dyn FnMut() -> villa::Result<guard::Df>,
    pins: &Pins,
    now: u64,
    io: &mut dyn FnMut() -> f64,
) -> Vec<Evicted> {
    let Ok(first) = df() else {
        return vec![];
    };
    // the hub's machine is a workstation: its register's policy, else the built-in one for this disk
    let policy = reg.policy_or_builtin(first.total, Profile::Workstation);
    let pass = forseti::disk::plan::Pass {
        df: first,
        trash_pending: 0,
        idle: false,
        now,
    };
    let plan_pins = forseti::disk::plan::PlanPins {
        active: pins.active.clone(),
        queued: pins.pinned.difference(&pins.user).cloned().collect(),
        user: pins.user.clone(),
        ..Default::default()
    };
    let plan = guard::plan_pass(reg, &policy, &pass, &plan_pins);
    let mut log = |e: &guard::Evicted| match &e.refused {
        None => tracing::info!(
            "runners: the disk guard removed {} ({})",
            e.id,
            e.why.text()
        ),
        Some(why) => tracing::info!("runners: the disk guard kept {}: {why}", e.id),
    };
    guard::carry_out(
        b,
        reg,
        &plan,
        &|id| pins.active.contains(id),
        &mut guard::Means {
            b,
            df,
            io_full10: io,
            policy: &policy,
            log: &mut log,
        },
    )
}

/// How this machine admits jobs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Admission {
    /// By its live state (Linux).
    Live,
    /// By count: at most this many jobs at once.
    Fixed(u32),
}

impl Default for Admission {
    /// Live on Linux, else four slots.
    fn default() -> Admission {
        if cfg!(target_os = "linux") {
            Admission::Live
        } else {
            Admission::Fixed(FIXED_SLOTS)
        }
    }
}

/// Why this machine admits jobs by count and not by its live state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProbeDown {
    /// The probe could not be made at the hub's start: the reason.
    Missing(String),
    /// The probe failed at the last try: the reason.
    Failed(String),
}

impl ProbeDown {
    /// The wire's name of the state.
    pub fn kind(&self) -> &'static str {
        match self {
            ProbeDown::Missing(_) => "probe-missing",
            ProbeDown::Failed(_) => "probe-down",
        }
    }

    fn why(&self) -> String {
        let (ProbeDown::Missing(e) | ProbeDown::Failed(e)) = self;
        format!(
            "{e}: jobs are admitted by count ({FIXED_SLOTS} at once), light jobs only, the battery rule kept"
        )
    }
}

/// The hub's own machine.
pub struct LocalRunner {
    admission: Admission,
    #[cfg(target_os = "linux")]
    probe: Option<sleipnir::linux::probe::Probe>,
    warned: AtomicBool,
    /// The jobs' folder: its file system is the disk the guard keeps.
    root: PathBuf,
    /// Where the power supplies are read from when the probe is down (`/sys`).
    sys_root: PathBuf,
    /// The ladder's state: what it did last and how long it waits ([`forseti::ladder::step`]).
    ladder_state: std::sync::Mutex<forseti::Ladder>,
    /// The machine's job-sizing settings.
    sizing: forseti::SizingSettings,
    /// The reader of the `jobs.sizing` table, read at every use (never kept): this machine's reserve for the user is the
    /// keys of the machine `local` ([`LocalRunner::reserved`]).
    sizing_read: std::sync::Mutex<Option<super::queue::SizingRead>>,
    /// The runner settings that change admission here, read at every try so a change reaches the jobs already waiting
    /// (the shell re-read its knobs on every try): `battery_ok`, the laptop-only mode's end (0: none) and the per-job
    /// memory ceiling (0: none). `jobs_on` is the user's word that this machine takes jobs at all (`runner switch
    /// --jobs`): its row in the job store keeps it across a hub restart ([`LocalRunner::set_jobs_on`]'s one writer is
    /// the queue's `switches_in`).
    battery_ok: AtomicBool,
    jobs_on: AtomicBool,
    heavy_until: AtomicU64,
    max_job_mib: AtomicU64,
    /// Why jobs are admitted by count ([`LocalRunner::fallback_limits`]): the probe is missing, or it failed at the last
    /// try. None while the probe admits. The one state of this fact; `jobs status` and `status.degraded` read it.
    degraded: std::sync::Mutex<Option<ProbeDown>>,
    /// The jobs that started here on battery because `battery_ok` allowed it.
    battery_runs: std::sync::Mutex<std::collections::BTreeSet<String>>,
    /// The jobs whose reservation was released, in order (a test reads what a slot's drop did: no probe is in a
    /// hand-fed queue).
    #[cfg(test)]
    released: std::sync::Mutex<Vec<String>>,
}

/// This machine's jobs at NOW, as admission reads them: the RUNNING ones, the last started at LAST.
#[derive(Clone, Copy)]
pub struct MachineNow<'a> {
    pub running: &'a [RunningJob],
    pub last: LastStart,
    pub now: u64,
    /// The job was started past its soft holds (`jobs start --force`): admission reads the machine's limits as
    /// [`Limits::forced`] gives them.
    pub force: bool,
}

/// What admission asks for one job: JOB, its effective priority EFF, what its history here expects (EXP) and what the
/// hub knows of its key (BASIS; none: no history).
#[cfg(target_os = "linux")]
#[derive(Clone, Copy)]
struct Ask<'a> {
    job: &'a Job,
    eff: Priority,
    exp: &'a Expected,
    basis: Option<&'a forseti::Basis>,
}

impl LocalRunner {
    /// Job ID starts here on M under LIMITS: when that is on battery, because `battery_ok` allows it, the run is
    /// flagged ([`LocalRunner::ran_on_battery`]; its record and `jobs why` say so).
    pub fn note_start(&self, id: &str, limits: &Limits, m: &MachineState) {
        if forseti::admit::on_battery_run(limits, m) {
            saman::lock(&self.battery_runs).insert(id.to_string());
        }
    }

    /// The `jobs.sizing` reader: this machine's reserve for the user is read from it at every use.
    pub fn read_sizing(&self, read: super::queue::SizingRead) {
        *saman::lock(&self.sizing_read) = Some(read);
    }

    /// BASE with the reserve for the user that the `jobs.sizing` keys of the machine `local` give (none: BASE's own).
    fn reserved(&self, base: Limits) -> Limits {
        let read = saman::lock(&self.sizing_read).clone();
        let (mib, threads) = super::here::reserve_of(read.as_ref());
        match base.with_reserve(mib, threads) {
            Ok(l) => l,
            Err(_) => base,
        }
    }

    /// The limits a machine whose probe failed admits under: the count's, with the laptop's own rules kept (light-only,
    /// the user's reserve, the battery rule, `heavy_until`, the per-job ceiling), so a probe that fails never lets a
    /// heavy job in.
    pub fn fallback_limits(&self) -> Limits {
        let until = self.heavy_until.load(Ordering::Relaxed);
        let ceiling = self.max_job_mib.load(Ordering::Relaxed);
        let own = self
            .reserved(Limits::fixed_slots(FIXED_SLOTS).light_runner())
            .with_battery_ok(self.battery_ok.load(Ordering::Relaxed))
            .with_heavy_until((until > 0).then_some(until));
        match own.with_max_job_mib((ceiling > 0).then_some(ceiling)) {
            Ok(l) => l,
            Err(_) => own,
        }
    }

    /// Whether this machine is on mains power now, read from the power supplies without a probe (true when they can't
    /// be read, as on a desktop); the probe-less fallback applies the battery rule with it.
    fn on_ac(&self, b: &saman::Blocking) -> bool {
        #[cfg(target_os = "linux")]
        {
            sleipnir::linux::probe::power_at(b, &self.sys_root).on_ac
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _only_when_used_elsewhere = &self.sys_root;
            true
        }
    }

    /// Sets or clears why jobs are admitted by count: the one writer of [`LocalRunner::degraded`]'s state.
    fn set_degraded(&self, to: Option<ProbeDown>) {
        *saman::lock(&self.degraded) = to;
    }

    /// The state `jobs status` and `status.degraded` show while the probe is down or missing; none while it admits.
    pub fn degraded(&self) -> Option<runstav::methods::hub::Degraded> {
        saman::lock(&self.degraded)
            .as_ref()
            .map(|d| runstav::methods::hub::Degraded {
                part: "runners/local".to_string(),
                kind: d.kind().to_string(),
                why: d.why(),
            })
    }

    /// Whether job ID started here on battery under `battery_ok`.
    pub fn ran_on_battery(&self, id: &str) -> bool {
        saman::lock(&self.battery_runs).contains(id)
    }

    /// `battery_ok` set or cleared: from the next try on, jobs may start on battery (their runs are flagged).
    pub fn set_battery_ok(&self, ok: bool) {
        self.battery_ok.store(ok, Ordering::Relaxed);
    }

    /// This machine takes jobs (ON), or the user switched that off: from the next try on, every job is refused here.
    pub fn set_jobs_on(&self, on: bool) {
        self.jobs_on.store(on, Ordering::Relaxed);
    }

    /// Whether this machine takes jobs ([`LocalRunner::set_jobs_on`]).
    pub fn jobs_on(&self) -> bool {
        self.jobs_on.load(Ordering::Relaxed)
    }

    /// Why the user's switch keeps jobs off this machine, as the typed state `status` and `doctor` show; none while it
    /// takes jobs.
    pub fn jobs_off(&self) -> Option<runstav::methods::hub::Degraded> {
        (!self.jobs_on()).then(|| runstav::methods::hub::Degraded {
            part: "runners/local".to_string(),
            kind: "jobs-off".to_string(),
            why: "the user switched this machine's jobs off (`ratatoskr runner switch --jobs on` turns them on)"
                .to_string(),
        })
    }

    /// The laptop-only mode until UNTIL (unix seconds), none to end it now.
    pub fn set_heavy_until(&self, until: Option<u64>) {
        self.heavy_until
            .store(until.unwrap_or(0), Ordering::Relaxed);
    }

    /// The per-job memory ceiling, MiB; none for no ceiling.
    pub fn set_max_job_mib(&self, mib: Option<u64>) {
        self.max_job_mib.store(mib.unwrap_or(0), Ordering::Relaxed);
    }

    /// The switches as set: `battery_ok`, the laptop-only mode's end and the per-job ceiling.
    pub fn switches(&self) -> (bool, Option<u64>, Option<u64>) {
        let until = self.heavy_until.load(Ordering::Relaxed);
        let ceiling = self.max_job_mib.load(Ordering::Relaxed);
        (
            self.battery_ok.load(Ordering::Relaxed),
            (until > 0).then_some(until),
            (ceiling > 0).then_some(ceiling),
        )
    }

    /// Whether the laptop-only mode is on at NOW (every heavy run it allows says so).
    pub fn heavy_mode_at(&self, now: u64) -> bool {
        self.heavy_until.load(Ordering::Relaxed) > now
    }

    /// This machine's limits now: [`local_limits`] with the settings above.
    pub fn limits(&self, mem_total_mib: u64, cores: u32) -> Limits {
        let until = self.heavy_until.load(Ordering::Relaxed);
        let ceiling = self.max_job_mib.load(Ordering::Relaxed);
        self.reserved(local_limits(mem_total_mib, cores))
            .with_battery_ok(self.battery_ok.load(Ordering::Relaxed))
            .with_heavy_until((until > 0).then_some(until))
            .with_max_job_mib((ceiling > 0).then_some(ceiling))
            .unwrap_or_else(|_| self.reserved(local_limits(mem_total_mib, cores)))
    }

    /// This machine, admitting by ADMISSION; its jobs' disk is FOLDER's filesystem.
    pub fn new(b: &saman::Blocking, admission: Admission, folder: &Path) -> LocalRunner {
        #[cfg(target_os = "linux")]
        let (probe, missing) = match admission {
            Admission::Live => match sleipnir::linux::probe::Probe::system(
                b,
                "local",
                SCHEDULER,
                SCHEDULER,
                folder,
                Profile::Workstation,
            ) {
                Ok(p) => (Some(p), None),
                Err(e) => {
                    tracing::warn!("runners: this machine's probe: {e}");
                    (None, Some(ProbeDown::Missing(format!("no probe: {e}"))))
                }
            },
            Admission::Fixed(_) => (None, None),
        };
        #[cfg(not(target_os = "linux"))]
        let missing: Option<ProbeDown> = None;
        LocalRunner {
            admission,
            #[cfg(target_os = "linux")]
            probe,
            warned: AtomicBool::new(false),
            root: folder.to_path_buf(),
            sys_root: PathBuf::from("/sys"),
            ladder_state: std::sync::Mutex::new(forseti::Ladder::default()),
            sizing: forseti::SizingSettings::default(),
            sizing_read: std::sync::Mutex::new(None),
            battery_ok: AtomicBool::new(false),
            jobs_on: AtomicBool::new(true),
            heavy_until: AtomicU64::new(0),
            max_job_mib: AtomicU64::new(0),
            degraded: std::sync::Mutex::new(missing),
            battery_runs: Default::default(),
            #[cfg(test)]
            released: Default::default(),
        }
    }

    /// The ladder here at NOW with RUNNING (the queue's jobs here, the last started at LAST): the jobs to stop and
    /// requeue (`Ticked::evict`). Only a machine admitted live has one; by count there is nothing to read.
    pub fn ladder(
        &self,
        b: &saman::Blocking,
        running: &[RunningJob],
        last: LastStart,
        now: u64,
    ) -> LocalLadder {
        #[cfg(target_os = "linux")]
        if let (Admission::Live, Some(p)) = (self.admission, &self.probe) {
            let cores = p.cpus_usable(b).map(|c| c.len() as u32).unwrap_or(1);
            let Ok(mem) = p.memory(b) else {
                return LocalLadder::default();
            };
            let limits = self.limits(mem.total_mib, cores);
            let Ok(mut m) = p.machine(b, now, &limits) else {
                return LocalLadder::default();
            };
            m.running = running.to_vec();
            m.last_start = last.at;
            let mut state = saman::lock(&self.ladder_state);
            let (next, ids, out) = ladder_on(&state, &m, &limits, &self.sizing, now);
            *state = next;
            return LocalLadder {
                evict: ids,
                freeze: ladder_froze(&out),
                reading: Some((
                    m.mem_available_mib,
                    limits.reserve_user_mib + limits.floor_mib,
                )),
            };
        }
        let _only_when_used_elsewhere = (&running, &last, &now, &self.ladder_state);
        LocalLadder::default()
    }

    /// The disk guard here at NOW with PINS: the register over the jobs' folder reconciled and sized, a pass, and the
    /// report the hub's disk register takes, with what the pass did. Only a machine admitted live keeps its disk this
    /// way; none when the folder's register or file system can't be read.
    pub fn disk_pass(
        &self,
        b: &saman::Blocking,
        pins: &Pins,
        now: u64,
    ) -> Option<(DiskReport, Vec<Evicted>)> {
        if self.admission != Admission::Live {
            return None;
        }
        let mut reg = Register::open(b, &self.root).ok()?;
        reg.reconcile(b);
        reg.measure(b, MEASURE_BUDGET);
        let root = self.root.clone();
        let mut read =
            || guard::df(b, &root).map_err(|e| villa::Error::io(format!("statvfs: {e}")));
        let mut io = || self.io_full10(b, now);
        let done = pass_on(b, &mut reg, &mut read, pins, now, &mut io);
        let df = read().ok()?;
        let items = reg.items();
        let report = DiskReport {
            free: df.avail,
            total: df.total,
            ours: forseti::disk::freed::ours(&items),
            quota: None,
            btrfs_unallocated: None,
            classes: forseti::disk::classes(&items, now, pins, &DiskRules::standard()),
            items,
            fs: sleipnir::sync::fs::machine_readings(b, std::slice::from_ref(&self.root)),
            ephemeral: false,
            hosted: false,
            ..Default::default()
        };
        Some((report, done))
    }

    /// IO `full avg10` here now, for the guard's pacing; 0 when it can't be read.
    fn io_full10(&self, b: &saman::Blocking, now: u64) -> f64 {
        #[cfg(target_os = "linux")]
        if let Some(p) = &self.probe
            && let Ok(m) = p.machine(b, now, &local_limits(0, 1))
        {
            return m.psi.io_full10;
        }
        let _only_when_used_elsewhere = &now;
        0.0
    }

    pub fn admission(&self) -> Admission {
        self.admission
    }

    /// How many jobs this machine takes at once, as the machines list shows it: the count, or live the workstation
    /// profile's threads (the CPUs usable less the user's four); the fallback count when the probe can't say.
    pub fn slots(&self, b: &saman::Blocking) -> usize {
        if let Admission::Fixed(n) = self.admission {
            return n as usize;
        }
        #[cfg(target_os = "linux")]
        if let Some(Ok(cpus)) = self.probe.as_ref().map(|p| p.cpus_usable(b)) {
            return self
                .reserved(Limits::for_profile(
                    Profile::Workstation,
                    0,
                    cpus.len() as u32,
                ))
                .cores_usable as usize;
        }
        FIXED_SLOTS as usize
    }

    /// Whether JOB may start here now (EFF its effective priority, EXP what its history here expects, the machine as
    /// AT says): its grant, or why it waits.
    pub fn admit(
        &self,
        b: &saman::Blocking,
        job: &Job,
        eff: Priority,
        exp: &Expected,
        at: MachineNow<'_>,
    ) -> Result<Grant, WaitReason> {
        self.admit_with(b, job, eff, exp, at, None)
    }

    /// [`LocalRunner::admit`] with what the hub knows of the job's key (BASIS; none: no history), the machine as AT
    /// says.
    pub fn admit_with(
        &self,
        b: &saman::Blocking,
        job: &Job,
        eff: Priority,
        exp: &Expected,
        at: MachineNow<'_>,
        basis: Option<&forseti::Basis>,
    ) -> Result<Grant, WaitReason> {
        let MachineNow {
            running, last, now, ..
        } = at;
        if let Admission::Fixed(n) = self.admission {
            return admit_on_with(
                job,
                eff,
                exp,
                &counted(running, last, now),
                &Limits::fixed_slots(n),
                basis,
            );
        }
        #[cfg(target_os = "linux")]
        if let Some(p) = &self.probe {
            let ask = Ask {
                job,
                eff,
                exp,
                basis,
            };
            match self.live(b, p, &ask, at) {
                Ok(r) => {
                    self.set_degraded(None);
                    return r;
                }
                Err(e) => {
                    let why = format!("this machine's probe failed ({e})");
                    self.warn(&why);
                    self.set_degraded(Some(ProbeDown::Failed(why)));
                }
            }
        }
        if self.probe_missing() {
            self.warn("this machine has no probe");
            let mut d = saman::lock(&self.degraded);
            if d.is_none() {
                *d = Some(ProbeDown::Missing("no probe".to_string()));
            }
        }
        // the count admits, but the laptop's own rules hold: light jobs only, the battery rule, its ceiling
        let mut m = counted(running, last, now);
        m.on_ac = self.on_ac(b);
        let limits = self.fallback_limits();
        let limits = if at.force { limits.forced() } else { limits };
        admit_on_with(job, eff, exp, &m, &limits, basis)
    }

    #[cfg(target_os = "linux")]
    fn probe_missing(&self) -> bool {
        self.probe.is_none()
    }

    #[cfg(not(target_os = "linux"))]
    fn probe_missing(&self) -> bool {
        false
    }

    fn warn(&self, what: &str) {
        if !self.warned.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                "runners: {what}: jobs here are admitted by count ({FIXED_SLOTS} at once)"
            );
        }
    }

    /// Admission on the live machine, and the job's reservation once admitted, under the admission lock.
    #[cfg(target_os = "linux")]
    fn live(
        &self,
        b: &saman::Blocking,
        p: &sleipnir::linux::probe::Probe,
        ask: &Ask<'_>,
        at: MachineNow<'_>,
    ) -> std::io::Result<Result<Grant, WaitReason>> {
        let Ask {
            job,
            eff,
            exp,
            basis,
        } = *ask;
        let MachineNow {
            running, last, now, ..
        } = at;
        let cores = p.cpus_usable(b).map(|c| c.len() as u32).unwrap_or(1);
        let reservations = p.reservations();
        reservations.with_admit_lock(b, || {
            let mem = p.memory(b)?;
            let limits = self.limits(mem.total_mib, cores);
            let limits = if at.force { limits.forced() } else { limits };
            let mut m = p.machine(b, now, &limits)?;
            m.running = running.to_vec();
            m.last_start = last.at;
            m.last_start_small = last.small;
            let verdict = admit_on_with(job, eff, exp, &m, &limits, basis);
            if let Ok(g) = &verdict {
                self.note_start(&job.id.0, &limits, &m);
                let pid = std::process::id();
                let r = forseti::Reservation {
                    scheduler: SCHEDULER.into(),
                    pid,
                    boot_id: m.boot_id.clone(),
                    start_time: sleipnir::linux::reserve::start_time(b, pid)?,
                    job: job.id.0.clone(),
                    reserve_mib: g.reserve_mib,
                    current_mib: 0,
                    expires: now + job.spec.timeout_s.max(3600),
                };
                reservations.put(b, &r)?;
            }
            Ok(verdict)
        })?
    }

    /// This machine now, with RUNNING (the queue's jobs here, the last started at LAST), and its budget, as backfill
    /// reads them; none when it admits by count (there is no budget to reserve) or the probe can't read it.
    pub fn state(
        &self,
        b2: &saman::Blocking,
        running: &[RunningJob],
        last: LastStart,
        now: u64,
    ) -> Option<(MachineState, forseti::Budget)> {
        #[cfg(target_os = "linux")]
        if let (Admission::Live, Some(p)) = (self.admission, &self.probe) {
            let cores = p.cpus_usable(b2).map(|c| c.len() as u32).unwrap_or(1);
            let limits = self.limits(p.memory(b2).ok()?.total_mib, cores);
            let mut m = p.machine(b2, now, &limits).ok()?;
            m.running = running.to_vec();
            m.last_start = last.at;
            m.last_start_small = last.small;
            let b = forseti::budget(&m, &limits);
            return Some((m, b));
        }
        let _only_when_used_elsewhere = (&running, &last, &now);
        None
    }

    /// The memory ladder's state on this machine now (what it did last) and what a tick reads of the machine (its
    /// level and trigger), with RUNNING the queue's jobs here; none when it admits by count or the probe can't read it.
    pub fn ladder_state(
        &self,
        b: &saman::Blocking,
        running: &[RunningJob],
        last: LastStart,
        now: u64,
    ) -> Option<(forseti::Ladder, forseti::StepOut)> {
        #[cfg(target_os = "linux")]
        if let (Admission::Live, Some(p)) = (self.admission, &self.probe) {
            let cores = p.cpus_usable(b).map(|c| c.len() as u32).unwrap_or(1);
            let limits = self.limits(p.memory(b).ok()?.total_mib, cores);
            let mut m = p.machine(b, now, &limits).ok()?;
            m.running = running.to_vec();
            m.last_start = last.at;
            let state = saman::lock(&self.ladder_state).clone();
            let out = ladder_on(&state, &m, &limits, &self.sizing, now).2;
            return Some((state, out));
        }
        let _only_when_used_elsewhere = (&running, &last, &now);
        None
    }

    /// The jobs whose reservation was released so far, in order.
    #[cfg(test)]
    pub fn released(&self) -> Vec<String> {
        saman::lock(&self.released).clone()
    }

    /// Job ID ended here: its reservation goes.
    pub fn release(&self, b: &saman::Blocking, id: &str) {
        #[cfg(test)]
        saman::lock(&self.released).push(id.to_string());
        #[cfg(target_os = "linux")]
        if let Some(p) = &self.probe
            && let Err(e) = p.reservations().remove(b, SCHEDULER, id)
        {
            tracing::debug!("runners: job {id}'s reservation: {e}");
        }
        #[cfg(not(target_os = "linux"))]
        let _only_when_used_elsewhere = &id;
    }
}

/// What a job here uses, in MiB: its SLICE's non-reclaimable memory (`anon + kernel + shmem`, never the page cache: the
/// one definition, [`sleipnir::linux::probe::CgroupStat::used_bytes`]), under the user manager's cgroup MANAGER; none
/// when the slice can't be read (design §0.3 R2).
#[cfg(target_os = "linux")]
pub fn slice_used_mib(b: &saman::Blocking, manager: &Path, slice: &str) -> Option<u64> {
    let dir = manager.join(sleipnir::linux::probe::slice_path(slice));
    let s = sleipnir::linux::probe::CgroupStat::read(b, &dir).ok()?;
    Some(s.used_mib())
}

/// The reader of the hub's own jobs' use the queue counts ([`crate::runners::queue::Queue::read_local_use`]): each
/// job's slice under this process's user manager.
#[cfg(target_os = "linux")]
pub fn local_use(b: &saman::Blocking) -> crate::runners::queue::LocalUse {
    let manager = own_manager(b);
    Box::new(move |b, id| slice_used_mib(b, &manager, &crate::exec::unit::job_slice_name(id)))
}

/// The cgroup folder of this process's user manager.
#[cfg(target_os = "linux")]
fn own_manager(b: &saman::Blocking) -> PathBuf {
    let uid = rustix::process::getuid().as_raw();
    let own = eitri::fs::read_to_string(b, "/proc/self/cgroup").unwrap_or_default();
    Path::new("/sys/fs/cgroup").join(sleipnir::linux::probe::manager_cgroup(&own, uid))
}

/// The cgroup folder of local job ID's slice (`drgnx-job-<id>.slice`) under this process's user manager.
#[cfg(target_os = "linux")]
pub fn job_slice_dir(b: &saman::Blocking, id: &str) -> PathBuf {
    own_manager(b).join(sleipnir::linux::probe::slice_path(
        &crate::exec::unit::job_slice_name(id),
    ))
}

/// A machine with nothing read but what runs: the count admission's.
fn counted(running: &[RunningJob], last: LastStart, now: u64) -> MachineState {
    MachineState {
        name: "local".into(),
        profile: Profile::Workstation,
        now,
        boot_id: String::new(),
        mem_total_mib: 0,
        mem_available_mib: 0,
        psi: Psi::default(),
        disk_free_gb: 0,
        disk_total_gb: 0,
        disk_unused_gib: 0,
        disk_health: Default::default(),
        on_ac: true,
        last_start: last.at,
        last_start_small: last.small,
        running: running.to_vec(),
        features: vec![],
        reachable: true,
        others: vec![],
        island: None,
    }
}

/// `forseti::admit` of JOB on M under LIMITS, and its grant: `forseti::size`'s, or under a fixed count the job's own
/// minimum cores and its memory range. EXP is what the job's history expects (unknown without one).
pub fn admit_on(
    job: &Job,
    eff: Priority,
    exp: &Expected,
    m: &MachineState,
    limits: &Limits,
) -> Result<Grant, WaitReason> {
    admit_on_with(job, eff, exp, m, limits, None)
}

/// [`admit_on`] with what the hub knows of the job's key (BASIS; none: no history).
pub fn admit_on_with(
    job: &Job,
    eff: Priority,
    exp: &Expected,
    m: &MachineState,
    limits: &Limits,
    basis: Option<&forseti::Basis>,
) -> Result<Grant, WaitReason> {
    let budget = forseti::budget(m, limits);
    if limits.fixed_slots.is_none() {
        // every other check first (the memory is the grant's), then the grant
        forseti::admit_with_need(job, eff, exp, m, &budget, limits, 0)?;
        let sized = forseti::size_for(basis, &job.id.0, &job.spec, m, limits, &budget, 0)?;
        return Ok(sized.grant);
    }
    forseti::admit(job, eff, exp, m, &budget, limits)?;
    // the runner's per-job ceiling holds under a count too
    let cap = forseti::ceiling::hard(job.spec.mem_mib.max, limits.max_job_mib).min(m.mem_total_mib);
    Ok(Grant {
        cores: job.spec.cores.min,
        mem_cap_mib: cap,
        reserve_mib: job.spec.mem_mib.min.min(cap),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runners::queue::blank_spec;
    use forseti::{JobId, JobState};

    fn job() -> Job {
        Job {
            id: JobId("x1".into()),
            spec: blank_spec("x1"),
            own: Priority::P3,
            submitted: 0,
            state: JobState::Queued,
            attempt: 0,
            evicted_once: false,
            disturbed: false,
            blocked_caller: false,
        }
    }

    fn running(id: &str) -> RunningJob {
        RunningJob {
            id: JobId(id.into()),
            priority: Priority::P3,
            started: 0,
            reserve_mib: 512,
            current_mib: 0,
            cores: 1,
            expected: Expected {
                minutes: 10.0,
                cpu: 1.0,
                mem_p95_mib: None,
                io_p95_mbps: None,
            },
            restartable: true,
            evicted_once: false,
            long_build: false,
        }
    }

    // [D] pure: by count, the machines list shows the count
    #[test]
    fn the_local_runner_shows_its_slots() {
        saman::entry(|b| {
            assert_eq!(
                LocalRunner::new(b, Admission::Fixed(3), Path::new("/")).slots(b),
                3
            );
        })
        .unwrap();
    }

    // [D] pure: by count, the slots; live, the machine's own figures under the workstation profile
    fn unknown() -> Expected {
        Expected {
            minutes: 10.0,
            cpu: 0.0,
            mem_p95_mib: None,
            io_p95_mbps: None,
        }
    }

    #[test]
    fn the_local_runner_admits_by_count_or_by_the_machine() {
        saman::entry(|b2| {
            let fixed = LocalRunner::new(b2, Admission::Fixed(2), Path::new("/"));
            let none = LastStart::default();
            let one = [running("a")];
            assert!(
                fixed
                    .admit(
                        b2,
                        &job(),
                        Priority::P3,
                        &unknown(),
                        MachineNow {
                            running: &one,
                            last: none,
                            now: 100,
                            force: false,
                        },
                    )
                    .is_ok()
            );
            let two = [running("a"), running("b")];
            assert_eq!(
                fixed.admit(
                    b2,
                    &job(),
                    Priority::P3,
                    &unknown(),
                    MachineNow {
                        running: &two,
                        last: none,
                        now: 100,
                        force: false,
                    }
                ),
                Err(WaitReason::Threads)
            );
            let zero = LocalRunner::new(b2, Admission::Fixed(0), Path::new("/"));
            assert_eq!(
                zero.admit(
                    b2,
                    &job(),
                    Priority::P3,
                    &unknown(),
                    MachineNow {
                        running: &[],
                        last: none,
                        now: 100,
                        force: false,
                    }
                ),
                Err(WaitReason::Threads)
            );
            let limits = Limits::for_profile(Profile::Workstation, 32768, 16);
            let mut m = counted(&[], none, 1000);
            m.mem_total_mib = 32768;
            m.mem_available_mib = 16384;
            m.disk_free_gb = 100;
            m.disk_total_gb = 200;
            m.psi.app_mem_some10 = Some(0.0);
            assert!(admit_on(&job(), Priority::P3, &unknown(), &m, &limits).is_ok());
            let mut b = m.clone();
            b.on_ac = false;
            assert_eq!(
                admit_on(&job(), Priority::P3, &unknown(), &b, &limits),
                Err(WaitReason::OnBattery)
            );
            let mut low = m.clone();
            low.mem_available_mib = 4096;
            assert!(matches!(
                admit_on(&job(), Priority::P3, &unknown(), &low, &limits),
                Err(WaitReason::NoRoom { .. })
            ));
            let mut disk = m.clone();
            disk.disk_free_gb = 10;
            assert_eq!(
                admit_on(&job(), Priority::P3, &unknown(), &disk, &limits),
                Err(WaitReason::DiskFloorStop {
                    free_mib: 10 * 1024,
                    stop_mib: 20 * 1024,
                })
            );
        })
        .unwrap();
    }

    // [D] pure (design §5.3 item 3): a small job right after a small one starts here; after a big one it waits
    #[test]
    fn the_local_runner_skips_the_gap_between_small_jobs() {
        let limits = Limits::for_profile(Profile::Workstation, 32768, 16);
        let small = Expected {
            minutes: 1.0,
            cpu: 1.0,
            mem_p95_mib: Some(300),
            io_p95_mbps: None,
        };
        let mut m = counted(
            &[],
            LastStart {
                at: Some(999),
                small: true,
            },
            1000,
        );
        m.mem_total_mib = 32768;
        m.mem_available_mib = 16384;
        m.disk_free_gb = 100;
        m.disk_total_gb = 200;
        m.psi.app_mem_some10 = Some(0.0);
        assert!(admit_on(&job(), Priority::P3, &small, &m, &limits).is_ok());
        m.last_start_small = false;
        assert_eq!(
            admit_on(&job(), Priority::P3, &small, &m, &limits),
            Err(WaitReason::Gap { secs: 9 })
        );
    }

    /// The laptop's machine at NOW with room: 32 GiB, 16 GiB available, 100 GB free, quiet apps.
    fn laptop(now: u64) -> MachineState {
        let mut m = counted(&[], LastStart::default(), now);
        m.mem_total_mib = 32768;
        m.mem_available_mib = 16384;
        m.disk_free_gb = 100;
        m.disk_total_gb = 200;
        m.psi.app_mem_some10 = Some(0.0);
        m
    }

    /// [D] pure (Review 22, blocker 3): a probe error keeps the laptop light-only, on battery pause and under its
    /// ceiling; it admits by count, and says so
    #[test]
    fn a_probe_error_keeps_the_laptop_light_only() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let r = LocalRunner::new(b, Admission::Live, dir.path());
            r.set_max_job_mib(Some(12288));
            let l = r.fallback_limits();
            assert!(l.light_only, "light-only holds when the probe is down");
            assert!(l.no_jobs_on_battery);
            assert_eq!(l.fixed_slots, Some(FIXED_SLOTS));
            assert_eq!(l.max_job_mib, Some(12288));
            let m = laptop(1000);
            let mut heavy = job();
            heavy.spec.weight = forseti::Weight::Heavy;
            assert_eq!(
                admit_on(&heavy, Priority::P3, &unknown(), &m, &l),
                Err(WaitReason::LightOnly)
            );
            assert!(admit_on(&job(), Priority::P3, &unknown(), &m, &l).is_ok());
            // what the probe said at the start is cleared: a container may have no probe
            r.set_degraded(None);
            assert_eq!(r.degraded(), None);
            r.set_degraded(Some(ProbeDown::Failed("the probe failed (x)".into())));
            let d = r.degraded().expect("the machine says its probe is down");
            assert_eq!(
                (d.part.as_str(), d.kind.as_str()),
                ("runners/local", "probe-down")
            );
            assert!(
                d.why.contains("light") && d.why.contains("(x)"),
                "{}",
                d.why
            );
            r.set_degraded(Some(ProbeDown::Missing("no probe: y".into())));
            assert_eq!(r.degraded().expect("missing").kind, "probe-missing");
        })
        .unwrap();
    }

    /// [D] pure (Review 22 second pass, nit 4): with the probe down the battery rule reads the real power supplies, so a
    /// laptop on battery holds a job, and on mains takes it
    #[test]
    fn a_down_probe_still_holds_jobs_on_battery() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let mut r = LocalRunner::new(b, Admission::Live, dir.path());
            #[cfg(target_os = "linux")]
            {
                r.probe = None;
            }
            let sys = dir.path().join("sys");
            for (name, kind, online) in [("BAT0", "Battery", None), ("AC", "Mains", Some("0"))] {
                let p = sys.join("class/power_supply").join(name);
                eitri::fs::create_dir_all(b, &p).unwrap();
                eitri::fs::write(b, p.join("type"), format!("{kind}\n")).unwrap();
                if let Some(o) = online {
                    eitri::fs::write(b, p.join("online"), format!("{o}\n")).unwrap();
                }
            }
            r.sys_root = sys.clone();
            let admit = |r: &LocalRunner| {
                r.admit(
                    b,
                    &job(),
                    Priority::P3,
                    &unknown(),
                    MachineNow {
                        running: &[],
                        last: LastStart::default(),
                        now: 1000,
                        force: false,
                    },
                )
            };
            assert_eq!(admit(&r), Err(WaitReason::OnBattery));
            #[cfg(target_os = "linux")]
            assert!(
                r.degraded().is_some(),
                "a machine admitting by count without a probe says so"
            );
            eitri::fs::write(b, sys.join("class/power_supply/AC/online"), "1\n").unwrap();
            assert!(admit(&r).is_ok());
        })
        .unwrap();
    }

    /// [D] pure (`jobs start --force`): a job started past its soft holds is admitted on battery, which holds every other
    /// job; the next job without it is held again
    #[test]
    fn a_forced_job_starts_here_on_battery() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let mut r = LocalRunner::new(b, Admission::Live, dir.path());
            #[cfg(target_os = "linux")]
            {
                r.probe = None;
            }
            let sys = dir.path().join("sys");
            for (name, kind, online) in [("BAT0", "Battery", None), ("AC", "Mains", Some("0"))] {
                let p = sys.join("class/power_supply").join(name);
                eitri::fs::create_dir_all(b, &p).unwrap();
                eitri::fs::write(b, p.join("type"), format!("{kind}\n")).unwrap();
                if let Some(o) = online {
                    eitri::fs::write(b, p.join("online"), format!("{o}\n")).unwrap();
                }
            }
            r.sys_root = sys;
            let admit = |force: bool| {
                r.admit(
                    b,
                    &job(),
                    Priority::P3,
                    &unknown(),
                    MachineNow {
                        running: &[],
                        last: LastStart::default(),
                        now: 1000,
                        force,
                    },
                )
            };
            assert_eq!(admit(false), Err(WaitReason::OnBattery));
            assert!(admit(true).is_ok(), "{:?}", admit(true));
        })
        .unwrap();
    }

    /// [D] pure (Review 22 second pass, nit 4): under a count the per-job ceiling caps the grant, and the reserve never
    /// passes the cap
    #[test]
    fn a_counted_grant_never_passes_the_per_job_ceiling() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let r = LocalRunner::new(b, Admission::Live, dir.path());
            r.set_max_job_mib(Some(2048));
            let mut j = job();
            j.spec.mem_mib = forseti::Range {
                min: 1024,
                max: 8192,
            };
            let g = admit_on(
                &j,
                Priority::P3,
                &unknown(),
                &laptop(1000),
                &r.fallback_limits(),
            )
            .unwrap();
            assert_eq!(g.mem_cap_mib, 2048);
            assert!(g.reserve_mib <= 2048);
            j.spec.mem_mib = forseti::Range {
                min: 4096,
                max: 8192,
            };
            let g = admit_on(
                &j,
                Priority::P3,
                &unknown(),
                &laptop(1000),
                &r.fallback_limits(),
            )
            .unwrap();
            assert_eq!((g.mem_cap_mib, g.reserve_mib), (2048, 2048));
        })
        .unwrap();
    }

    /// [D] pure (Task 33): the ladder's line names its level and the jobs it guards
    #[test]
    fn the_ladder_line_names_the_level_and_the_jobs() {
        assert_eq!(
            ladder_text(forseti::Level::Normal, 2),
            "memory ladder: normal, 2 jobs running"
        );
        assert_eq!(
            ladder_text(forseti::Level::Danger, 1),
            "memory ladder: danger, 1 job running"
        );
        assert_eq!(
            ladder_text(forseti::Level::Tight, 0),
            "memory ladder: tight, no jobs running"
        );
    }

    /// [D] pure (Task 33): `battery_ok` lets a job start on battery and the run is flagged; a run on mains, or one the
    /// default would have paused, never is
    #[test]
    fn battery_ok_lets_a_job_run_on_battery_and_flags_it() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let r = LocalRunner::new(b, Admission::Fixed(2), dir.path());
            let mut m = laptop(1000);
            m.on_ac = false;
            let ok = local_limits(32768, 16).with_battery_ok(true);
            r.note_start("on-battery", &ok, &m);
            assert!(r.ran_on_battery("on-battery"));
            m.on_ac = true;
            r.note_start("on-mains", &ok, &m);
            assert!(!r.ran_on_battery("on-mains"));
            assert!(!r.ran_on_battery("never-started"));
        })
        .unwrap();
    }

    /// [D] pure (§4.8): the laptop as a runner takes a light job and holds a heavy one (`Mode`).
    #[test]
    fn the_laptop_runner_takes_light_jobs_only() {
        let limits = local_limits(32768, 16);
        assert!(limits.light_only);
        let m = laptop(1000);
        assert!(admit_on(&job(), Priority::P3, &unknown(), &m, &limits).is_ok());
        let mut heavy = job();
        heavy.spec.weight = forseti::Weight::Heavy;
        assert_eq!(
            admit_on(&heavy, Priority::P3, &unknown(), &m, &limits),
            Err(WaitReason::LightOnly)
        );
    }

    /// [D] pure: this machine's reserve for the user is the `jobs.sizing` keys of the machine `local`, read at every use:
    /// without them the light runner's 2048 MiB holds; with them the memory and the threads are theirs, in the limits the
    /// probe admits under and in the ones a failed probe falls back to.
    #[test]
    fn the_local_runner_reads_its_reserve_from_the_setting() {
        saman::entry(|b| {
            let r = LocalRunner::new(b, Admission::Fixed(4), Path::new("/"));
            let (mib, cores) = (32768, 16);
            assert_eq!(r.limits(mib, cores).reserve_user_mib, 2048);
            let table = std::sync::Arc::new(std::sync::Mutex::new(serde_json::json!({})));
            let read = table.clone();
            r.read_sizing(std::sync::Arc::new(move || saman::lock(&read).clone()));
            let plain = r.limits(mib, cores);
            *saman::lock(&table) = serde_json::json!({"machine": {"local": {
                "reserve-mib": 4096, "reserve-threads": 2}}});
            let kept = r.limits(mib, cores);
            assert_eq!(kept.reserve_user_mib, 4096);
            assert_eq!(
                kept.cores_usable + 2,
                plain.cores_usable + plain.reserve_user_threads
            );
            assert_eq!(r.fallback_limits().reserve_user_mib, 4096);
            *saman::lock(&table) = serde_json::json!({"machine": {"other": {"reserve-mib": 4096}}});
            assert_eq!(
                r.limits(mib, cores).reserve_user_mib,
                2048,
                "another machine's"
            );
        })
        .unwrap();
    }

    /// [D] pure (Task 33): a setting change reaches a job that is already waiting, because every try reads the
    /// settings: the heavy job held by the light-only rule starts after `heavy_until` is set and waits again after it
    /// ended; a battery wait ends with `battery_ok`.
    #[test]
    fn a_setting_change_reaches_jobs_already_waiting() {
        saman::entry(|b2| {
            let r = LocalRunner::new(b2, Admission::Fixed(4), Path::new("/"));
            let mut heavy = job();
            heavy.spec.weight = forseti::Weight::Heavy;
            let m = laptop(1000);
            let try_heavy = |m: &MachineState| {
                admit_on(&heavy, Priority::P3, &unknown(), m, &r.limits(32768, 16))
            };
            assert_eq!(
                try_heavy(&m),
                Err(WaitReason::LightOnly),
                "held while it waits"
            );
            r.set_heavy_until(Some(1600));
            assert!(try_heavy(&m).is_ok(), "the next try sees the setting");
            assert!(r.heavy_mode_at(1000));
            let mut later = laptop(1600);
            later.now = 1600;
            assert_eq!(
                try_heavy(&later),
                Err(WaitReason::LightOnly),
                "it ends by itself"
            );
            assert!(!r.heavy_mode_at(1600));
            // the battery: a wait that ends when the setting is switched on, and back
            let mut b = laptop(1000);
            b.on_ac = false;
            let light = || admit_on(&job(), Priority::P3, &unknown(), &b, &r.limits(32768, 16));
            assert_eq!(light(), Err(WaitReason::OnBattery));
            r.set_battery_ok(true);
            assert!(light().is_ok());
            r.set_battery_ok(false);
            assert_eq!(light(), Err(WaitReason::OnBattery));
            // a ceiling on one job's memory, as set
            r.set_max_job_mib(Some(1024));
            assert_eq!(r.limits(32768, 16).max_job_mib, Some(1024));
        })
        .unwrap();
    }

    /// [D] pure: the laptop keeps 2 GiB for its user (a job that would take it waits), and the app gate holds every
    /// job while the user's apps are under pressure.
    #[test]
    fn the_laptop_keeps_2_gb_and_holds_on_app_pressure() {
        let limits = local_limits(32768, 16);
        assert_eq!(limits.reserve_user_mib, 2048);
        let mut m = laptop(1000);
        // floor 1536 + the user's 2048 + the job's 512: room at 4200, none at 3900
        m.mem_available_mib = 4200;
        assert!(admit_on(&job(), Priority::P3, &unknown(), &m, &limits).is_ok());
        m.mem_available_mib = 3900;
        assert!(matches!(
            admit_on(&job(), Priority::P3, &unknown(), &m, &limits),
            Err(WaitReason::NoRoom { .. })
        ));
        let mut apps = laptop(1000);
        apps.psi.app_mem_some10 = Some(3.0);
        assert!(matches!(
            admit_on(&job(), Priority::P3, &unknown(), &apps, &limits),
            Err(WaitReason::Pressure { .. })
        ));
    }

    /// [D] pure (old Task 28 L1): tight holds and stops nothing; in danger (below the user's 2 GiB and the floor, or
    /// the apps above 5 %) our newest job is stopped and requeued, again only after 5 s.
    #[test]
    fn the_local_runner_runs_the_ladder() {
        let limits = local_limits(32768, 16);
        let mut m = laptop(1000);
        let mut old = running("old");
        old.started = 10;
        // both use more than they reserved: only such a job is stopped, never one within its reservation (the user's
        // ruling, 2026-12-14)
        old.current_mib = 2000;
        let mut new = running("new");
        new.started = 20;
        new.current_mib = 2000;
        m.running = vec![old, new];
        let s = forseti::SizingSettings::default();
        let at =
            |st: &forseti::Ladder, m: &MachineState, now: u64| ladder_on(st, m, &limits, &s, now);
        let none = forseti::Ladder::default();
        assert!(at(&none, &m, 1000).1.is_empty(), "normal");
        m.mem_available_mib = 2048 + 1536 + 1000;
        assert!(at(&none, &m, 1000).1.is_empty(), "tight stops nothing");
        // in danger the first reading is held (no single sample stops a job); a second, a second later, stops the newest
        m.mem_available_mib = 2048 + 1536 - 1;
        let (st, ids, _) = at(&none, &m, 1000);
        assert!(ids.is_empty(), "one sample stops nothing");
        let (st, ids, _) = at(&st, &m, 1001);
        assert_eq!(ids, vec!["new".to_string()]);
        let (_, ids, _) = at(&st, &m, 1002);
        assert!(ids.is_empty(), "not again within the settle");
        let (_, ids, _) = at(&st, &m, 1003 + s.danger_settle_s.max(5));
        assert_eq!(ids, vec!["new".to_string()], "again after the settle");
        let mut apps = laptop(1000);
        apps.running = m.running.clone();
        apps.psi.app_mem_some10 = Some(6.0);
        let (st, _, _) = at(&none, &apps, 2000);
        assert_eq!(at(&st, &apps, 2001).1, vec!["new".to_string()]);
    }

    /// [D] pure (the user's ruling, 2026-12-14: our jobs give way): the memory is short and none of our jobs is above its
    /// reservation: the ladder here stops none of them and proposes to freeze the one that uses most, which the job
    /// store's writer decides and its effect carries out on the unit.
    #[test]
    fn the_local_ladder_proposes_a_freeze_for_a_job_within_its_reserve() {
        let limits = local_limits(32768, 16);
        let mut m = laptop(1000);
        let mut a = running("a");
        a.started = 10;
        a.current_mib = 300;
        let mut b = running("b");
        b.started = 20;
        b.current_mib = 100;
        m.running = vec![a, b];
        m.mem_available_mib = 2048 + 1536 - 1;
        let s = forseti::SizingSettings::default();
        let (st, _, _) = ladder_on(&forseti::Ladder::default(), &m, &limits, &s, 1000);
        let (_, ids, out) = ladder_on(&st, &m, &limits, &s, 1001);
        assert!(ids.is_empty(), "no job within its reservation is stopped");
        assert_eq!(ladder_freezes(&out), vec!["a".to_string()], "{out:?}");
    }

    /// [D] deletion safety: the laptop's pass below `clean_below` removes an idle build dir past its age and never one in
    /// use, a young one, a folder the register doesn't hold, or anything outside the root.
    #[test]
    fn the_local_disk_pass_never_removes_what_is_in_use() {
        saman::entry(|b| {
            use forseti::disk::{DiskItem, ItemKind};
            let t = tempfile::tempdir().unwrap();
            let root = t.path().join("root");
            let outside = t.path().join("outside");
            eitri::fs::create_dir_all(b, &outside).unwrap();
            eitri::fs::write(b, outside.join("keep"), b"x").unwrap();
            let now = 10 * 86_400;
            let mut reg = Register::open(b, &root).unwrap();
            for (rel, used) in [("idle", 0), ("busy", 0), ("young", now - 60)] {
                let dir = root.join("slots-target").join(rel);
                eitri::fs::create_dir_all(b, &dir).unwrap();
                eitri::fs::write(b, dir.join("f"), b"bytes").unwrap();
                let item = DiskItem {
                    id: format!("build:{rel}"),
                    kind: ItemKind::BuildDir,
                    owner: "p".into(),
                    machine: String::new(),
                    // large enough that one removal leaves drgnx above its reserve (5 % of the disk: step 3 keeps it)
                    bytes: 100 * guard::GB,
                    last_used: used,
                    created: used,
                    name: None,
                    budget_bytes: None,
                    shared: 0,
                    family: None,
                    sizing: Default::default(),
                    trust: forseti::JobTrust::Private,
                };
                reg.add(b, item, &Path::new("slots-target").join(rel))
                    .unwrap();
            }
            eitri::fs::create_dir_all(b, root.join("stray")).unwrap();
            let mut pins = Pins::default();
            pins.active.insert("build:busy".into());
            // below `clean_below` (80 GB of 1 TB) and above the stop floor (20 GB) throughout: every item past its
            // `min-age` and not in use is planned and removed
            let mut df = || {
                Ok(guard::Df {
                    total: 1000 * guard::GB,
                    avail: 50 * guard::GB,
                })
            };
            let done = pass_on(b, &mut reg, &mut df, &pins, now, &mut || 0.0);
            let removed: Vec<&str> = done
                .iter()
                .filter(|e| e.refused.is_none())
                .map(|e| e.id.as_str())
                .collect();
            assert_eq!(removed, vec!["build:idle"]);
            assert!(!eitri::fs::present(b, root.join("slots-target/idle")));
            assert!(eitri::fs::present(b, root.join("slots-target/busy/f")));
            assert!(eitri::fs::present(b, root.join("slots-target/young/f")));
            assert!(eitri::fs::present(b, root.join("stray")));
            assert!(eitri::fs::present(b, outside.join("keep")));
        })
        .unwrap();
    }
}
