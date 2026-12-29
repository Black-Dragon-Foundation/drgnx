//! What `serve` asks of the machine it runs on (`docs/develop/sleipnir.md`, "Platforms"): the probe and the contract,
//! starting, watching and stopping attempts, the caps (pause, grow, CPU
//! weights), keys and the cleanup of what the attempts leave. `serve`'s protocol loop reaches the machine only through
//! a [`Platform`]: [`LinuxPlatform`] (transient systemd units in job slices, containers under rootless podman, cgroups
//! and PSI) on Linux, [`DarwinPlatform`] (host jobs under Seatbelt, started in their own session) on a Mac.

use super::Pins;
use super::attempts::Meta;
use super::cleanup;
use crate::serve::pool;
use forseti::{Limits, MachineRole, MachineState};
use hofr::{Facts, Missing};
use jord::linux::unit::UnitState;
use jord::ownvar::OwnVar;
use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

/// An attempt's folder of output folders, under its own folder (one subfolder per declared output).
pub(in crate::serve) const OUTPUTS_DIR: &str = "outputs";

#[cfg(all(test, target_os = "linux"))]
#[path = "linux/admit_tests.rs"]
mod admit_tests;
#[cfg(target_os = "linux")]
mod artifacts;
#[cfg(all(test, target_os = "linux"))]
#[path = "linux/caps_tests.rs"]
mod caps_tests;
#[cfg(target_os = "linux")]
mod container;
#[cfg(target_os = "macos")]
mod darwin;
#[cfg(target_os = "linux")]
mod debug_command;
#[cfg(any(test, feature = "fake-platform"))]
pub mod fake;
#[cfg(any(test, feature = "fake-platform"))]
pub mod fake_stream;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(all(test, target_os = "linux"))]
#[path = "linux/net_tests.rs"]
mod net_tests;

#[cfg(target_os = "macos")]
pub use darwin::DarwinPlatform;
#[cfg(target_os = "macos")]
use darwin::native_platform;
#[cfg(target_os = "linux")]
pub use linux::LinuxPlatform;
#[cfg(target_os = "linux")]
use linux::native_platform;
#[cfg(all(test, target_os = "linux"))]
pub(in crate::serve) use linux::{job_caps, net_helper};

/// This machine's own platform for CFG (its binary, [`super::Config::exe_path`]).
pub fn native(b: &saman::Blocking, cfg: &super::Config) -> villa::Result<Box<dyn Platform>> {
    let exe = cfg.exe_path()?;
    native_platform(b, cfg, &exe)
}

/// The owner's disk cap a runner's own config sets, GB: the `quota_gb = N` line under `[disk]` of its `runner.conf`.
/// Only that one shape is read (a TOML subset); anything else is ignored. The hub's value can lower it, never raise it
/// ([`forseti::disk::owners_quota`]).
pub fn disk_quota_gb(text: &str) -> Option<u64> {
    conf_number(text, "disk", "quota_gb")
}

/// What a `runner.conf` says of the owner's cap: no line, a number of GB, or a line that is no number (its value as
/// written). The cap is none in the last case too, and the runner says it does not know it: a quota that cannot be read
/// is never a guess and never "no quota" in silence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuotaReading {
    Unset,
    Gb(u64),
    Unreadable(String),
}

/// [`QuotaReading`] of TEXT.
pub fn disk_quota_reading(text: &str) -> QuotaReading {
    match conf_value(text, "disk", "quota_gb") {
        None => QuotaReading::Unset,
        Some(v) => v.parse().map_or_else(
            |_| QuotaReading::Unreadable(v.to_string()),
            QuotaReading::Gb,
        ),
    }
}

/// How many instances of one slot family the runner's own `runner.conf` allows: `max_slots = N` under `[slots]`;
/// [`crate::sync::slot::DEFAULT_MAX_SLOTS`] without it.
pub fn max_slots(text: &str) -> u32 {
    conf_number(text, "slots", "max_slots")
        .and_then(|n| u32::try_from(n).ok())
        .filter(|n| *n > 0)
        .unwrap_or(crate::sync::slot::DEFAULT_MAX_SLOTS)
}

