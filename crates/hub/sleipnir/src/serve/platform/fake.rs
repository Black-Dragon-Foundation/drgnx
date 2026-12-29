//! A double of the machine under `serve`: no systemd, no cgroups, no podman. It answers the [`Platform`] calls from
//! its own state and records what it was asked, so `serve`'s protocol loop runs in a unit test, and in the hub's tests
//! of the in-process runner. It stands for the OS, not for our own code (`docs/develop/sleipnir.md`, "Platforms").
//! Compiled for this crate's tests and, behind `fake-platform`, for another crate's dev-dependency only.

use super::{LaunchReq, Platform, Storage};
use crate::jobs::parse::RowVerdict;
use crate::jobs::result::{ResultJson, RowResult};
use crate::serve::attempts::LOG;
use crate::serve::cleanup;
use crate::serve::pool;
use crate::sync::guard::{Df, GB};
use forseti::safety::Level;
use forseti::{Grant, Limits, MachineRole, Verdict};
use hofr::{Facts, Missing};
use std::collections::{BTreeSet, VecDeque};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};

/// State the fake shares with the test, behind a lock: the fake is `Send + Sync` as every platform is.
pub type Shared<T> = Arc<Mutex<T>>;

/// The wake `serve` arms for presence ([`Platform::arm_presence`]).
pub type PresenceWake = Box<dyn Fn(jord::sessions::Seen) -> bool + Send>;