/// How many times an attempt's end may fail before the runner gives it up, from the runner's own `runner.conf`:
/// `end_tries = N` under `[retry]`; [`super::wait::END_TRIES`] without it (the hub's retry settings are `jobs.sizing`;
/// this count is the runner's own, because the runner decides it with no hub in reach).
pub fn end_tries(text: &str) -> u32 {
    conf_number(text, "retry", "end_tries")
        .and_then(|n| u32::try_from(n).ok())
        .filter(|n| *n > 0)
        .unwrap_or(super::wait::END_TRIES)
}
/// The storage a `runner.conf` names: `ephemeral = true` and `hosted = true` under `[disk]`.
pub fn storage(text: &str) -> Storage {
    let flag = |key: &str| {
        let mut inside = false;
        let mut on = false;
        for line in text.lines().map(str::trim) {
            if line.starts_with('[') {
                inside = line == "[disk]";
            } else if inside
                && let Some(v) = line
                    .strip_prefix(key)
                    .map(str::trim_start)
                    .and_then(|r| r.strip_prefix('='))
            {
                on = v.trim() == "true";
            }
        }
        on
    };
    Storage {
        ephemeral: flag("ephemeral"),
        hosted: flag("hosted"),
    }
}

/// Whether the machine's owner keeps image builds here off the network: `build-net = "off"` under `[features]` of its
/// `runner.conf` (placement spec, decision 2). It wins over every grant: the hub's for a project and the project's
/// consent for every `mine` runner.
pub fn build_net_off(text: &str) -> bool {
    let mut inside = false;
    let mut off = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            inside = line == "[features]";
        } else if inside
            && let Some(v) = line
                .strip_prefix("build-net")
                .map(str::trim_start)
                .and_then(|r| r.strip_prefix('='))
        {
            off = v.trim().trim_matches('"') == "off";
        }
    }
    off
}

/// The number KEY is set to under `[SECTION]` of a `runner.conf` (a TOML subset: `key = N` lines under a table header);
/// anything else is ignored.
fn conf_number(text: &str, section: &str, key: &str) -> Option<u64> {
    conf_value(text, section, key)?.parse().ok()
}

/// What KEY is set to under `[SECTION]` of a `runner.conf`, as written (trimmed); none: no such line.
fn conf_value<'t>(text: &'t str, section: &str, key: &str) -> Option<&'t str> {
    let header = format!("[{section}]");
    let mut inside = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            inside = line == header;
        } else if inside
            && let Some(v) = line
                .strip_prefix(key)
                .map(str::trim_start)
                .and_then(|r| r.strip_prefix('='))
        {
            return Some(v.trim());
        }
    }
    None
}

/// An attempt to start, as `serve` hands it to [`Platform::launch`]: its folder and record, the source it runs on,
/// and what the hub's `start` said. It owns all it holds, so the call can run on a thread of its own (serve frame loop
/// design, item 2).
pub struct LaunchReq {
    pub dir: PathBuf,
    pub meta: Meta,
    pub src: PathBuf,
    /// The file system mounts the layer that a job writes its tree in ([`Platform::tree_layers`]). False: `src` is the
    /// attempt's own, and its containers write it.
    pub layers: bool,
    pub image: Option<String>,
    /// What the runner itself sets for the job ([`jord::ownvar`]): never a name that a frame brought.
    pub env: Vec<OwnVar>,
    pub net_hosts: Vec<String>,
    pub pins: Pins,
    pub parser: String,
    /// The read-only git dir of a `git = "ro"` job (outside its slot), mounted read-only as the source's `.git`, and the mirror
    /// objects it borrows.
    pub git_ro: Option<jord::gitro::GitRo>,
    /// The machine's jobserver fifo, for a job that takes part in it.
    pub jobserver: Option<PathBuf>,
    /// The folders the output pool lent the attempt (`Lease::path`), by output name: mounted for those outputs.
    pub pooled: Vec<crate::sync::outputs::Pooled>,
    /// The job's guard, MiB: its slice's `MemoryMax` and the container's memory ([`pool::job_limits`]). The machine's ceiling
    /// less the runaway margin; a job that needs more meets this limit alone.
    pub guard_mib: u64,
    /// The machine's role at the launch: a shared machine's jobs yield to its user.
    pub role: forseti::MachineRole,
    /// The view of the job's test processes: the folder of its table, mounted read-only with the wrapper.
    pub view: Option<ViewMount>,
}

impl LaunchReq {
    /// Whether the job writes `src` itself, mounted as it is: it gives its changes back, or no layer mounts.
    pub fn own_tree(&self) -> bool {
        self.meta.spec.writes_tree || !self.layers
    }
}