/// What the fake platform was asked, in order.
#[derive(Default)]
pub struct Calls {
    /// The attempts launched: job and source folder.
    pub launched: Vec<(String, PathBuf)>,
    /// The attempts killed.
    pub killed: Vec<String>,
    /// The attempts ended with their job-exec.
    pub ended: Vec<String>,
    /// The memory every running attempt uses, MiB, as the fake reads it (none: 10).
    pub used_mib: Option<u64>,
    /// The processes named `rustc` the fake counts in every job's cgroup.
    pub rustc: u32,
    /// The cgroup properties the pool set after a start, in order: the cgroup (`Root`, `Work` or `Named("slice")`) and each
    /// property with its value.
    pub props: Vec<(String, Vec<(String, String)>)>,
    /// The limits each launched job started with, in order: the job and each property with its value.
    pub start_limits: Vec<(String, Vec<(String, String)>)>,
    /// The jobs frozen (the controller's freeze, the user's pause), in order.
    pub paused: Vec<String>,
    /// Whether the fake's pause fails (podman's error): the freeze is asked and refused.
    pub pause_fails: bool,
    /// Whether the fake's unpause fails (podman's error): the thaw is asked and refused.
    pub unpause_fails: bool,
    /// Whether a job's slice cannot be found for a slow (the slow is asked and cannot be done).
    pub slow_fails: bool,
    /// The jobs let go on after a freeze.
    pub unpaused: Vec<String>,
    /// The jobs whose processes stand still now: a freeze that worked puts one here, a thaw that worked or a kill takes it
    /// out.
    pub frozen: BTreeSet<String>,
    /// Each reclaim asked of a frozen job: the job and the MiB.
    pub reclaimed: Vec<(String, u64)>,
    /// The MiB each reclaim truly frees: the fake's available memory rises by it (0: a reclaim that moves nothing), and a
    /// job of `job_reads` has it in swap.
    pub reclaim_frees_mib: u64,
    /// The cleanup passes started.
    pub cleanups: usize,
    /// The thread each cleanup pass ran on, by name.
    pub cleanup_threads: Shared<Vec<String>>,
    /// Whether the cleanup passes started from now on panic when they run (a test of a pass that dies).
    pub cleanup_panics: bool,
    /// The island set on (its CPUs) or off, in order.
    pub islands: Vec<Option<String>>,
    /// Each launched attempt's environment.
    pub envs: Vec<Vec<(String, String)>>,
    /// The runner folder's free bytes the fake's `df` says, of 1000 GB: one reading each, the last for good (none:
    /// 500 GB).
    pub disk_free: VecDeque<u64>,
    /// The runner folder whose artifact store a finished build commits into, as the real platform does (none: the fake
    /// only says it committed).
    pub commit_root: Option<PathBuf>,
    /// The used bytes of the one file system under its runner folder (none: it does not say).
    pub disk_used: Option<u64>,
    /// Its `runner.conf`'s disk cap, GB.
    pub quota_gb: Option<u64>,
    /// A `quota_gb` line of its `runner.conf` that is no number (its value).
    pub quota_unreadable: Option<String>,
    /// Its `runner.conf`'s `[retry] end_tries` (none: the runner's default).
    pub end_tries: Option<u32>,
    /// Whether the fake says it has no IO pressure stall information.
    pub no_psi: bool,
    /// Whether the fake can arm a memory-pressure trigger for the runner's own cgroup (`ready` then wakes on the event).
    pub psi_trigger: bool,
    /// The debug adapters that `serve` listened for, in order.
    pub adapters: Vec<std::sync::Arc<super::fake_stream::Adapter>>,
    /// Each trigger `serve` armed: its file, its kind and its stall.
    pub armed: Vec<jord::linux::probe::Watch>,
    /// The counters the fake's pressure files hold, as a [`Platform::pressure_read`] gives them (a test moves them while
    /// `serve` runs); the memory figures and the jobs' are the fake's own.
    pub read: jord::linux::probe::PressureRead,
    /// What the fake reads of a job's cgroup, by job (none: its `used_mib`, no pressure).
    pub job_reads: std::collections::BTreeMap<String, jord::linux::probe::JobRead>,
    /// Whether the fake machine has swap with room.
    pub swap: bool,
    /// The filesystems the fake's adapters read, the runner folder's first.
    pub fs: Vec<forseti::disk::FsReading>,
    /// The kind of storage it says it works on.
    pub storage: Storage,
    /// What the fake's units command prints (none: it can't start).
    pub units: Option<String>,
    /// What a units command that ran and failed left: its exit, then its words (none: it does not fail).
    pub units_err: Option<String>,
    /// Why the units command is refused before it runs, for a fault of the pack (none: it is not).
    pub units_refused: Option<String>,
    /// Whether output keys work on the fake: off, as on every real platform; their own rows set it.
    pub output_keys: bool,
    /// Each units command it was asked to run.
    pub listed: Vec<Vec<String>>,
    /// What a units command prints when its words (joined by a space) hold the key: the first that fits answers, else
    /// [`Calls::units`].
    pub answers: Vec<(String, String)>,
    /// Whether the fake says it makes views.
    pub view: bool,
    /// Whether the fake's build ends with a code that is not zero.
    pub build_fails: bool,
    /// Whether the fake's removal of the program lists (`rm`) ends with a code that is not zero.
    pub rm_fails: bool,
    /// Each build command it was asked to run.
    pub built: Vec<Vec<String>>,
    /// The mount classes it gives for the view's table (none: no view).
    pub classes: Option<jord::viewtable::MountClasses>,
    /// The view table folder of each launched attempt, in order (none: no view).
    pub view_tables: Vec<Option<PathBuf>>,
    /// The command each launched attempt ran with, in order.
    pub commands: Vec<Vec<String>>,
    /// The podman arguments of each container it was asked for (a units command's, a job's), in order, as the real
    /// platform makes them. An attempt with no container, or with an artifact (the fake has no store), adds none.
    pub containers: Vec<Vec<String>>,
    /// How many times the image store's `df` was asked for.
    pub podman_dfs: usize,
    /// Whether the fake's file system mounts no overlay.
    pub no_layers: bool,
    /// The folder of each launched attempt, in order.
    pub dirs: Vec<PathBuf>,
    /// Whether the fake machine runs on battery (its `on_ac` is then false).
    pub on_battery: bool,
    /// The lock of [`Fake::avail_mib`] itself (the one figure, not a copy), for a test that holds only the calls; set when
    /// the test's `serve` starts.
    pub avail: Option<Shared<u64>>,
}

/// The free swap of a fake machine that has some, MiB: more than its jobs hold.
const SWAP_FREE_MIB: u64 = 64_000;