/// The view table of an attempt, written before its run ([`jord::viewtable::write_table`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewMount {
    /// The folder that appears as `/run/drgnx/view.d`.
    pub table: PathBuf,
    /// The folder that appears, writable, as `/run/drgnx/view.f`: the wrapper leaves a record there for a view it could not
    /// make ([`jord::viewtable::ViewFailure`]).
    pub failures: PathBuf,
    /// The folder that appears, writable, as `/run/drgnx/view.s`: the wrapper leaves a record there for each program it
    /// hashed ([`jord::viewtable::Seen`]), so that a program is hashed once for each attempt.
    pub seen: PathBuf,
}

/// What a build phase made of its run ([`Platform::run_phase`]).
#[derive(Debug)]
pub struct PhaseRun {
    /// The build ended with code 0.
    pub ok: bool,
    /// Its output (stdout then stderr), for the attempt's log.
    pub log: Vec<u8>,
}

/// What a runner's own `runner.conf` says of its machine, read the same on every platform.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::serve) struct OwnerConf {
    /// `[disk] ephemeral` and `hosted`.
    pub storage: Storage,
    /// `[disk] quota_gb`.
    pub disk_quota_gb: Option<u64>,
    /// A `quota_gb` line that is no number (its value): the quota is unknown.
    pub quota_unreadable: Option<String>,
    /// `[slots] max_slots`.
    pub max_slots: u32,
    /// `[retry] end_tries`.
    pub end_tries: u32,
}

impl OwnerConf {
    /// The conf of the runner folder ROOT; a folder with none reads as an empty file.
    #[cfg(target_os = "macos")]
    pub(in crate::serve) fn read(b: &saman::Blocking, root: &Path) -> OwnerConf {
        let conf =
            eitri::read_string(b, &root.join("runner.conf"), eitri::SMALL_FILE).unwrap_or_default();
        OwnerConf::of(&conf)
    }

    /// The conf that the text CONF says.
    pub(in crate::serve) fn of(conf: &str) -> OwnerConf {
        OwnerConf {
            storage: storage(conf),
            disk_quota_gb: disk_quota_gb(conf),
            quota_unreadable: match disk_quota_reading(conf) {
                QuotaReading::Unreadable(raw) => Some(raw),
                _ => None,
            },
            max_slots: max_slots(conf),
            end_tries: end_tries(conf),
        }
    }
}

/// The kind of storage a runner works on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Storage {
    /// An instance store or a hosted runner's work disk: it may vanish, so nothing is pinned there and the guard plans
    /// for it going.
    pub ephemeral: bool,
    /// A hosted CI machine: no user to ask, so the guard's floors scale to the disk and a notice is a log line.
    pub hosted: bool,
}

/// How an artifact build's end left the store ([`Platform::artifact_done`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArtifactEnd {
    /// What the build made is the key's artifact now (or a failed build left nothing).
    Committed,
    /// The store held the key already: the same artifact (a key names its content), used as it is. The job passes
    /// with the reason `already-present`.
    AlreadyPresent,
}

/// The machine under `serve`. A call may block (a busy machine makes a short call long); none prompts. A platform is
/// `Send + Sync`: its shared state is behind a lock and each call owns its inputs, so a call can run on a worker thread
/// while the protocol loop answers the hub (serve frame loop design, items 1 and 2).
pub trait Platform: Send + Sync {
    /// The machine as `forseti` reads it at NOW.
    fn machine(&self, b: &saman::Blocking, now: u64, limits: &Limits) -> io::Result<MachineState>;
    /// The admission limits of PROFILE on this machine.
    fn limits(&self, b: &saman::Blocking, role: MachineRole) -> Limits;
    /// This boot (empty when it can't be read).
    fn boot_id(&self, b: &saman::Blocking) -> String;
    /// The account's own runtime folder, where the lock of the account's one runner is ([`super::account`]); none: this OS
    /// has no such folder, and nothing keeps a second runner off the account.
    fn account_dir(&self, _b: &saman::Blocking) -> Option<std::path::PathBuf> {
        None
    }
    /// The runner contract: the facts, or every item missing with its fix.
    fn contract(&self, b: &saman::Blocking) -> Result<Facts, Vec<Missing>>;
    /// Whether attempts outlive the link (Linux: linger).
    fn survives_link(&self, b: &saman::Blocking) -> bool;
    /// Whether the file system of the runner folder mounts the layer that a container job writes its tree in. False: the
    /// job writes a copy of the tree, its own.
    fn tree_layers(&self, _b: &saman::Blocking) -> bool {
        true
    }
    /// What the job runner can't do here (none: it can), what it could not find out in time (podman's `info` that took
    /// longer than its bound: not known, so no refusal), and the features it gives jobs.
    fn job_runner(&self, b: &saman::Blocking) -> (Option<String>, Option<String>, Vec<String>);
    /// Job ID's memory in use, MiB, where it can be read. In this call and every other one that names a job ID
    /// (`kill`, `pause`, `unpause`, `reclaim`, `weight_unit`, `pressure_read`, `job_cgroup`, `job_procs`), ID is the
    /// attempt's run id ([`hofr::JobRef::run_id`]): each attempt has its own slice and container.
    fn current_mib(&self, b: &saman::Blocking, id: &str) -> Option<u64>;
    /// Starts the attempt (its `job.json` written, job-exec running past this `serve`): the name the attempt runs
    /// under (its unit) and job-exec's pid (0 when unknown).
    fn launch(&self, b: &saman::Blocking, req: &LaunchReq) -> villa::Result<(String, u32)>;
    /// Listens in the attempt's folder DIR for the adapter of a debug job, which its job-exec connects
    /// ([`super::stream`]). A platform that runs a debug job's command has to; the default is the unix socket.
    fn stream_listen(
        &self,
        b: &saman::Blocking,
        dir: &std::path::Path,
    ) -> villa::Result<std::sync::Arc<dyn super::stream::Listener>> {
        super::stream_unix::listen(b, dir)
    }
    /// Runs ARGV (a stage's units command) as the attempt would run its command (REQ's image, source and mounts, with
    /// no keys and no network) and returns its output, within a time limit. A command that ran and failed is an error with
    /// the detail [`forseti::classify::LISTING`]: the stage's fault. Any other error is the runner's, which could not run it.
    fn list_units(
        &self,
        b: &saman::Blocking,
        req: &LaunchReq,
        argv: &[String],
    ) -> villa::Result<String>;
    /// Runs ARGV (the stage's build) as [`Platform::list_units`] runs its command (the attempt's image, source and mounts,
    /// no keys, no network), to completion, with no limit but a window with no progress. A build that ends with a code
    /// that is not zero is an answer ([`PhaseRun::ok`] false), not an error; an error means the build could not run.
    fn run_phase(
        &self,
        b: &saman::Blocking,
        req: &LaunchReq,
        argv: &[String],
    ) -> villa::Result<PhaseRun>;
    /// Whether a stage's output keys work here. They are off until after v1 on every real platform (a start that has them is
    /// refused); only the fake of their own rows says yes.
    fn output_keys(&self) -> bool {
        false
    }
    /// Whether this runner makes views for its test processes (its facts' `view`).
    fn can_view(&self) -> bool;
    /// The mount points of REQ's container by class, for the view's table; none: the runner makes no view for it.
    fn view_classes(
        &self,
        b: &saman::Blocking,
        req: &LaunchReq,
    ) -> villa::Result<Option<jord::viewtable::MountClasses>>;
    /// Whether the attempt running under UNIT is still up.
    fn active(&self, b: &saman::Blocking, unit: &str) -> bool;
    /// [`Platform::active`] with a look that failed told apart: a platform that cannot fail the look answers as it does.
    fn unit_state(&self, b: &saman::Blocking, unit: &str) -> UnitState;
    /// Which of UNITS are still up, by one look where the platform has one for many (`systemctl is-active` of all). None: the
    /// look failed, and says nothing of any of them.
    fn units_up(&self, b: &saman::Blocking, units: &[&str]) -> Option<BTreeSet<String>> {
        let mut up = BTreeSet::new();
        for unit in units {
            match self.unit_state(b, unit) {
                UnitState::Up => {
                    up.insert((*unit).to_string());
                }
                UnitState::Down => {}
                UnitState::Unknown => return None,
            }
        }
        Some(up)
    }
    /// Kills job ID's command (its attempt's folder is DIR); job-exec sees it end and writes the verdict the reason
    /// written before names. A job with no container of its own (a host job: an image build) is stopped by job-exec, which
    /// sees the reason at once and stops the job's slice: only the slice's limit goes here.
    /// W is the pool's cgroup writes of a kill; a platform with no cgroups does without it.
    fn kill(
        &self,
        b: &saman::Blocking,
        dir: &Path,
        id: &str,
        w: &jord::linux::resize::KillWrites,
    ) -> villa::Result<()>;
    /// Ends everything of job ID, whose attempt's folder is DIR: its command and its job-exec, which [`Platform::kill`]
    /// leaves to write the verdict. For a job-exec that hangs; the caller writes the verdict before.
    fn end(&self, b: &saman::Blocking, dir: &Path, id: &str) -> villa::Result<()>;
    /// Freezes job ID (the cgroup freezer): the controller's freeze, and the user's `jobs pause`.
    fn pause(&self, b: &saman::Blocking, id: &str) -> villa::Result<()>;
    /// Lets a frozen job ID go on.
    fn unpause(&self, b: &saman::Blocking, id: &str) -> villa::Result<()>;
    /// Asks the kernel to reclaim MIB MiB of frozen job ID's memory by a write of its cgroup FILE (the pool's order,
    /// `memory.reclaim`): to swap, as the job is frozen. An error names why a platform cannot.
    fn reclaim(&self, b: &saman::Blocking, id: &str, file: &str, mib: u64) -> villa::Result<()>;
    /// What job ID's CPU weight is set on; none: no weights on this platform.
    fn weight_unit(&self, b: &saman::Blocking, id: &str) -> Option<String>;
    /// Whether this platform has cgroups, so that the pool has properties to write ([`Platform::set_properties`]).
    fn cgroups(&self) -> bool;
    /// Sets PROPS on UNIT for this boot ([`pool::Order`] is the only caller: the pool writes every cgroup property). An
    /// error names why a platform cannot.
    fn set_properties(
        &self,
        b: &saman::Blocking,
        unit: &pool::Unit,
        props: &[(&'static str, String)],
    ) -> villa::Result<()>;
    /// Hands key NAME's VALUE to the job helper of the attempt in DIR. `NotFound` or `ConnectionRefused`: the helper
    /// isn't listening yet (the key waits); any other error ends the key.
    fn hand_key(&self, b: &saman::Blocking, dir: &Path, name: &str, value: &[u8])
    -> io::Result<()>;
    /// The pass that removes what this hub's attempts left under ROOT and on the machine (only OWNER's prefixed,
    /// labelled items), to run on a thread of its own: its `podman ps`, `systemctl` lists and removals may take
    /// minutes on a busy machine, and the protocol loop (its pings) must not wait for them. The pass gets the token of
    /// the thread it runs on.
    fn cleanup_pass(
        &self,
        b: &saman::Blocking,
        root: &Path,
        owner: &cleanup::Owner,
    ) -> Box<dyn FnOnce(&saman::Blocking) + Send>;
    /// The kernel's own memory-pressure level (a Mac's event), when the platform has one: the controller's look reads it
    /// in place of PSI. None: the look reads the machine's PSI.
    fn pressure(&self) -> Option<forseti::safety::Level>;
    /// Whether the platform can wake the loop when pressure rises (a PSI trigger armed, or a macOS memory-pressure
    /// source). False: the controller runs on the estimates alone (`Facts.psi` is false).
    fn pressure_trigger(&self) -> bool;
    /// Arms the triggers WATCHES (each a stall of its size in the 2 s window of `probe::PSI_WINDOW_US`): WAKE is called
    /// at each event (false: the loop is gone, the watcher ends). A trigger whose file is not there is left out. An error
    /// names why none is armed.
    fn arm_pressure(
        &self,
        b: &saman::Blocking,
        watches: &[jord::linux::probe::Watch],
        wake: Box<dyn Fn() -> bool + Send>,
    ) -> villa::Result<()>;
    /// One look for the controller: the memory figures, the counters of the pressure files and, for each of JOBS, its
    /// figures. None: this platform reads no pressure files (the controller then holds on the estimates alone).
    fn pressure_read(
        &self,
        b: &saman::Blocking,
        jobs: &[String],
    ) -> Option<jord::linux::probe::PressureRead>;
    /// Starts the platform's source of presence: WAKE is called with every session of the machine, once at the start and
    /// at each change (false: the loop is gone, the source ends). An error names why there is no source (a Mac, or a host
    /// with no logind), and the machine is then always away.
    fn arm_presence(
        &self,
        b: &saman::Blocking,
        wake: Box<dyn Fn(jord::sessions::Seen) -> bool + Send>,
    ) -> villa::Result<()>;
    /// Whether ISLAND (`--island`) may be this machine's timing island: whole L3 groups. A platform without a timing
    /// lane refuses any.
    fn island_check(&self, b: &saman::Blocking, island: &str) -> villa::Result<()>;
    /// The island on (its CPU list: timing jobs there, work on the rest) or off (work on every CPU again).
    fn island(&self, b: &saman::Blocking, on: Option<&str>) -> villa::Result<()>;
    /// The runner folder ROOT's filesystem, as the disk guard reads it (`statvfs`).
    fn df(&self, b: &saman::Blocking, root: &Path) -> io::Result<crate::sync::guard::Df>;
    /// The file systems that hold ITEMS (each an id and its path under the runner folder ROOT) with their used bytes
    /// ([`forseti::disk::real`]).
    fn volumes(
        &self,
        b: &saman::Blocking,
        root: &Path,
        items: &[(String, std::path::PathBuf)],
    ) -> Vec<forseti::disk::real::Volume>;
    /// Every filesystem the runner's roots (ROOTS: the runner folder first) live on, as the adapters read them; the
    /// common readings only where a platform has no adapters.
    fn fs_readings(
        &self,
        b: &saman::Blocking,
        roots: &[std::path::PathBuf],
    ) -> Vec<forseti::disk::FsReading>;
    /// What podman holds, as the JSON of `podman system df --format json` (read with a time limit); none where there is
    /// no podman or it does not answer in time. A fake platform answers none: no test runs podman.
    fn podman_df(&self, b: &saman::Blocking) -> Option<String>;
    /// What kind of storage the runner works on (`runner.conf` `[disk] ephemeral` and `hosted`).
    fn storage(&self) -> Storage;
    /// The machine owner's cap on what drgnx keeps here, GB (`runner.conf` `[disk] quota_gb`); none: no cap of its own.
    fn disk_quota_gb(&self) -> Option<u64>;
    /// The value of a `quota_gb` line of `runner.conf` that is no number (none: the line is absent or a number): the
    /// quota is unknown then, and the policy's notices say so.
    fn disk_quota_unreadable(&self) -> Option<String>;
    /// Whether this machine has no IO pressure stall information (PSI): the guard's wait for a quiet disk then reads no
    /// stall, and the policy's notices say so.
    fn io_pressure_missing(&self, b: &saman::Blocking) -> bool;
    /// The most instances one slot family may have here (`runner.conf` `[slots] max_slots`).
    fn max_slots(&self) -> u32;
    /// How many times an attempt's end may fail before the runner gives it up (`runner.conf` `[retry] end_tries`).
    fn end_tries(&self) -> u32;
    /// An artifact build of SPEC in DIR ended: PASSED commits what it made into the store, else drops it; a key the
    /// store holds already is used as it is ([`ArtifactEnd::AlreadyPresent`]). An error names why a platform keeps no
    /// artifacts.
    fn artifact_done(
        &self,
        b: &saman::Blocking,
        dir: &Path,
        spec: &forseti::JobSpec,
        passed: bool,
    ) -> villa::Result<ArtifactEnd>;
    /// An attempt (ATTEMPT, `<job>.<attempt>`) of SPEC in DIR ended: what it kept for itself alone goes (a networked
    /// job's private caches; a Mac's links to its lent folders).
    fn attempt_ended(
        &self,
        b: &saman::Blocking,
        dir: &Path,
        spec: &forseti::JobSpec,
        attempt: &str,
    ) -> villa::Result<()>;
    /// Where resource telemetry reads (the machine's files, its cgroup tree) and its GPU reader, where there is one;
    /// none on a platform that has no such files (no series there, and no error).
    fn telemetry_source(
        &self,
        b: &saman::Blocking,
    ) -> Option<(
        crate::serve::telemetry::Roots,
        Option<Box<dyn crate::serve::telemetry::GpuReader>>,
    )>;
    /// Job ID's cgroup directory, where it has one.
    fn job_cgroup(&self, b: &saman::Blocking, id: &str) -> Option<std::path::PathBuf>;
    /// How many processes of job ID's cgroup run a program named COMM (`rustc`) now: the parallelism a build has, which
    /// the job's result records. None: this platform counts none.
    fn job_procs(&self, b: &saman::Blocking, id: &str, comm: &str) -> Option<u32>;
}