/// The units the fake says are up, shared with the test.
pub type Up = Shared<BTreeSet<String>>;

/// A gate on some of the fake's calls (`contract`, `machine`, `launch`, `kill`, `cleanup-pass`, `attempt-ended`, `artifact-commit`): each says its name as it begins,
/// and the one the gate holds waits until the test lets it through, so a test sees what `serve` does while a call of
/// the machine is slow.
pub struct Gate {
    held: &'static str,
    open: Mutex<mpsc::Receiver<()>>,
    said: Mutex<mpsc::Sender<&'static str>>,
}

impl Gate {
    /// A gate that holds the calls named HELD: the test lets one through for each `()` it sends on the first end, and
    /// every one for good when it drops it; it hears each call's name, held or not, on the second.
    pub fn new(held: &'static str) -> (Arc<Gate>, mpsc::Sender<()>, mpsc::Receiver<&'static str>) {
        let (open_tx, open) = mpsc::channel();
        let (said, heard) = mpsc::channel();
        let gate = Gate {
            held,
            open: Mutex::new(open),
            said: Mutex::new(said),
        };
        (Arc::new(gate), open_tx, heard)
    }

    fn at(&self, b: &saman::Blocking, call: &'static str) {
        saman::delivered(saman::lock(&self.said).send(call), "the test's ear");
        if call == self.held {
            // a gate the test dropped is open for good
            let _opened = saman::recv(b, &saman::lock(&self.open)).is_ok();
        }
    }
}

/// The fake machine: a 32 GB, 8-core shared machine with 500 of 1000 GB free, where every launched attempt passes.
pub struct Fake {
    /// The fake machine's runtime folder (`$XDG_RUNTIME_DIR`): the account's lock is there, and nothing else of `serve`'s.
    pub runtime: PathBuf,
    /// What it was asked.
    pub calls: Shared<Calls>,
    /// The attempts' units it says are up.
    pub up: Up,
    /// The kernel's memory-pressure level, as a Mac's event would set it (none: the PSI ladder).
    pub pressure: Shared<Option<Level>>,
    /// The probe's features: what the machine has (`podman`, `kvm`), none by default.
    pub features: Vec<String>,
    /// The boot id it reports, so a test can make it the hub's.
    pub boot_id: String,
    /// The rows (by name, all passing) each launched attempt's result holds; none: a result without rows.
    pub rows: Vec<String>,
    /// What the host lacks of the runner contract (`hello-ok`'s `missing`, the health check's judgement); empty: it
    /// meets the contract. One item by default, so a test of `serve` alone sees the answer of a host that lacks one.
    pub missing: Vec<Missing>,
    /// The gate on its calls, when a test holds one ([`Gate`]).
    pub gate: Option<Arc<Gate>>,
    /// Whether a launched attempt ends at once (its result is written at the launch, as job-exec would at a command's
    /// end); false: it runs on, and the test writes its result ([`Fake::passing`]).
    pub ends: bool,
    /// The memory the fake machine says is available, MiB: a test changes it while `serve` runs.
    pub avail_mib: Shared<u64>,
    /// Whether a look at an attempt's unit fails now (the tool does not answer): a test changes it while `serve` runs.
    pub look_fails: Shared<bool>,
    /// Whether a read of the machine goes through the gate as `machine` (an admission reads it): a test sets it once the
    /// hello, which reads it too, is answered.
    pub machine_gated: Shared<bool>,
    /// The wake `serve` armed for the pressure trigger (`calls.psi_trigger` set): a test calls it as the kernel would.
    pub pressure_wake: Shared<Option<Box<dyn Fn() -> bool + Send>>>,
    /// The wake `serve` armed for presence: a test calls it with the sessions, as logind's source would.
    pub presence_wake: Shared<Option<PresenceWake>>,
}

impl Fake {
    /// The call NAME begins: said to the gate, and held there when it holds that call.
    fn at(&self, b: &saman::Blocking, name: &'static str) {
        if let Some(g) = &self.gate {
            g.at(b, name);
        }
    }

    /// Makes the podman arguments of REQ's container, the job's or that of the command BESIDE it, and keeps them: refused
    /// where the machine's own platform refuses. The rows of output keys (off until after v1) make none, and a Mac has no
    /// containers.
    #[cfg(target_os = "linux")]
    fn contained(
        &self,
        b: &saman::Blocking,
        req: &LaunchReq,
        beside: Option<&[String]>,
    ) -> villa::Result<()> {
        let output_keys = saman::lock(&self.calls).output_keys;
        if output_keys {
            return Ok(());
        }
        if let Some(words) = super::container::dry(b, req, beside)? {
            saman::lock(&self.calls).containers.push(words);
        }
        Ok(())
    }

    #[cfg(not(target_os = "linux"))]
    fn contained(
        &self,
        _b: &saman::Blocking,
        _req: &LaunchReq,
        _beside: Option<&[String]>,
    ) -> villa::Result<()> {
        Ok(())
    }

    /// A fake that meets the runner contract: what the hub's tests of the in-process runner run `serve` on, so the
    /// runner's health check passes.
    pub fn healthy(runtime: PathBuf) -> Fake {
        Fake {
            missing: vec![],
            ..Fake::new(runtime)
        }
    }

    /// A fake with RUNTIME its runtime folder and nothing recorded yet.
    pub fn new(runtime: PathBuf) -> Fake {
        Fake {
            runtime,
            calls: Shared::default(),
            up: Shared::default(),
            pressure: Shared::default(),
            features: vec![],
            boot_id: "fake-boot".into(),
            rows: vec![],
            missing: vec![Missing {
                what: "fake item".into(),
                fix: "nothing to do".into(),
                late: false,
            }],
            gate: None,
            ends: true,
            avail_mib: Arc::new(Mutex::new(16_384)),
            look_fails: Shared::default(),
            machine_gated: Shared::default(),
            pressure_wake: Shared::default(),
            presence_wake: Shared::default(),
        }
    }

    /// The result of a passing run of attempt ATTEMPT under GRANT, as the fake writes it at a launch.
    pub fn passing(&self, attempt: u32, grant: Grant) -> ResultJson {
        ResultJson {
            verdict: Verdict::Pass,
            step: None,
            infra: None,
            counts: Default::default(),
            rows: self
                .rows
                .iter()
                .map(|name| RowResult {
                    name: name.clone(),
                    verdict: RowVerdict::Pass,
                    attempt,
                    machine: "fake".into(),
                    excerpt: None,
                })
                .collect(),
            failing: vec![],
            machine: "fake".into(),
            grant,
            wall_s: 0.0,
            cpu_s: 0.0,
            mem_peak_mib: 0,
            peak_with_cache_mib: 0,
            io_mib: 0,
            written_mib: 0,
            disk_end: None,
            mem_overshoot_mib: None,
            peaks: vec![],
            cache: None,
            recorded: None,
            phases: vec![],
            disturbed: false,
            log: String::new(),
        }
    }
}

impl Platform for Fake {
    fn end_tries(&self) -> u32 {
        saman::lock(&self.calls)
            .end_tries
            .unwrap_or(crate::serve::wait::END_TRIES)
    }

    fn machine(
        &self,
        b: &saman::Blocking,
        now: u64,
        limits: &Limits,
    ) -> io::Result<forseti::MachineState> {
        if *saman::lock(&self.machine_gated) {
            self.at(b, "machine");
        }
        // the free space is what `df` reads next: admission and the disk guard see one disk
        // as the Linux platform reads it: what the work disk's filesystem says of itself
        let disk_health = saman::lock(&self.calls)
            .fs
            .first()
            .map(|r| r.health())
            .unwrap_or_default();
        let disk_free_gb = saman::lock(&self.calls)
            .disk_free
            .front()
            .map_or(500, |avail| avail / GB);
        Ok(forseti::MachineState {
            name: "fake".into(),
            role: limits.role,
            now,
            boot_id: self.boot_id.clone(),
            mem_total_mib: 32_768,
            mem_available_mib: *saman::lock(&self.avail_mib),
            disk_free_gb,
            disk_total_gb: 1000,
            disk_unused_gib: 0,
            disk_health,
            on_ac: !saman::lock(&self.calls).on_battery,
            running: vec![],
            features: self.features.clone(),
            reachable: true,
            island: None,
        })
    }
    fn limits(&self, _b: &saman::Blocking, role: MachineRole) -> Limits {
        Limits::for_role(role, 32_768, 8)
    }
    fn account_dir(&self, b: &saman::Blocking) -> Option<PathBuf> {
        // a login makes the folder on a real machine
        eitri::fs::create_dir_all(b, &self.runtime).ok()?;
        Some(self.runtime.clone())
    }
    fn boot_id(&self, _b: &saman::Blocking) -> String {
        self.boot_id.clone()
    }
    fn contract(&self, b: &saman::Blocking) -> Result<Facts, Vec<Missing>> {
        self.at(b, "contract");
        if !self.missing.is_empty() {
            return Err(self.missing.clone());
        }
        Ok(Facts {
            arch: std::env::consts::ARCH.into(),
            os: "linux".into(),
            cores: 8,
            mem_mib: 32_768,
            disk_free_gb: 500,
            linger: true,
            ..Facts::default()
        })
    }
    fn tree_layers(&self, _b: &saman::Blocking) -> bool {
        !saman::lock(&self.calls).no_layers
    }
    fn survives_link(&self, _b: &saman::Blocking) -> bool {
        true
    }
    fn job_runner(&self, _b: &saman::Blocking) -> (Option<String>, Option<String>, Vec<String>) {
        let mut features = vec!["fake-feature".to_string()];
        features.extend(self.features.iter().cloned());
        (None, None, features)
    }
    fn current_mib(&self, _b: &saman::Blocking, _job: &str) -> Option<u64> {
        Some(saman::lock(&self.calls).used_mib.unwrap_or(10))
    }
    fn list_units(
        &self,
        b: &saman::Blocking,
        req: &LaunchReq,
        argv: &[String],
    ) -> villa::Result<String> {
        self.contained(b, req, Some(argv))?;
        let mut c = saman::lock(&self.calls);
        c.listed.push(argv.to_vec());
        let words = argv.join(" ");
        if let Some((_, text)) = c.answers.iter().find(|(k, _)| words.contains(k.as_str())) {
            return Ok(text.clone());
        }
        if let Some(err) = &c.units_refused {
            return Err(
                villa::Error::invalid(err.clone()).with_detail(forseti::classify::infra::PACK)
            );
        }
        if let Some(err) = &c.units_err {
            return Err(villa::Error::invalid(err.clone()).with_detail(forseti::classify::LISTING));
        }
        c.units
            .clone()
            .ok_or_else(|| villa::Error::unavailable("the fake can't start the units command"))
    }
    fn output_keys(&self) -> bool {
        saman::lock(&self.calls).output_keys
    }
    fn run_phase(
        &self,
        _b: &saman::Blocking,
        _req: &LaunchReq,
        argv: &[String],
    ) -> villa::Result<super::PhaseRun> {
        let mut c = saman::lock(&self.calls);
        c.built.push(argv.to_vec());
        let fails = if argv.first().is_some_and(|a| a == "rm") {
            c.rm_fails
        } else {
            c.build_fails
        };
        Ok(super::PhaseRun {
            ok: !fails,
            log: b"the fake's build log\n".to_vec(),
        })
    }
    fn can_view(&self) -> bool {
        saman::lock(&self.calls).view
    }
    fn view_classes(
        &self,
        _b: &saman::Blocking,
        _req: &LaunchReq,
    ) -> villa::Result<Option<jord::viewtable::MountClasses>> {
        Ok(saman::lock(&self.calls).classes.clone())
    }
    fn launch(&self, b: &saman::Blocking, req: &LaunchReq) -> villa::Result<(String, u32)> {
        self.at(b, "launch");
        // as the real platforms do; the rows of output keys alone go on
        if !saman::lock(&self.calls).output_keys {
            jord::ownvar::carried(&req.env)?;
        }
        self.contained(b, req, None)?;
        let unit = format!("fake-{}", req.meta.r.job);
        {
            let mut c = saman::lock(&self.calls);
            c.commands.push(req.meta.spec.command.clone());
            c.view_tables
                .push(req.view.as_ref().map(|v| v.table.clone()));
            c.launched
                .push((req.meta.r.job.clone(), req.src.to_path_buf()));
            c.envs.push(
                req.env
                    .iter()
                    .map(|v| v.pair())
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
            );
            c.dirs.push(req.dir.to_path_buf());
            c.start_limits.push((
                req.meta.r.job.clone(),
                pool::job_limits(req.guard_mib, req.meta.priority)
                    .into_iter()
                    .map(|(k, v)| (k.to_string(), v))
                    .collect(),
            ));
        }
        // what job-exec would leave: its result, and its log after what is there (it appends too)
        eitri::open_append(b, &req.dir.join(LOG), Some(0o644))
            .map_err(std::io::Error::from)
            .and_then(|mut f| f.write_all(b"hello from the fake\n"))
            .map_err(|e| villa::Error::io(e.to_string()).with_source(e))?;
        if self.ends {
            self.passing(req.meta.r.attempt, req.meta.grant)
                .write(b, &req.dir)
                .map_err(|e| villa::Error::io(e.to_string()))?;
        }
        saman::lock(&self.up).insert(unit.clone());
        Ok((unit, 4242))
    }
    fn attempt_ended(
        &self,
        b: &saman::Blocking,
        _dir: &Path,
        _spec: &forseti::JobSpec,
        _attempt: &str,
    ) -> villa::Result<()> {
        self.at(b, "attempt-ended");
        Ok(())
    }
    fn stream_listen(
        &self,
        _b: &saman::Blocking,
        _dir: &Path,
    ) -> villa::Result<std::sync::Arc<dyn crate::serve::stream::Listener>> {
        let (adapter, listener) = super::fake_stream::adapter();
        saman::lock(&self.calls).adapters.push(adapter);
        Ok(listener)
    }
    fn artifact_done(
        &self,
        b: &saman::Blocking,
        dir: &Path,
        spec: &forseti::JobSpec,
        passed: bool,
    ) -> villa::Result<super::ArtifactEnd> {
        self.at(b, "artifact-commit");
        let root = saman::lock(&self.calls).commit_root.clone();
        match root {
            #[cfg(target_os = "linux")]
            Some(root) => super::artifacts::done(b, &root, dir, spec, passed),
            #[cfg(not(target_os = "linux"))]
            Some(_) => {
                let _unused = (dir, spec, passed);
                Err(villa::Error::unavailable(
                    "image artifacts are committed only on Linux",
                ))
            }
            None => Ok(super::ArtifactEnd::Committed),
        }
    }
    fn job_procs(&self, _b: &saman::Blocking, _id: &str, comm: &str) -> Option<u32> {
        Some(if comm == "rustc" {
            saman::lock(&self.calls).rustc
        } else {
            0
        })
    }
    fn cgroups(&self) -> bool {
        true
    }
    fn max_slots(&self) -> u32 {
        crate::sync::slot::DEFAULT_MAX_SLOTS
    }
    /// The fake has no machine files: no series.
    fn telemetry_source(
        &self,
        _b: &saman::Blocking,
    ) -> Option<(
        crate::serve::telemetry::Roots,
        Option<Box<dyn crate::serve::telemetry::GpuReader>>,
    )> {
        None
    }
    fn job_cgroup(&self, _b: &saman::Blocking, _id: &str) -> Option<PathBuf> {
        None
    }
    fn active(&self, _b: &saman::Blocking, unit: &str) -> bool {
        saman::lock(&self.up).contains(unit)
    }
    fn unit_state(&self, b: &saman::Blocking, unit: &str) -> super::UnitState {
        if *saman::lock(&self.look_fails) {
            super::UnitState::Unknown
        } else if self.active(b, unit) {
            super::UnitState::Up
        } else {
            super::UnitState::Down
        }
    }
    fn kill(
        &self,
        b: &saman::Blocking,
        _dir: &Path,
        id: &str,
        _w: &jord::linux::resize::KillWrites,
    ) -> villa::Result<()> {
        // recorded before the gate hears it: a test that heard the kill reads it in `killed` (said first, a loaded
        // machine let the test read `killed` between the two)
        {
            let mut c = saman::lock(&self.calls);
            c.killed.push(id.to_string());
            c.frozen.remove(id);
        }
        self.at(b, "kill");
        Ok(())
    }
    fn end(&self, _b: &saman::Blocking, _dir: &Path, id: &str) -> villa::Result<()> {
        let mut c = saman::lock(&self.calls);
        c.ended.push(id.to_string());
        c.frozen.remove(id);
        if let Some((job, _)) = hofr::run_id_parts(id) {
            saman::lock(&self.up).remove(&format!("fake-{job}"));
        }
        Ok(())
    }
    fn pause(&self, _b: &saman::Blocking, id: &str) -> villa::Result<()> {
        let mut c = saman::lock(&self.calls);
        c.paused.push(id.to_string());
        if c.pause_fails {
            return Err(villa::Error::io(format!("podman pause {id}: refused")));
        }
        c.frozen.insert(id.to_string());
        Ok(())
    }
    fn unpause(&self, _b: &saman::Blocking, id: &str) -> villa::Result<()> {
        let mut c = saman::lock(&self.calls);
        c.unpaused.push(id.to_string());
        if c.unpause_fails {
            return Err(villa::Error::io(format!("podman unpause {id}: refused")));
        }
        c.frozen.remove(id);
        Ok(())
    }
    fn reclaim(&self, _b: &saman::Blocking, id: &str, _file: &str, mib: u64) -> villa::Result<()> {
        let mut c = saman::lock(&self.calls);
        c.reclaimed.push((id.to_string(), mib));
        let mut frees = c.reclaim_frees_mib;
        // a job whose memory the test names moves it to swap, and has no more to give than it holds
        if let Some(j) = c.job_reads.get_mut(id) {
            frees = frees.min(j.need_mib);
            j.need_mib -= frees;
            j.current_mib = j.current_mib.saturating_sub(frees);
            j.swap_mib += frees;
        }
        *saman::lock(&self.avail_mib) += frees;
        Ok(())
    }
    fn weight_unit(&self, _b: &saman::Blocking, id: &str) -> Option<String> {
        (!saman::lock(&self.calls).slow_fails).then(|| format!("drgnx-job-{id}.slice"))
    }
    fn set_properties(
        &self,
        b: &saman::Blocking,
        unit: &pool::Unit,
        props: &[(&'static str, String)],
    ) -> villa::Result<()> {
        self.at(b, "set-properties");
        saman::lock(&self.calls).props.push((
            format!("{unit:?}"),
            props
                .iter()
                .map(|(k, v)| ((*k).to_string(), v.clone()))
                .collect(),
        ));
        Ok(())
    }
    fn hand_key(
        &self,
        _b: &saman::Blocking,
        _dir: &Path,
        _name: &str,
        _value: &[u8],
    ) -> io::Result<()> {
        Err(io::ErrorKind::NotFound.into())
    }
    fn island_check(&self, _b: &saman::Blocking, _island: &str) -> villa::Result<()> {
        Ok(())
    }
    fn island(&self, _b: &saman::Blocking, on: Option<&str>) -> villa::Result<()> {
        saman::lock(&self.calls)
            .islands
            .push(on.map(str::to_string));
        Ok(())
    }
    fn cleanup_pass(
        &self,
        b2: &saman::Blocking,
        _root: &Path,
        _owner: &cleanup::Owner,
    ) -> Box<dyn FnOnce(&saman::Blocking) + Send> {
        // made on the loop itself: a test holds it here to hold the loop
        self.at(b2, "cleanup-pass");
        let mut c = saman::lock(&self.calls);
        c.cleanups += 1;
        let threads = c.cleanup_threads.clone();
        let panics = c.cleanup_panics;
        // the fake has no units, containers or cgroups: the pass only says that it ran
        Box::new(move |_b| {
            let name = std::thread::current().name().unwrap_or("").to_string();
            saman::lock(&threads).push(name);
            assert!(!panics, "a test's cleanup pass dies");
        })
    }
    fn pressure(&self) -> Option<Level> {
        *saman::lock(&self.pressure)
    }
    fn df(&self, _b: &saman::Blocking, _root: &Path) -> io::Result<Df> {
        let mut c = saman::lock(&self.calls);
        let avail = if c.disk_free.len() > 1 {
            c.disk_free.pop_front()
        } else {
            c.disk_free.front().copied()
        };
        Ok(Df {
            total: 1000 * GB,
            avail: avail.unwrap_or(500 * GB),
        })
    }
    fn volumes(
        &self,
        _b: &saman::Blocking,
        _root: &Path,
        items: &[(String, PathBuf)],
    ) -> Vec<forseti::disk::real::Volume> {
        vec![forseti::disk::real::Volume {
            key: "fake".into(),
            used: saman::lock(&self.calls).disk_used,
            ids: items.iter().map(|(id, _)| id.clone()).collect(),
        }]
    }
    fn disk_quota_gb(&self) -> Option<u64> {
        saman::lock(&self.calls).quota_gb
    }
    fn disk_quota_unreadable(&self) -> Option<String> {
        saman::lock(&self.calls).quota_unreadable.clone()
    }
    fn pressure_trigger(&self) -> bool {
        saman::lock(&self.calls).psi_trigger
    }
    fn arm_pressure(
        &self,
        _b: &saman::Blocking,
        watches: &[jord::linux::probe::Watch],
        wake: Box<dyn Fn() -> bool + Send>,
    ) -> villa::Result<()> {
        if !saman::lock(&self.calls).psi_trigger {
            return Err(villa::Error::unavailable("the fake has no PSI trigger"));
        }
        saman::lock(&self.calls).armed.extend_from_slice(watches);
        *saman::lock(&self.pressure_wake) = Some(wake);
        Ok(())
    }
    fn pressure_read(
        &self,
        _b: &saman::Blocking,
        jobs: &[String],
    ) -> Option<jord::linux::probe::PressureRead> {
        let c = saman::lock(&self.calls);
        if !c.psi_trigger {
            return None;
        }
        let used = c.used_mib.unwrap_or(10);
        let mut read = c.read.clone();
        read.avail_mib = *saman::lock(&self.avail_mib);
        read.mem_total_mib = 32_768;
        read.swap_free_mib = if c.swap { SWAP_FREE_MIB } else { 0 };
        for id in jobs {
            let job = c
                .job_reads
                .get(id)
                .copied()
                .unwrap_or(jord::linux::probe::JobRead {
                    need_mib: used,
                    current_mib: used,
                    peak_mib: used,
                    swap_mib: 0,
                    mem_some_us: 0,
                    io_bytes: None,
                    io_written: 0,
                    io_full_us: 0,
                });
            read.jobs.insert(id.clone(), job);
        }
        Some(read)
    }
    fn arm_presence(
        &self,
        _b: &saman::Blocking,
        wake: Box<dyn Fn(jord::sessions::Seen) -> bool + Send>,
    ) -> villa::Result<()> {
        *saman::lock(&self.presence_wake) = Some(wake);
        Ok(())
    }
    fn io_pressure_missing(&self, _b: &saman::Blocking) -> bool {
        saman::lock(&self.calls).no_psi
    }
    fn fs_readings(
        &self,
        _b: &saman::Blocking,
        _roots: &[PathBuf],
    ) -> Vec<forseti::disk::FsReading> {
        saman::lock(&self.calls).fs.clone()
    }
    fn podman_df(&self, _b: &saman::Blocking) -> Option<String> {
        saman::lock(&self.calls).podman_dfs += 1;
        None
    }

    fn storage(&self) -> Storage {
        saman::lock(&self.calls).storage
    }
}
