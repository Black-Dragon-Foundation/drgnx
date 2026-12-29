//! Jobs: the execution layer (`exec/*`; Task 11, container jobs Task 11b, the wake Task 15; `docs/guide/jobs.md`).
//! A job runs in its starter's Gleipnir spec as a unit of its own (a `systemd-run --user` transient unit on Linux,
//! else its own session and process group), its exit and log in `<state>/hub/exec/<id>/`; a hub restart re-attaches
//! it; its end is the `exec-done` event and the starter's wake.
//!
//! - [`unit`]: the transient unit or process group, and re-attaching after a restart.
//! - [`summary`]: cargo test, ERT and domr output read for failing names, at most 20 lines.
//!
//! A job's state is the job store's (`runners::job`), nothing else's: what it is (its `pending`), its process
//! (`Job.proc`: pid, start time, unit, relay, keys), whether it waits, where it runs, its priority, a stop, its exit and
//! how it ended.  Its folder holds outputs only: `log`, `exit` and `why` (the wrapper's and the hub's words about the
//! process, read once when it ends and handed to the store as its verdict) and, once the job layer recorded the end,
//! `summary.json` (what it read of the log: the summary and the rows).  A folder without `summary.json` has no recorded
//! end; the hub's monitor (or, after a restart, the re-attached one) writes it once.
//!
//! The `exec/*` method handlers, `check` (`jobs check`) and the hub's half of [`hostgrants`] (`hostcards`) stay in
//! `holl`'s `exec`; they reach this module through its re-export.

pub mod ask;
pub mod check;
pub mod container;
pub mod debug;
pub mod disk;
pub mod ends;
pub mod feed;
mod finish;
mod freeze;
pub mod hostgrants;
pub mod keys;
pub mod kind;
pub mod logbytes;
pub mod methods;
pub use methods::*;
pub mod net;
pub mod packages;
pub mod progress;
mod queued;
mod running;
pub mod summary;
pub mod toolchain;
pub mod unit;

pub use ask::Ask;
use toolchain::tool_env;
pub use toolchain::{env_stamp, env_stamp_ready};

use crate::agents::launch::{self, NetCell};
use crate::agents::lock::{Enforced, LaunchPlan};
use crate::port::live::LiveJob;
use crate::port::wire_of;
use crate::runners::local::{Admission, LocalRunner};
use crate::runners::projects::Projects;
use crate::runners::queue::{
    self, BuildJob, Machine, Origin, Outcome, Placement, Queue, QueueCfg, StartOn, Submit,
    priority_of,
};
use crate::runners::sync;
use crate::sandbox::SessionShape;
use gleipnir::{Refusal, Rule};
use hattr::host::Boxed;
use jord::linux::progress::{self as pguard, GuardLimits};
use runstav::methods::exec::{ExecDone, ExecRow, ExecStatus, ExecSummary};
use runstav::wire::{Error, ErrorCode};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use unit::Meta;

/// Who started a job: a session (its sandbox runs the job) or the user (their own rights).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Starter {
    Session(String),
    User,
    /// The hub, for a command it doesn't trust (a gate's rerun of an agent's command, a bisect's predicate): run in
    /// the Session launch shape, sealed to its tree, under this label (`sealed-` and letters, digits, `-`, `_`), which
    /// no session holds: its events name no session, so they reach no agent ([`start_sealed`]).
    Sealed(String),
}

impl Starter {
    /// The agent session the job belongs to (its events and wake go there); none for the user's or a sealed job.
    pub fn session(&self) -> Option<String> {
        match self {
            Starter::Session(s) => Some(s.clone()),
            Starter::User | Starter::Sealed(_) => None,
        }
    }
}

/// What a job's output is read as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckKind {
    Cargo,
    Ert,
    Other,
    Container,
}

/// A job to start.
#[derive(Clone, Debug)]
pub struct ExecSpec {
    pub starter: Starter,
    pub cwd: PathBuf,
    /// The session's worktree (a session's job: its `cwd` must be this folder or inside it; a user's job: none).
    pub worktree: Option<PathBuf>,
    pub argv: Vec<String>,
    pub timebox: Duration,
    pub kind: CheckKind,
    /// A container job: `argv` is the command inside the image (kind [`CheckKind::Container`]).
    pub container: Option<ContainerJob>,
    /// What only the user's jobs carry (an agent's is always the default).
    pub user: UserJob,
    /// Where it may run, and how it is placed.
    pub place: Placement,
}

/// A user's job's own name, environment and limits (`exec/start`'s `name`, `env`, `memory_max`, `nice`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UserJob {
    pub name: Option<String>,
    /// Added to the base environment, replacing a variable of the same name.
    pub env: Vec<(String, String)>,
    /// `MemoryMax` of the unit, instead of `agents-job-memory`.
    pub memory_max: Option<String>,
    /// The memory the scheduler reserves for the job, MiB (`exec/start`'s `mem_mib`); none: the default.
    #[serde(default)]
    pub mem_mib: Option<u64>,
    pub nice: Option<i8>,
    /// The job has no time box: `ExecSpec::timebox` is not used and the timer never ends it.
    #[serde(default)]
    pub no_timebox: bool,
    /// The progress guard's stall and silent limits in seconds (`jord::linux::progress`); none: the defaults.
    #[serde(default)]
    pub stall_s: Option<u64>,
    #[serde(default)]
    pub silent_s: Option<u64>,
}

impl ExecSpec {
    /// The job's time box, or none when it runs without one.
    fn time_box(&self) -> Option<Duration> {
        (!self.user.no_timebox).then_some(self.timebox)
    }
}

impl Meta {
    /// How long until the time box ends (none: it never does).
    fn time_left(&self) -> Option<Duration> {
        self.deadline
            .map(|d| Duration::from_secs_f64((d - now()).max(0.0)))
    }
}

/// What makes a job a container job: the allow-list name, the caps from settings, the network the matrix granted.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ContainerJob {
    pub image: String,
    pub caps: container::Caps,
    pub net: Option<NetCell>,
}

/// The in-process runner's platform in unit tests: the double of the OS (no systemd, no podman of its own), whose probe
/// finds FEATURES (`podman`).
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn fake_platform(features: &'static [&'static str]) -> crate::runners::here::Platforms {
    Arc::new(move |b: &saman::Blocking, cfg: &sleipnir::serve::Config| {
        let runtime = cfg.root.join("run");
        eitri::fs::create_dir_all(b, &runtime)
            .map_err(|e| villa::Error::io(format!("{}: {e}", runtime.display())))?;
        // a host that meets the runner contract: its health check passes, so the machine's runner takes jobs
        let mut fake = sleipnir::serve::platform::fake::Fake::healthy(runtime);
        fake.features = features.iter().map(|f| f.to_string()).collect();
        Ok(Box::new(fake) as Box<dyn sleipnir::serve::platform::Platform>)
    })
}

/// What the hub hears of the jobs: a job's end.  (`Queued` and `Admitted` are no longer sent: a job that finds the
/// machine full is recorded as queued and its starter told at once, so no turn waits in the queue.)
#[derive(Clone, Debug)]
pub enum JobEvent {
    /// The job ID of SESSION waits for a free machine slot.
    Queued { session: Option<String>, id: String },
    /// ... and has one now.
    Admitted { session: Option<String>, id: String },
    /// The job ended (its result is written, and it no longer counts as running).
    Done(ExecDone),
}

/// The jobs running now, by the session that started each (a session waits for its own): a view of the jobs' rows
/// ([`Runner::list`]: queued or running until the job layer recorded the end), kept nowhere of its own.
pub struct Live {
    /// The hub's change bus: the job store publishes its commits there once the runner is open ([`Live::follow`] reads
    /// them; the bus is the hub's own when [`Runner::with_bus`] was given one).
    bus: straumr::Bus,
    /// The open runner, once [`Runner::open`] ran (none before: nothing runs).
    jobs: OnceLock<std::sync::Weak<Inner>>,
    /// Jobs a test says run, by session (for the tests of the modules that read the running jobs).
    #[cfg(any(test, feature = "test-support"))]
    started: Mutex<Vec<(String, String)>>,
}

impl Default for Live {
    fn default() -> Live {
        Live::with_bus(straumr::Bus::new(straumr::Limits::default()))
    }
}

impl Live {
    /// The jobs of a runner whose job store publishes on BUS.
    fn with_bus(bus: straumr::Bus) -> Live {
        Live {
            bus,
            jobs: OnceLock::new(),
            #[cfg(any(test, feature = "test-support"))]
            started: Mutex::default(),
        }
    }

    /// Every commit to the job store (a job placed, started, ended) as a change on the bus, from the start: its first
    /// delivery is a resync to where the store is, then each change in order. Read the jobs for what changed
    /// ([`Live::ids`]); the subscription is good from before the runner opens.
    pub fn follow(&self) -> straumr::Subscription {
        self.bus
            .subscribe([straumr::Cursor::start(straumr::StoreId::from(
                crate::runners::job::STORE,
            ))])
    }

    /// Every session's jobs that wait or run, each session's by id: the set that the hub follows.
    pub fn all(&self) -> BTreeMap<String, Vec<LiveJob>> {
        let mut all: BTreeMap<String, Vec<LiveJob>> = BTreeMap::new();
        if let Some(i) = self.jobs.get().and_then(std::sync::Weak::upgrade) {
            for (session, j, m) in i.live_all() {
                all.entry(session).or_default().push(LiveJob {
                    label: m.name.unwrap_or_else(|| m.argv.join(" ")),
                    id: m.id,
                    started: m.started,
                    at: place(&j),
                });
            }
        }
        #[cfg(any(test, feature = "test-support"))]
        for (id, session) in saman::lock(&self.started).iter() {
            all.entry(session.clone()).or_default().push(LiveJob {
                id: id.clone(),
                label: String::new(),
                started: 0.0,
                at: "here".into(),
            });
        }
        for jobs in all.values_mut() {
            jobs.sort_by(|a, b| a.id.cmp(&b.id));
            jobs.dedup_by(|a, b| a.id == b.id);
        }
        all
    }

    /// The running jobs SESSION started, as (id, name, start time in seconds), by id: the name is the job's given
    /// one, else its argv.
    pub fn jobs(&self, session: &str) -> Vec<(String, String, f64)> {
        let listed = match self.jobs.get().and_then(std::sync::Weak::upgrade) {
            Some(i) => i.live_of(session),
            None => vec![],
        };
        let mut out: Vec<(String, String, f64)> = listed
            .into_iter()
            .map(|(_, m)| {
                let label = m.name.unwrap_or_else(|| m.argv.join(" "));
                (m.id, label, m.started)
            })
            .collect();
        #[cfg(any(test, feature = "test-support"))]
        out.extend(
            saman::lock(&self.started)
                .iter()
                .filter(|(_, s)| s == session)
                .map(|(id, _)| (id.clone(), String::new(), 0.0)),
        );
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// Job ID of SESSION runs, as a start records it (for the tests of the modules that read the running jobs).
    #[cfg(any(test, feature = "test-support"))]
    pub fn started(&self, id: &str, session: &str) {
        saman::lock(&self.started).push((id.to_string(), session.to_string()));
    }

    /// The running jobs SESSION started.
    pub fn ids(&self, session: &str) -> Vec<String> {
        self.jobs(session).into_iter().map(|(id, ..)| id).collect()
    }

    /// The jobs SESSION started that wait or run, by id, each once with where it is as the job store says: `queued`
    /// (not placed yet), `on RUNNER`, or `here`.
    pub fn places(&self, session: &str) -> Vec<(String, String)> {
        let listed = match self.jobs.get().and_then(std::sync::Weak::upgrade) {
            Some(i) => i.live_of(session),
            None => vec![],
        };
        let mut out: Vec<(String, String)> =
            listed.into_iter().map(|(j, m)| (m.id, place(&j))).collect();
        #[cfg(any(test, feature = "test-support"))]
        out.extend(
            saman::lock(&self.started)
                .iter()
                .filter(|(_, s)| s == session)
                .map(|(id, _)| (id.clone(), "here".to_string())),
        );
        out.sort();
        out.dedup_by(|a, b| a.0 == b.0);
        out
    }
}

/// Where a job that waits or runs is: `queued`, `on RUNNER` or `here`.
fn place(j: &crate::runners::job::Job) -> String {
    match j.phase.site().map(|s| s.name().to_string()) {
        _ if j.phase.queued() => "queued".to_string(),
        Some(m) if m != queue::LOCAL => format!("on {m}"),
        _ => "here".to_string(),
    }
}

/// A job's slice folder by job id ([`Hooks::guard_slice`]).
pub type GuardSlice = Arc<dyn Fn(&str) -> Option<PathBuf> + Send + Sync>;

/// What a test does after each of the guard's readings of job ID, before the guard waits for the next one
/// ([`Hooks::guard_read`]).
pub type GuardRead = Arc<
    dyn Fn(&str) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> + Send + Sync,
>;

/// What the runner reaches beyond its own folder: the store (a job is an entity), the subscribers (`exec-done`), the
/// memory cap and whether a user systemd carries the units.
#[derive(Clone)]
pub struct Hooks {
    /// The `jobs.db` file: the hub made or migrated it before the runner opens. (A test's hooks name none, and
    /// its runner takes the file beside the job folders.)
    pub store: PathBuf,
    /// The file must be there at each open of it ([`urdr::StoreSpec::must_exist`]).
    pub store_must_exist: bool,
    /// The door of the hub's project table (in `work.db`); none: no project is known (tests).
    pub projects: Option<Arc<dyn crate::runners::projects::ProjectTable>>,
    /// Where a job's record in the hub's work graph is written; none: no record (tests).
    pub work: Option<Arc<dyn Work>>,
    /// The hub's event feed to the user's connections; none: nobody listens (tests).
    pub events: Option<Arc<dyn Events>>,
    /// `MemoryMax` of a unit (`agents-job-memory`).
    pub memory: String,
    pub systemd: bool,
    /// The `podman` binary, found on the PATH when the hub started: where a container job placed here runs it, never
    /// whether this machine has podman (placement reads that from the local runner's probe, `queue::place`).
    pub podman: Option<PathBuf>,
    /// The folder of the relay's binaries (`drgnx-px-<arch>-linux-musl`, next to the hub): the sidecar a container job
    /// granted network runs is imported from there ([`net::prepare_net`]).
    pub px_dir: Option<PathBuf>,
    /// `drgnx-key`, next to the hub: what a keyed command job here runs in front of its command ([`keys`]); none or
    /// missing: such a job is refused (`drgnx doctor` says so).
    pub key_bin: Option<PathBuf>,
    /// How this machine admits the queue's jobs (`runners::local`): live on Linux, else by count.  The user's servers
    /// (no time box) never queue.
    pub admission: Admission,
    /// The machine each session was moved to, kept in the hub's sessions' store: the queue reads it once, at its restart
    /// story, and writes each move; none: no such preference.
    pub sessions: Option<Arc<dyn SessionMachines>>,
    /// The login shell's variables (`env/set`): the base environment of every job and podman the hub starts.
    pub shell_env: crate::shell_env::ShellEnv,
    /// The hub's host addresses and never-set (the browser's watches), which a networked job's proxy judges
    /// `host.drgnx.internal` by; none: fresh empty sets (tests).
    pub nevers: Option<crate::browser::nevers::Nevers>,
    /// What a session's networked job asks the user through (a host port on a card, [`hostgrants`]);
    /// none: its proxy's refusals ask nothing.
    pub cards: Option<Cards>,
    /// The job keys the hub holds and their audit: the hub's one, with its event and audit sinks set. The queue reads
    /// them; none given (tests): an empty set.
    pub keys: Arc<crate::runners::keys::Keys>,
    /// The providers' key variables (`key_env`) as the settings say now: never in a user's job's environment.
    pub key_envs: Arc<dyn Fn() -> Vec<String> + Send + Sync>,
    /// The cgroup folder of a local job's slice, by job id, for the progress guard; none: the job's
    /// `drgnx-job-<id>.slice` under this process's user manager (tests pass a fixture).
    pub guard_slice: Option<GuardSlice>,
    /// Awaited after each reading of the progress guard (tests): the order of a job's output against the guard's
    /// readings is the test's, not a race against the clock.  None: the guard goes straight on.
    pub guard_read: Option<GuardRead>,
    /// The process that leads a job's unit, found by the unit's fixed name (`drgnx-exec-<id>`): what the restart reads
    /// for a job the store says was starting here with no process kept. None: the scope under this process's user
    /// manager ([`unit::scope_leader`]; tests pass their own).
    pub scope_of: Option<ScopeOf>,
    /// What ends the process when the job store's writer is stuck past its close's bound (the hub's control thread's
    /// forced end, [`queue::ForcedEnd`]). None: the queue exits the process itself.
    pub forced_end: Option<queue::ForcedEnd>,
    /// The hub's one disks register, which the job store's urdr store is opened on (the hub gives its own; a test's base
    /// is a register of its own).
    pub disks: urdr::disk::Disks,
    /// The projects' edit histories and the state folder they live in: a runner's applied changes are one version
    /// there. None: they are applied unrecorded (tests).
    pub history: Option<Arc<dyn ReturnedHistory>>,
    /// `jobs.wait-limit` as the settings say now, read at each of the queue's transitions; none: the default (an hour).
    pub wait_limit: Option<queue::WaitLimit>,
    /// `jobs.quiet-minutes` as the settings say now, read at each look at a running job's quiet mark; none: the default
    /// (10).
    pub quiet_minutes: Option<queue::QuietRead>,
    /// `jobs.manifests-per-key` as the settings say now, read at the end of a recorded job; none: the default (4).
    pub manifests_per_key: Option<queue::asks::ManifestsRead>,
    /// The job store's retention bounds (`retention.*`, `jobs.ended-days`) as the settings say now, read at each run;
    /// none: the start values.
    pub retention: Option<queue::RetentionRead>,
    /// `jobs.sizing` as the settings say now, read at each sizing; none: the defaults.
    pub sizing: Option<queue::SizingRead>,
    /// This machine's registry record (`local`: its pause and switches, the one store of them), read before the queue
    /// opens so a paused machine starts no job before the registry's start; none: the defaults.
    #[cfg(all(unix, not(target_os = "android")))]
    pub local: Option<crate::runners::registry::Record>,
    /// The OS's word that a file grew ([`LogWatcher`]): a plain local job's log is written by its process, so the feed
    /// hears of it through this; none: such a log is pushed at the job's end only.
    pub log_watch: Option<LogWatcher>,
    /// Records the ends of checks elsewhere: it hears that there is one, reads them ([`queue::Queue::check_ends`]) and
    /// says which are recorded ([`queue::Queue::told`]). Until then the job store holds an end, and it is heard of again
    /// at the next start. None: an end is recorded, and told to `events`, in this process.
    pub confirm_ends: Option<ConfirmEnds>,
    /// The hub's built runner bundles (`<bundles>/<arch>/sleipnir`): the local runner's `sleipnir serve` process is
    /// installed from there ([`crate::runners::here`]); none: no process (tests, which have a `platform`).
    pub bundles: Option<PathBuf>,
    /// What a test puts in place of the OS and of parts of the job layer. It has no field outside test builds, so a
    /// composition names it in every build.
    pub doubles: Doubles,
}

/// [`Hooks::doubles`]. [`Doubles::default`] is what a test's base has; a product build's holds nothing.
#[derive(Clone)]
#[cfg_attr(not(any(test, feature = "test-support")), derive(Default))]
pub struct Doubles {
    /// The double of the OS a test's local runner runs on, in a thread of the test's process (`sleipnir`'s
    /// `fake-platform`); none: the runner is a `sleipnir serve` process on this machine's own platform. Test builds
    /// only: the hub has the one path.
    #[cfg(any(test, feature = "test-support"))]
    pub platform: Option<crate::runners::here::Platforms>,
    /// The probe of that local runner's `serve` (the hub's `__test_runner_line` and `__test_runner_rest`). Test builds only.
    #[cfg(any(test, feature = "test-support"))]
    pub runner_probe: Arc<crate::runners::here::Probe>,
    /// Unit tests: a session's job runs as the user's do (they have no sandbox helper).
    #[cfg(any(test, feature = "test-support"))]
    pub plain_sessions: bool,
    /// Unit tests: what freezes a tree for a job (in place of `sync::freeze`), so a test holds the freeze where it likes.
    #[cfg(any(test, feature = "test-support"))]
    pub freezer: Option<Freezer>,
    /// Unit tests: awaited with job ID after a networked job's stop handle is registered and before the job store is
    /// asked for the launch (its meta names the sidecar), so a test looks at the runner while the launch is not yet asked.
    #[cfg(any(test, feature = "test-support"))]
    pub launched_hold: Option<GuardRead>,
}

/// [`Hooks::log_watch`]: watches the file at PATH and calls TELL at once (the file may have grown before the watch) and
/// at each change of it; the answer is the watch, which ends when it is dropped. None: the file cannot be watched. It
/// runs on a blocking thread (its token is the first tell's); each later tell gets the token of the watch's own thread.
pub type LogWatcher =
    Arc<dyn Fn(&saman::Blocking, &Path, LogTell) -> Option<Box<dyn Send>> + Send + Sync>;

/// What a [`LogWatcher`] calls when the log may have grown, with its thread's token (the feed reads the new bytes).
pub type LogTell = Box<dyn Fn(&saman::Blocking) + Send + Sync>;

/// [`Hooks::scope_of`]: job ID's unit's leading process and its start time; none when the unit does not live.
pub type ScopeOf = Arc<dyn Fn(&str) -> Option<(i32, u64)> + Send + Sync>;

/// [`Doubles::freezer`]: the tree's freeze, as `sync::freeze` makes it.
#[cfg(any(test, feature = "test-support"))]
pub type Freezer = Arc<dyn Fn(&Path) -> villa::Result<sync::Frozen> + Send + Sync>;

/// [`Hooks::work`]: the job's record in the hub's work graph.
pub trait Work: Send + Sync {
    /// The job NEW starts: its entity's id.
    fn started(&self, new: norn::write::exec::ExecNew) -> Boxed<'_, villa::Result<String>>;
    /// The job of ENTITY ended as END says.
    fn ended(
        &self,
        entity: String,
        end: norn::write::exec::ExecEnd,
    ) -> Boxed<'_, villa::Result<()>>;
}

/// [`Hooks::confirm_ends`]: hears that a check ended.
pub type ConfirmEnds = Arc<dyn Fn() + Send + Sync>;

/// [`Hooks::events`]: an event of the jobs, to every connection that listens.
pub trait Events: Send + Sync {
    fn broadcast(&self, event: &str, data: serde_json::Value);
}

/// [`Hooks::sessions`]: the machine each session's next jobs go to.
pub trait SessionMachines: Send + Sync {
    /// Each session that was moved, with its machine.
    fn read(&self) -> Boxed<'_, villa::Result<Vec<(String, String)>>>;
    /// Session SID was moved to MACHINE: kept with its row. It does not wait for the write.
    fn keep(&self, sid: &str, machine: &str);
}

/// [`Hooks::cards`]: the hub's half of the host-port cards ([`hostgrants`]).
pub type Cards = Arc<dyn hostgrants::CardHub>;

/// [`Hooks::history`]: the projects' edit histories, where a runner's applied changes are one version.
pub trait ReturnedHistory: Send + Sync {
    /// The WRITES about to be applied to TREE, recorded as one version of SESSION's (or RUNNER's) at AT.
    fn record(
        &self,
        b: &saman::Blocking,
        tree: &Path,
        writes: &crate::runners::returned::Writes,
        session: Option<&str>,
        runner: &str,
        at: f64,
    ) -> Result<(), crate::runners::returned::Unrecorded>;
    /// Whether job JOB's patch is held for session SID, whose revert runs now (the revert lists it).
    fn patch_returned(&self, b: &saman::Blocking, sid: &str, job: &str) -> bool;
}

impl Hooks {
    /// [`Hooks::on`] with no `jobs.db` named: a test's.
    #[cfg(any(test, feature = "test-support"))]
    pub fn new(b: &saman::Blocking) -> Hooks {
        Hooks::on(b, PathBuf::new(), false)
    }

    /// The hooks of a hub with none installed, on the `jobs.db` STORE (which MUST_EXIST or may be made), and the host's tools
    /// looked for now (`systemd --user`, `podman`): the look reads the disk, so it takes the token.
    pub fn on(b: &saman::Blocking, store: PathBuf, must_exist: bool) -> Hooks {
        Hooks {
            systemd: unit::systemd_user(b),
            podman: unit::find_on_path(b, "podman"),
            ..Hooks::bare(store, must_exist)
        }
    }

    /// No hook installed and no host tool looked for (no `systemd --user`, no `podman`).
    fn bare(store: PathBuf, store_must_exist: bool) -> Hooks {
        Hooks {
            store,
            store_must_exist,
            projects: None,
            work: None,
            events: None,
            memory: "4G".into(),
            systemd: false,
            podman: None,
            px_dir: std::env::current_exe()
                .ok()
                .and_then(|e| e.parent().map(Path::to_path_buf)),
            key_bin: std::env::current_exe()
                .ok()
                .and_then(|e| e.parent().map(|d| d.join("drgnx-key"))),
            // tests and the conformance lane admit by count, never by the machine they happen to run on
            admission: if cfg!(any(test, feature = "test-hooks", feature = "test-support")) {
                Admission::Fixed(crate::runners::local::FIXED_SLOTS)
            } else {
                Admission::default()
            },
            sessions: None,
            shell_env: crate::shell_env::ShellEnv::default(),
            nevers: None,
            cards: None,
            keys: Arc::default(),
            key_envs: Arc::new(Vec::new),
            guard_slice: None,
            guard_read: None,
            scope_of: None,
            forced_end: None,
            disks: urdr::disk::Disks::default(),
            history: None,
            wait_limit: None,
            quiet_minutes: None,
            manifests_per_key: None,
            retention: None,
            sizing: None,
            #[cfg(all(unix, not(target_os = "android")))]
            local: None,
            log_watch: None,
            confirm_ends: None,
            bundles: None,
            doubles: Doubles::default(),
        }
    }
}

/// A test's base: no hook, no host tool, and no `jobs.db` named. The product has no such value: it names the file.
#[cfg(any(test, feature = "test-support"))]
impl Default for Hooks {
    fn default() -> Hooks {
        Hooks::bare(PathBuf::new(), false)
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Default for Doubles {
    fn default() -> Doubles {
        Doubles {
            // tests (this crate's and the ones that enable `test-support`) never start the machine's own platform: the
            // double of the OS, with podman
            #[cfg(any(test, feature = "test-support"))]
            platform: Some(fake_platform(&["podman"])),
            #[cfg(any(test, feature = "test-support"))]
            runner_probe: Arc::default(),
            #[cfg(any(test, feature = "test-support"))]
            plain_sessions: false,
            #[cfg(any(test, feature = "test-support"))]
            freezer: None,
            #[cfg(any(test, feature = "test-support"))]
            launched_hold: None,
        }
    }
}

/// How a job ended: the job store's end (status, exit, time) with what the job layer read of its log ([`Recorded`]).
#[derive(Clone, Debug)]
struct End {
    status: ExecStatus,
    exit: Option<i32>,
    ended: f64,
    summary: ExecSummary,
    /// Every row of the log, with its verdict and a failure's class (`vordr::rows`), plus the job's own row.
    rows: Vec<vordr::rows::Row>,
}

/// What [`Inner::finish`] reads of a job's log when it ended, kept as `summary.json` in the job's folder: an output
/// like the log, never the job's state (that is the job store's). Its existence says the job layer recorded the end.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Recorded {
    ended: f64,
    summary: ExecSummary,
    #[serde(default)]
    rows: Vec<vordr::rows::Row>,
}

/// The job folder's [`Recorded`].
const RECORDED: &str = "summary.json";

/// The verdict of a job whose process left no exit code and no reason: it was lost.
const LOST: &str = "its process was lost: no exit was written";

/// The open runner's state ([`Runner::inner`]); `jobs check` (in `ratatoskr`) reads its root, queue and the frozen
/// trees, and asks it for ids and a job's project.
pub struct Inner {
    pub root: PathBuf,
    hooks: Hooks,
    seq: AtomicU64,
    finishing: Mutex<HashSet<String>>,
    /// The jobs a watch of this hub waits for or records the end of ([`Inner::watch`]): such a job whose process is gone
    /// is ending, not lost ([`Runner::process_gone`]).
    watching: Mutex<HashSet<String>>,
    /// A watch returned and left [`Inner::watching`]: told by the watch's own end (an event, for a caller that waits for it).
    watch_ended: tokio::sync::Notify,
    events: tokio::sync::broadcast::Sender<JobEvent>,
    /// Every machine's queue (`runners::queue`): this machine's admission and the runners'.
    pub queue: Arc<Queue>,
    /// The running networked jobs' stop doors: a graceful hub stop ends each `infra: proxy` ([`Runner::end_networked`]).
    nets: Mutex<std::collections::HashMap<String, NetStop>>,
    /// The running jobs that write a progress file (`--progress FILE`): the file and what the editors were sent of it.
    progress: Mutex<std::collections::HashMap<String, (PathBuf, progress::Watch)>>,
    /// The OS watch on the log of each running plain local job that a connection follows, by job id (dropped at the
    /// job's end).
    log_watches: Mutex<std::collections::HashMap<String, Box<dyn Send>>>,
    /// The ended jobs whose end is not recorded yet, because a read of the store failed ([`Inner::finish_left`]).
    unfinished: Mutex<BTreeMap<String, Unfinished>>,
    /// The project registry: norn's project table through its door, made at its first use ([`Inner::projects`]).
    projects: tokio::sync::OnceCell<Projects>,
    /// The trees frozen for the checks under way, by check id: every job of a check syncs this one freeze, and it goes
    /// when the check ends (`ratatoskr`'s `exec::check::start`).
    pub frozen: Mutex<BTreeMap<String, Arc<sync::Frozen>>>,
    /// Runs the one freeze of a tree that no check made ([`Inner::freeze_inputs`]): such a freeze walks the whole
    /// worktree, so a burst of jobs makes one walk at a time, never one per job.
    freezing: saman::ordered::Ordered,
    /// Turns true once the queue is put back after a restart ([`Inner::restore`]); a read of the jobs waits for it
    /// ([`Runner::restored`]), so a queued job is never shown before its queue row (its `waiting`) is back.
    restored: tokio::sync::watch::Sender<bool>,
    /// Every task the open runner starts (the queue's tick, links and output, a job's watch and progress, the ends and
    /// restores): ended by [`Runner::stop_tasks`], the first step of the hub's stop of the runners; none starts after it.
    tasks: crate::clock::Shots,
    /// Held by each read of every job that runs on a blocking thread ([`Inner::unrecorded_ends_off`]): the stop of the
    /// tasks cannot end such a thread, so it waits until none holds this.
    reads: tokio::sync::watch::Sender<()>,
    /// The queue's one owner handle: taken, and consumed, by [`Runner::shutdown_queue`] (the hub's stop). `queue` is the
    /// shared handle every other use goes through.
    owner: Mutex<Option<crate::runners::queue::QueueOwner>>,
}

/// A test's runner dropped without the hub's stop ([`Runner::shutdown_queue`]): its queue ends on a thread of its own (the
/// drop does not wait for it; the hub ends its queue in its stop tree, and a test that needs the file free calls the
/// stop).
#[cfg(any(test, feature = "test-support"))]
impl Drop for Inner {
    fn drop(&mut self) {
        if let Some(owner) = saman::lock(&self.owner).take() {
            // a drop never blocks: the end runs on a thread of its own, which the test does not wait for
            annall::done(
                saman::spawn_thread("leidangr-test-runner-end", move |b| drop(owner.end(b)))
                    .map(drop),
                "end the test runner's queue",
            );
        }
    }
}

/// A job's project id and, when its tree is in no registered project, why ([`crate::runners::projects::Resolved::for_job`]).
pub type Who = (forseti::ProjectId, Option<String>);

/// An end that is not recorded yet: when the job ended, and why there is no record.
#[derive(Clone)]
struct Unfinished {
    ended: f64,
    why: String,
}

/// What ends a networked job from outside its watch: the reason, and who to tell once its end is recorded.
type NetStop = tokio::sync::oneshot::Sender<(&'static str, tokio::sync::oneshot::Sender<()>)>;

/// A networked job's relay as its watch holds it.
struct Net {
    net: net::JobNetwork,
    stop: tokio::sync::oneshot::Receiver<(&'static str, tokio::sync::oneshot::Sender<()>)>,
}

/// Why a networked job's relay arm fired.
enum RelayEnd {
    Channel(ferja::owner::End),
    Stop(&'static str, tokio::sync::oneshot::Sender<()>),
}

impl Net {
    async fn ended(&mut self) -> RelayEnd {
        tokio::select! {
            e = self.net.ended() => RelayEnd::Channel(e),
            Ok((why, ack)) = &mut self.stop => RelayEnd::Stop(why, ack),
        }
    }
}

/// The end of a keyed job that a restarted jobs service found running.
pub(crate) const KEYED_RESTART: &str = "infra: the jobs service restarted, and a keyed job's key socket and log went with it. Its work can be half done: look at what it wrote, then start it again";
/// A keyed job's keys and the `drgnx-key` that asks for them, made before its launch: a command job's own key socket
/// and the hub's `drgnx-key`; a container job's copy of the static one in its folder (it asks its sidecar, no socket).
struct KeySocket {
    socket: Option<keys::Socket>,
    keys: Arc<keys::JobKeys>,
    bin: PathBuf,
}

/// A running keyed job's key socket (removed when the job ends) and the task that redacts its output into its log.
struct Keyed {
    socket: Option<keys::Socket>,
    pump: crate::clock::Spawned<()>,
}

/// How long a keyed job's log may take to drain once its process has ended (a child it left may hold the pipe).
const DRAIN: Duration = Duration::from_secs(5);

/// TEXT as job DIR's `why`, from a task (WHAT names it in a failure's log line).
async fn write_why(dir: &Path, text: impl Into<String>, what: &str) {
    let (file, text) = (dir.join("why"), text.into());
    match crate::clock::blocking(move |b| eitri::fs::write(b, file, text)).await {
        Ok(r) => {
            annall::done(r, what);
        }
        Err(e) => tracing::warn!("{what}: {e}"),
    }
}

/// Ends job DIR `infra: proxy` for REASON: the reason line goes to its log, and `why` says so (before the job's
/// process is ended, so its result reads it).
async fn write_infra(dir: &Path, reason: &str) {
    let (dir, line) = (dir.to_owned(), format!("{}: {reason}", net::INFRA));
    let wrote = crate::clock::blocking(move |b| {
        use std::io::Write;
        if let Ok(mut f) = eitri::fs::append(b, dir.join("log"), true) {
            annall::done(writeln!(f, "drgnx: {line}"), "writeln");
        }
        eitri::fs::write(b, dir.join("why"), line)
    })
    .await;
    match wrote {
        Ok(r) => {
            annall::done(r, "eitri::fs::write");
        }
        Err(e) => tracing::warn!("the why of an infra stop was not written: {e}"),
    }
}

/// What a queued job is started from, kept with it in the job store (its `job` row's `pending`; an older hub wrote it as
/// `<dir>/pending.json`, read into the queue once). Its placement is the job's own (`Job.place`, the store's one copy,
/// given to [`Pending::into_spec`]): a copy here held the job's lists a second time.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Pending {
    session: Option<String>,
    /// A sealed job's label ([`Starter::Sealed`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sealed: Option<String>,
    cwd: PathBuf,
    worktree: Option<PathBuf>,
    argv: Vec<String>,
    timebox_s: f64,
    kind: String,
    container: Option<ContainerJob>,
    #[serde(default)]
    user: UserJob,
}

impl Pending {
    /// The folder that the job runs in.
    pub(crate) fn cwd(&self) -> &Path {
        &self.cwd
    }

    fn of(spec: &ExecSpec) -> Pending {
        Pending {
            session: spec.starter.session(),
            sealed: match &spec.starter {
                Starter::Sealed(l) => Some(l.clone()),
                _ => None,
            },
            cwd: spec.cwd.clone(),
            worktree: spec.worktree.clone(),
            argv: spec.argv.clone(),
            timebox_s: spec.timebox.as_secs_f64(),
            kind: spec.kind.name().to_string(),
            container: spec.container.clone(),
            user: spec.user.clone(),
        }
    }

    /// The request as a spec, placed as PLACE (the job's own placement in the store).
    fn into_spec(self, place: Placement) -> ExecSpec {
        ExecSpec {
            starter: match (self.sealed, self.session) {
                (Some(l), _) => Starter::Sealed(l),
                (None, s) => s.map_or(Starter::User, Starter::Session),
            },
            cwd: self.cwd,
            worktree: self.worktree,
            argv: self.argv,
            timebox: Duration::from_secs_f64(self.timebox_s),
            kind: CheckKind::from_name(&self.kind),
            container: self.container,
            user: self.user,
            place,
        }
    }
}

impl ExecSpec {
    /// The scheduler's view of this job: its command, folders, time box and memory range, its PROJECT (the
    /// registry's id for its tree, [`crate::runners::projects`]; empty: none) and its placement's marks.
    pub fn forseti_spec(
        &self,
        id: &str,
        memory: &str,
        project: &forseti::ProjectId,
    ) -> forseti::JobSpec {
        let mut s = queue::blank_spec(id);
        s.command = self.argv.clone();
        s.tree = self.worktree.clone().unwrap_or_else(|| self.cwd.clone());
        // a runner mounts its own checkout of the tree: it is told the folder inside it, never this machine's path
        s.cwd = match self.cwd.strip_prefix(&s.tree) {
            Ok(inside) if !inside.as_os_str().is_empty() => inside.to_path_buf(),
            _ => PathBuf::from("."),
        };
        s.timeout_s = self.time_box().map_or(0, |t| t.as_secs());
        (s.derived.stall_s, s.derived.silent_s) = (self.user.stall_s, self.user.silent_s);
        // the user's `mem_mib` is the reservation as written; a `memory_max` or the default is a size text
        s.mem_mib.max = self
            .user
            .mem_mib
            .unwrap_or_else(|| mem_mib(self.user.memory_max.as_deref().unwrap_or(memory)))
            .max(s.mem_mib.min);
        s.project = project.clone();
        s.local_only = self.place.local_only || self.in_place();
        s.lane = self.place.lane.clone();
        s.keys = self.place.keys.clone();
        s.writes = self.place.writes.clone();
        if self.place.heavy {
            s.weight = forseti::Weight::Heavy;
        }
        s.os = self.place.os;
        s.features = self.place.features.clone();
        s.needs = self
            .place
            .needs
            .iter()
            .cloned()
            .map(forseti::JobId)
            .collect();
        // a test job whose parser counts rows passes only if it ran some: a run of 0 tests (a selector that matched
        // nothing) proves nothing
        if let Some(x) = &self.place.suite {
            if !matches!(x.parser.as_str(), "" | "exit") {
                s.expect.min_ran = Some(1);
            }
            s.derived.dialect = x
                .dialect
                .as_deref()
                .map(|d| d.split_once(':').map_or(d, |(n, _)| n).to_string());
        }
        // a stage of a check: its project file's fields are the job's
        if let Some(pack) = &self.place.pack {
            crate::runners::check::apply(pack, &mut s);
        }
        // placement keeps it off a machine without podman
        s.derived.container = self.container.is_some();
        s
    }

    /// Whether the job acts in place, on this machine's own tree and user (the kind pin: placement offers it this
    /// machine's in-place path, `exec::running::launch`, and no runner): a session's job (the Gleipnir sandbox), a sealed
    /// one, one with keys (the key socket), a container job (its relay and cards), one the progress guard watches and a
    /// server.  A stage, a build or a canary of a check, and any other user command, is placed like any job, this
    /// machine's own runner among the machines.
    fn in_place(&self) -> bool {
        self.place.pack.is_none()
            && (self.starter.session().is_some()
                || matches!(self.starter, Starter::Sealed(_))
                || !self.place.keys.is_empty()
                || self.container.is_some()
                || self.user.stall_s.is_some()
                || self.user.silent_s.is_some()
                || self.user.no_timebox)
    }

    /// The priority the hub gives it when it enters the queue (the job's first `own`; later changes go to `own` only):
    /// the user's own choice, else a check's stage's (`jobs/check` resolved it from the request, which it authorized: a
    /// builder's goes up to `gate`, never `urgent`), else who started it and how.
    fn priority(&self) -> forseti::Priority {
        match self.place.asked_priority {
            Some(n) if self.starter == Starter::User || self.place.pack.is_some() => {
                forseti::Priority::from_number(n)
            }
            _ => priority_of(&self.starter, self.place.background, Origin::Request),
        }
    }
}

/// A systemd size (`512M`, `4G`) in MiB; 4096 when it can't be read.
fn mem_mib(size: &str) -> u64 {
    let (digits, unit) = size.split_at(size.trim_end_matches(['K', 'M', 'G', 'T']).len());
    let n: u64 = digits.parse().unwrap_or(4096);
    match unit {
        "K" => n / 1024,
        "M" => n,
        "G" => n * 1024,
        "T" => n * 1024 * 1024,
        _ => n / (1024 * 1024),
    }
}

/// How long a stop waits for the job's end to be recorded.
const STOP_WAIT: Duration = Duration::from_secs(5);
/// The job folder's file naming the `shared` runner the job ran on: its result is labelled and never counts for a gate.
const SHARED: &str = "shared";
/// The job folder's file with the line saying how the job's rows split over its attempts (`summary::split_line`).
const SPLIT: &str = "split";
/// The job folder's file with what a runner returned and where it went (applied, kept for review, the outputs' folder).
const RETURNED: &str = "returned";
/// The job folder's file with the runner's memory peaks by command and unit (the result's `peaks`, as JSON).
const PEAKS: &str = "peaks";
/// What the user reads when `jobs.db` was missing at the hub's start.
/// The job store's owner did not answer a read.
fn unread(e: villa::Error) -> Error {
    error(
        ErrorCode::Internal,
        format!("the job store could not be read: {}", e.message()),
    )
}

const STORE_MISSING: &str = "jobs.db was missing at this start, and the jobs service made an empty one: its jobs, pass records and allow-lists are not there. To get them back: `drgnx stop`, `drgnx store restore jobs.db FILE` with your last backup (or the older copy that an update keeps: `jobs.db` or `stores/jobs.N/jobs.db` in the hub's state folder), then `drgnx ensure`. If you removed the file yourself, do nothing: this line goes with the next start of the jobs service";

/// The jobs the hub runs.
pub struct Runner {
    inner: OnceLock<Arc<Inner>>,
    /// Why the runners are down: the queue did not open ([`Runner::open`]).
    down: OnceLock<String>,
    /// `jobs.db` was missing at this start of the hub, on a machine where a hub ran before ([`Runner::store_missing`]).
    store_missing: OnceLock<()>,
    /// Why the last settings that came could not be read; none: they were ([`Runner::settings_read`]).
    unread_settings: Mutex<Option<String>>,
    /// Why the queue could not be opened yet, when a later line may still open it ([`Runner::not_opened`]).
    closed: Mutex<Option<String>>,
    /// The service's run ends: no job starts from here ([`Runner::prepare_stop`]).
    stopping: OnceLock<()>,
    /// Held while [`Runner::open`] runs: one open at a time.
    opening: saman::Serial,
    live: Arc<Live>,
    events: tokio::sync::broadcast::Sender<JobEvent>,
    /// The runner's own strict stop tree: the freezes' turns start in it when the runner opens, [`Runner::stop_tasks`] ends
    /// it. The runner's drop only asks the owner to end (a tree dropped with an owner that was asked is no leak).
    owners: saman::tree::Tree,
    /// The worktrees of the sessions whose `exec/start` is on its way (one entry per start; [`Runner::starting`]).
    starting: Mutex<Vec<PathBuf>>,
    /// Whether a reader takes the ends ([`Runner::settling`]).
    owes_ends: AtomicBool,
    /// test-hooks: a merge gate asked about a tree and found a run with no result yet ([`Runner::held_start`] waits for
    /// it). A permit, so the order of the two never matters.
    #[cfg(feature = "test-hooks")]
    gate_waited: tokio::sync::Notify,
}

impl Default for Runner {
    fn default() -> Runner {
        Runner::with_bus(straumr::Bus::new(straumr::Limits::default()))
    }
}

impl Runner {
    /// A runner whose job store publishes its commits on BUS, the hub's change bus.
    pub fn with_bus(bus: straumr::Bus) -> Runner {
        Runner {
            inner: OnceLock::new(),
            down: OnceLock::new(),
            store_missing: OnceLock::new(),
            stopping: OnceLock::new(),
            opening: saman::Serial::new(),
            live: Arc::new(Live::with_bus(bus)),
            events: tokio::sync::broadcast::channel(256).0,
            starting: Mutex::default(),
            owes_ends: AtomicBool::new(false),
            owners: saman::tree::Tree::strict("exec-owners", saman::tree::Mode::InOrder),
            unread_settings: Mutex::default(),
            closed: Mutex::default(),
            #[cfg(feature = "test-hooks")]
            gate_waited: tokio::sync::Notify::new(),
        }
    }
}

impl Drop for Runner {
    /// Only asks: the freezes' owner ends by itself, and nothing waits for it here.
    fn drop(&mut self) {
        if let Some(inner) = self.inner.get() {
            inner.freezing.stop();
        }
    }
}

/// A session's `exec/start` on its way, in its worktree: dropped (answered or refused), it is not.
pub struct Starting<'a> {
    runner: &'a Runner,
    worktree: PathBuf,
}

impl Drop for Starting<'_> {
    fn drop(&mut self) {
        let mut s = saman::lock(&self.runner.starting);
        if let Some(i) = s.iter().position(|w| *w == self.worktree) {
            s.swap_remove(i);
        }
    }
}

/// The job folder's file with the job's facts (`vordr::facts::Facts`), written before it is queued.
const FACTS: &str = "facts.json";

/// The job folder's list of the protected files its sandbox made empty in its tree (`sandbox::note_missing`).
const STUBS: &str = "stubs";

/// The job folder's tree as its key read it at submit ([`Snap`]).
const SNAP: &str = "snap.json";

/// The job folder's files that changed in its tree while it ran, one a line, when its facts went for it.
const MOVED: &str = "moved";

/// The job folder's facts once its tree moved while it ran: no one's evidence, never reused.
const FACTS_MOVED: &str = "facts.moved.json";

/// What a job's result and a gate's note say of a run whose tree moved while it ran (FILES, [`Runner::moved`]).
pub fn moved_line(files: &[String]) -> String {
    if files.is_empty() {
        return "its tree moved while it ran: no facts kept".into();
    }
    format!(
        "its tree moved while it ran ({}): no facts kept; a file a run writes belongs in .gitignore",
        some_paths(files)
    )
}

/// SPEC's facts at submit: its tree's key (the hardened capture of `sleipnir::sync::capture`: the commit's tree, plus
/// the overlay's input key when anything is uncommitted), this machine's env stamp (with a container job's image), the
/// platform and the selector.  None outside a git tree.
async fn facts_of(spec: &ExecSpec) -> Option<(vordr::facts::Facts, Snap)> {
    let cwd = spec.cwd.clone();
    let argv = spec.argv.clone();
    let env = spec.user.env.clone();
    let image = spec.container.as_ref().map(|c| c.image.clone());
    crate::clock::blocking(move |b| {
        let (top, tree_key, snap) = tree_key_at(b, &cwd)?;
        let rel = cwd.strip_prefix(&top).ok()?.to_string_lossy().into_owned();
        let mut stamp = env_stamp(b);
        if let Some(i) = image {
            stamp.push_str("\nimage ");
            stamp.push_str(&i);
        }
        let facts = vordr::facts::Facts {
            tree_key,
            env_stamp: stamp,
            platform: local_platform(),
            selector: vordr::facts::selector(&rel, &argv, &env),
        };
        Some((facts, snap))
    })
    .await
    .ok()
    .flatten()
}

/// This machine's platform in a job's facts: `OS-ARCH/local`.
pub fn local_platform() -> String {
    format!("{}-{}/local", std::env::consts::OS, std::env::consts::ARCH)
}

/// A tree as a job's key read it: the commit's tree and each uncommitted path with its content's hash (none for a
/// deleted one).  Kept in the job's folder ([`SNAP`]) so its end can name what moved ([`Snap::moved`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snap {
    tree: String,
    files: BTreeMap<String, Option<String>>,
}

impl Snap {
    fn of(inputs: &sleipnir::sync::capture::Inputs) -> Snap {
        use sleipnir::sync::capture::Entry;
        let files = inputs
            .manifest
            .iter()
            .map(|e| {
                let hash = match e {
                    Entry::File { sha256, .. } => {
                        Some(sha256.iter().map(|b| format!("{b:02x}")).collect())
                    }
                    Entry::Deleted { .. } => None,
                };
                (String::from_utf8_lossy(e.path()).into_owned(), hash)
            })
            .collect();
        Snap {
            tree: inputs.tree.clone(),
            files,
        }
    }

    /// The paths that differ between this snap and NOW, in git TOP: the commits' trees' changes, then an uncommitted
    /// path changed, added or gone; sorted, each once.  Blocking.
    fn moved(&self, b2: &saman::Blocking, now: &Snap, top: &Path) -> Vec<String> {
        let mut out = std::collections::BTreeSet::new();
        if self.tree != now.tree
            && let Ok(o) = crate::proc::Command::new("git")
                .args([
                    "diff-tree",
                    "-r",
                    "--name-only",
                    "-z",
                    &self.tree,
                    &now.tree,
                ])
                .current_dir(top)
                .output(b2)
        {
            out.extend(
                o.stdout
                    .split(|b| *b == 0)
                    .filter(|p| !p.is_empty())
                    .map(|p| String::from_utf8_lossy(p).into_owned()),
            );
        }
        for path in self.files.keys().chain(now.files.keys()) {
            if self.files.get(path) != now.files.get(path) {
                out.insert(path.clone());
            }
        }
        out.into_iter().collect()
    }
}

/// PATHS for a reader: the first five, then how many more.
fn some_paths(paths: &[String]) -> String {
    let shown = paths.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
    match paths.len() {
        n if n > 5 => format!("{shown} and {} more", n - 5),
        _ => shown,
    }
}

/// The git tree holding CWD, its key now (the commit's tree, plus the overlay's input key when anything is
/// uncommitted) and the tree as read.  Blocking.
fn tree_key_at(b: &saman::Blocking, cwd: &Path) -> Option<(PathBuf, String, Snap)> {
    let top = cwd
        .ancestors()
        .find(|d| eitri::fs::present(b, d.join(".git")))?
        .to_path_buf();
    let inputs = sleipnir::sync::capture::capture(b, &top, &[]).ok()?;
    let overlay =
        (!inputs.manifest.is_empty()).then(|| sleipnir::sync::capture::input_key(&inputs));
    let key = vordr::facts::tree_key(&inputs.tree, overlay.as_deref());
    let snap = Snap::of(&inputs);
    Some((top, key, snap))
}

fn now() -> f64 {
    crate::clock::wall_secs()
}

fn refusal(message: impl Into<String>) -> Refusal {
    Refusal {
        rule: Rule::Malformed,
        path: None,
        message: message.into(),
    }
}

/// PID's start time, or the refusal of the job: without it the restart path cannot tell the job from a reused pid.
fn start_time_or_refuse(read: std::io::Result<u64>, pid: i32) -> Result<u64, Refusal> {
    read.map_err(|e| setup(format!("reading the start time of process {pid}: {e}")))
}

fn setup(message: impl Into<String>) -> Refusal {
    Refusal {
        rule: Rule::Setup,
        path: None,
        message: message.into(),
    }
}

impl Runner {
    /// The runners are down, and WHY.
    pub fn set_down(&self, why: String) {
        tracing::error!("runners: down: {why}");
        annall::done(
            self.down.set(why).map_err(|_| "set"),
            "the runners' down reason",
        );
    }

    /// Open the runner on ROOT (`<state>/hub/exec`) and re-attach the jobs a hub before this one left running.  Runs
    /// inside a tokio runtime.  A second call changes nothing. A queue that does not open (its store or its owner
    /// thread) leaves the runners down with the reason ([`Runner::down`]); every call that needs them is refused with it.
    pub fn open(&self, b: &saman::Blocking, root: PathBuf, hooks: Hooks) {
        // one open at a time: the second caller finds the first's result
        let _opening = self.opening.enter(b);
        if self.inner.get().is_some() || self.down.get().is_some() {
            return;
        }
        let store = hooks.store.clone();
        #[cfg(any(test, feature = "test-support"))]
        let store = if store.as_os_str().is_empty() {
            crate::runners::job::store::file_beside(&root)
        } else {
            store
        };
        let local = LocalRunner::new(b, hooks.admission, &root);
        #[cfg(all(unix, not(target_os = "android")))]
        crate::runners::registry::seed_local(hooks.local.as_ref(), &local);
        let (owner, links) = match Queue::open_keyed(
            b,
            QueueCfg {
                hub_id: "hub".into(),
                exec_root: root.clone(),
                local,
                store,
                store_must_exist: hooks.store_must_exist,
                disks: hooks.disks.clone(),
            },
            hooks.keys.clone(),
        ) {
            Ok(q) => q,
            Err(e) => {
                self.set_down(e.message().to_string());
                return;
            }
        };
        let queue = owner.share();
        let inner = {
            queue.on_job_change(self.live.bus.clone());
            // the job folders are items of the disk engine: it removes them by the policy's rules (`disk.kinds.job-folder`)
            queue.add_disk_source(Arc::new(disk::ExecSource::new(root.clone())));
            // jobs in slices (systemd) count what their slices use; admitting by count reads nothing
            #[cfg(target_os = "linux")]
            if hooks.systemd && hooks.admission == crate::runners::local::Admission::Live {
                queue.read_local_use(crate::runners::local::local_use(b));
            }
            if let Some(read) = hooks.wait_limit.clone() {
                queue.read_wait_limit(read);
            }
            if let Some(read) = hooks.quiet_minutes.clone() {
                queue.read_quiet_minutes(read);
            }
            if let Some(read) = hooks.manifests_per_key.clone() {
                queue.read_manifests_per_key(read);
            }
            if let Some(read) = hooks.retention.clone() {
                queue.read_retention(read);
            }
            if let Some(read) = hooks.sizing.clone() {
                queue.read_sizing(read);
            }
            if let Some(end) = hooks.forced_end.clone() {
                queue.set_forced_end(end);
            }
            // this machine as a runner, for every job that can be placed (its probe says podman, a confined login, kvm)
            if let Err(e) = crate::runners::here::start(
                b,
                &queue,
                crate::runners::here::Spec {
                    root: root.with_file_name("runner"),
                    bundles: hooks.bundles.clone(),
                    #[cfg(any(test, feature = "test-support"))]
                    platform: hooks.doubles.platform.clone(),
                    #[cfg(any(test, feature = "test-support"))]
                    probe: hooks.doubles.runner_probe.clone(),
                },
            ) {
                tracing::warn!("runners: this machine is not a runner: {e}");
            }
            let inner = Arc::new(Inner {
                root,
                hooks,
                seq: AtomicU64::new(0),
                queue,
                finishing: Mutex::new(HashSet::new()),
                watching: Mutex::new(HashSet::new()),
                watch_ended: tokio::sync::Notify::new(),
                nets: Mutex::default(),
                progress: Mutex::default(),
                log_watches: Mutex::default(),
                events: self.events.clone(),
                unfinished: Mutex::default(),
                projects: tokio::sync::OnceCell::new(),
                frozen: Mutex::default(),
                freezing: saman::ordered::Ordered::new("exec-freeze"),
                restored: tokio::sync::watch::channel(false).0,
                tasks: crate::clock::Shots::unowned(),
                reads: tokio::sync::watch::Sender::default(),
                owner: Mutex::new(Some(owner)),
            });
            inner.freezing.start(&self.owners);
            if let Some(sessions) = inner.hooks.sessions.clone() {
                inner
                    .queue
                    .keep_machines_with(Arc::new(move |sid: &str, machine: &str| {
                        sessions.keep(sid, machine)
                    }));
            }
            // a check that ended: its freeze goes, and the editors hear it (`runners/check-ended`), from the one who
            // records the end where there is one
            let weak = Arc::downgrade(&inner);
            let recorded_here = inner.hooks.confirm_ends.is_none();
            let events = inner.hooks.events.clone().filter(|_| recorded_here);
            inner.queue.on_check_ended(Box::new(move |e| {
                if let Some(i) = weak.upgrade() {
                    saman::lock(&i.frozen).remove(&e.check);
                }
                if let Some(ed) = &events {
                    ed.broadcast("runners/check-ended", json!(e));
                }
            }));
            // what a runner returned is put back before its job's end is decided (the queue's file thread runs this): a
            // reader that sees the job ended sees its patch applied and its outputs unpacked
            let weak = Arc::downgrade(&inner);
            inner.queue.on_returned(Arc::new(move |b, job, back| {
                if let Some(i) = weak.upgrade() {
                    let session = Inner::meta_from(job).and_then(|m| m.session);
                    Inner::put_back(
                        b,
                        &i.dir(&job.id),
                        i.hooks.history.as_deref(),
                        &job.id,
                        session,
                        &back,
                    );
                }
            }));
            annall::done(
                self.live
                    .jobs
                    .set(Arc::downgrade(&inner))
                    .map_err(|_| "set"),
                "the live jobs' view",
            );
            annall::done(
                self.inner.set(inner.clone()).map_err(|_| "set"),
                "the open runner",
            );
            inner
        };
        // before the queue's restore, which ends jobs too: those ends are owed as any other
        if self.owes_ends.load(Ordering::SeqCst) {
            inner.queue.owe_ends();
        }
        inner.reattach(b);
        Inner::run_queue(&inner, links);
    }

    /// The runners' tasks end, then the links to the runners (each session's tasks, awaited), then the local runner's
    /// task (with its process): the first steps of the hub's stop of the runners, before [`Runner::shutdown_queue`]
    /// ends the queue's threads. Nothing to do when the runners never opened.
    pub async fn stop_tasks(&self) {
        let Some(inner) = self.inner.get() else {
            return;
        };
        self.owners.stop(&saman::Cancel::new()).await;
        // the restore is one of the tasks below, and the queue answers nothing before it has run
        self.restored().await;
        let end = inner.tasks.stop().await;
        if !end.is_clean() {
            tracing::warn!("runners: a task did not end cleanly: {end}");
        }
        // a task's end leaves its blocking read running, with every job in its hands: no job outlives the stop
        inner.reads.closed().await;
        for session in inner.queue.sessions().await.unwrap_or_default() {
            // cut, not closed: the stop waits for no runner, and the next start's `serve` waits there for the old one
            session.cut().await;
        }
        inner.queue.stop_runner().await;
    }

    /// The queue stopped ([`Queue::stop`]): its owner thread, the job store's writer and the file thread ended and joined,
    /// which closes `jobs.db`'s one connection and frees its lease. The hub's stop tree calls it, off the runtime (it
    /// blocks). Nothing happens, and none is given, when the runners never opened; else the file's end.
    pub fn shutdown_queue(&self, b: &saman::Blocking) -> Option<crate::runners::job::Ended> {
        let owner = saman::lock(&self.inner.get()?.owner).take()?;
        owner.end(b)
    }

    /// Why the runners are down: their queue did not open ([`Runner::open`]), or it ended by itself ([`Queue::down`]). None
    /// while they are open or not yet opened.
    pub fn down(&self) -> Option<&str> {
        match self.down.get() {
            Some(why) => Some(why),
            None => self.inner.get()?.queue.down(),
        }
    }

    /// The hub's start found no `jobs.db` where a hub ran before, and made an empty one: said once in the log, and in
    /// `status` until the hub ends.
    pub fn store_was_missing(&self) {
        if self.store_missing.set(()).is_ok() {
            tracing::warn!("runners: {STORE_MISSING}");
        }
    }

    /// The row of `status.degraded` for a `jobs.db` that was missing at this start.
    pub fn store_missing(&self) -> Option<runstav::methods::hub::Degraded> {
        self.store_missing
            .get()
            .map(|()| runstav::methods::hub::Degraded {
                part: "runners".into(),
                kind: "store-missing".into(),
                why: STORE_MISSING.into(),
            })
    }

    /// The composition could not open the queue for WHY, which a later try may not meet (none: it opens): its one
    /// writer. Until then the runners' calls are refused with it and `status` shows it.
    pub fn not_opened(&self, why: Option<String>) {
        *saman::lock(&self.closed) = why;
    }

    /// Why the queue is not open, when a later try may open it.
    pub fn closed(&self) -> Option<String> {
        saman::lock(&self.closed).clone()
    }

    /// The composition took the settings that came, or REFUSED them and goes on with the ones before: its one writer.
    pub fn settings_read(&self, refused: Option<String>) {
        *saman::lock(&self.unread_settings) = refused;
    }

    /// The row of `status.degraded` while the settings in use are not the last that came.
    pub fn settings_degraded(&self) -> Option<runstav::methods::hub::Degraded> {
        let why = saman::lock(&self.unread_settings).clone()?;
        Some(runstav::methods::hub::Degraded {
            part: "runners".into(),
            kind: "settings".into(),
            why: format!("{why}; the jobs service goes on with the settings from before"),
        })
    }

    /// The row of `status.degraded` while the job store's writer waits for its disk.
    pub fn disk_degraded(&self) -> Option<runstav::methods::hub::Degraded> {
        let views = self.inner.get()?.hooks.disks.views();
        crate::runners::job::store::waits_for_disk(views)
    }

    /// [`Runner::inner`] for the calls whose error is a [`villa::Error`].
    fn opened(&self) -> villa::Result<&Arc<Inner>> {
        self.inner().map_err(|e| match self.down() {
            Some(_) => villa::Error::unavailable(e.message),
            None => villa::Error::invalid(e.message),
        })
    }

    /// The running jobs, by starter.
    pub fn live(&self) -> Arc<Live> {
        self.live.clone()
    }

    /// Queue waits and ends, as they happen (a slow receiver lags; it never holds a job up).
    pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<JobEvent> {
        self.events.subscribe()
    }

    /// This machine's job slots in the queue: `(all, free)` ([`Queue::local_slots`]); none before the runner is open.
    pub async fn slot_counts(&self) -> Option<(usize, usize)> {
        self.inner.get()?.queue.local_slots().await.ok()
    }

    /// The project registry; none before the runner is open.
    pub async fn projects(&self) -> Option<&Projects> {
        Some(self.inner.get()?.projects().await)
    }

    /// Every machine's queue (the runners register in it); none before the runner is open.
    pub fn queue(&self) -> Option<Arc<Queue>> {
        self.inner.get().map(|i| i.queue.clone())
    }

    /// The open runner's state, or why there is none: the runners are down, or not open yet.
    pub fn inner(&self) -> Result<&Arc<Inner>, Refusal> {
        if let Some(why) = self.down() {
            return Err(setup(format!("the runners are down: {why}")));
        }
        self.inner.get().ok_or_else(|| match self.closed() {
            Some(why) => setup(format!("jobs are not open yet: {why}")),
            None => setup("jobs are not open yet"),
        })
    }

    /// Whether [`Runner::open`] ran.
    pub fn is_open(&self) -> bool {
        self.inner.get().is_some()
    }

    /// Every machine's queue, or the refusal that says the jobs are not open yet.
    pub fn open_queue(&self) -> Result<Arc<Queue>, Refusal> {
        Ok(self.inner()?.queue.clone())
    }

    /// Start a job; answers its id.  A session's job runs in that session's sandbox (its worktree, writable, is the
    /// only folder it writes; its CWD must be the worktree or inside it; no sandbox here is a refusal); the user's
    /// runs with the user's rights.  A session's job on a full machine is recorded as queued and the id answered at
    /// once; the user's servers (no time box) never queue.
    pub async fn start(&self, spec: ExecSpec) -> Result<String, Refusal> {
        self.taking()?.clone().start(spec).await
    }

    /// Submit a stage, an artifact build or a canary of a check, typed as the check holds it (its plan is
    /// `spec.place.pack`; the freeze of its tree is the check's own, [`Inner::frozen`]). A pack job is never
    /// in-place ([`ExecSpec::in_place`]): placement offers it the machines' runners, this machine's own among them.
    pub async fn submit_pack(&self, spec: ExecSpec) -> Result<String, Refusal> {
        if spec.place.pack.is_none() {
            return Err(refusal("a pack job carries its plan"));
        }
        self.taking()?.clone().start(spec).await
    }

    /// The build that a stage of a check submits as SPEC, as the jobs that start from its result keep it: what the hub
    /// submits when that result is lost.
    pub async fn build_job(&self, spec: ExecSpec) -> Result<Arc<BuildJob>, Refusal> {
        self.taking()?.build_job(spec).await.map(Arc::new)
    }

    /// The open runner, when it still takes new jobs.
    fn taking(&self) -> Result<&Arc<Inner>, Refusal> {
        if self.stopping.get().is_some() {
            return Err(setup("the jobs service is stopping"));
        }
        self.inner()
    }

    /// Job ID's facts as recorded at its submit, with the machine it ran on (a runner's job: `runner/NAME`, its env
    /// stamp the runner's name); none for a job outside a git tree, a server, or an unknown job.
    pub async fn facts(&self, id: &str) -> villa::Result<Option<vordr::facts::Facts>> {
        match self.inner.get() {
            Some(i) => i.facts(id).await,
            None => Ok(None),
        }
    }

    /// Job ID's tree moved while it ran: the files that changed (maybe none known) and the facts it had at submit.
    pub async fn moved(&self, id: &str) -> Option<(Vec<String>, vordr::facts::Facts)> {
        let (i, id) = (self.inner.get()?.clone(), id.to_string());
        crate::clock::blocking(move |b| {
            let files = i.moved(b, &id)?;
            let text = eitri::fs::read(b, i.dir(&id).join(FACTS_MOVED)).ok()?;
            Some((files, serde_json::from_slice(&text).ok()?))
        })
        .await
        .ok()
        .flatten()
    }

    /// What job ID is (its command, folder, kind and image), as saved when it started; none when it is unknown.
    pub async fn meta(&self, id: &str) -> villa::Result<Option<unit::Meta>> {
        match self.inner.get() {
            Some(i) => i.meta(id).await,
            None => Ok(None),
        }
    }

    /// Whether job ID is in the queue, as the job store says: waiting to be placed, or on a runner.
    pub async fn is_queued(&self, id: &str) -> bool {
        let Some(i) = self.inner.get() else {
            return false;
        };
        i.queue
            .job(id)
            .await
            .ok()
            .flatten()
            .is_some_and(|j| j.phase.queued() || j.phase.runner().is_some())
    }

    /// How job ID ended, as `jobs/why` gives it: the typed reason, when, and the last lines of its log; none while it
    /// waits or runs, and for a job the store does not hold.
    pub async fn job_end(&self, id: &str) -> Option<runstav::methods::runners::JobEnd> {
        let j = self.inner.get()?.queue.job(id).await.ok()??;
        let end = j.phase.ended()?;
        // the log's last bytes, cut to the last lines that fit: the tail is the words the job left
        let lines = self
            .log_tail_async(id, 2 * crate::runners::job::phase::TAIL_BYTES as u64)
            .await;
        Some(runstav::methods::runners::JobEnd {
            reason: crate::runners::job::end_reason(end),
            at: end.at,
            log_tail: crate::runners::job::tail_of(&lines),
            cache: crate::runners::job::cache_hits(end),
        })
    }

    pub async fn get(&self, id: &str) -> villa::Result<Option<ExecRow>> {
        match self.inner.get() {
            Some(i) => i.row(id).await,
            None => Ok(None),
        }
    }

    /// Returns once the queue is back after a restart (at once on a hub that found no queued job to put back): a
    /// queued job's row is read after this, or it has no `waiting` yet.
    pub async fn restored(&self) {
        if let Some(i) = self.inner.get() {
            let mut rx = i.restored.subscribe();
            annall::done(rx.wait_for(|done| *done).await.map(|_| ()), "restored");
        }
    }

    /// Raises live job ID to priority 1; its row, or none when no queue holds it live (an ended job is not bumped).
    pub async fn bump(&self, id: &str) -> villa::Result<Option<ExecRow>> {
        let Some(i) = self.inner.get() else {
            return Ok(None);
        };
        if !i.queue.bump(id).await? {
            return Ok(None);
        }
        i.pump();
        i.row(id).await
    }

    /// The user moves job ID to TO (`machines/move`): the queue's answer ([`Queue::move_job`]), its tick run at once
    /// for a job that now waits elsewhere. A job no queue holds (ended, or a server) is refused, saying so.
    pub async fn move_job(&self, id: &str, to: Machine, by: &str) -> villa::Result<queue::Moved> {
        let i = self.opened()?;
        let moved = i.queue.move_job(id, to, by).await?;
        if moved == queue::Moved::Requeued {
            i.pump();
        }
        Ok(moved)
    }

    /// The user's, or an agent's, `jobs pause` of job ID (BY says who): a queued job is held, a running one is frozen
    /// ([`queue::Queue::pause`]). The job's phase after, in words; one that a runner must freeze still runs, and the answer
    /// says that its runner was asked. A job that can't be paused is refused, saying why.
    pub async fn pause_job(&self, id: &str, by: &str) -> villa::Result<String> {
        let i = self.opened()?;
        let phase = i.queue.pause(id, by, now() as u64).await?;
        i.pump();
        Ok(crate::runners::job::render::pause_answer(&phase))
    }

    /// `jobs resume` of paused job ID: queued again, or thawed. The job's phase after, in words.
    pub async fn resume_job(&self, id: &str) -> villa::Result<String> {
        let i = self.opened()?;
        let phase = i.queue.resume(id, now() as u64).await?;
        i.pump();
        Ok(crate::runners::job::render::phase(&phase))
    }

    /// `jobs priority`: the live jobs of JOB, or of the check tagged TAG, go to scheduler priority NUMBER. The ids that
    /// changed.
    pub async fn reprioritize(
        &self,
        job: Option<String>,
        tag: Option<String>,
        number: u8,
    ) -> villa::Result<Vec<String>> {
        let i = self.opened()?;
        let ids = i.queue.reprioritize(job, tag, number).await?;
        i.pump();
        Ok(ids)
    }

    /// The user's, or an agent's, `jobs start --force` of queued job ID (BY says who: the job's record and one WARN line
    /// name them): the queue passes the job's soft holds and its tick runs at once. A job that is not queued is refused.
    pub async fn force_job(&self, id: &str, by: &str) -> villa::Result<()> {
        let i = self.opened()?;
        i.queue.force_job(id, by).await?;
        i.pump();
        Ok(())
    }

    /// The user's Restart of running job ID on TO (the move card's): one on a runner goes back to the queue pinned
    /// to TO, its attempt there cancelled; one here has no attempt to requeue, so it is stopped and its request
    /// started again, pinned to TO, as a new job. The id of the job that now runs it.
    pub async fn restart_on(&self, id: &str, to: Machine, by: &str) -> villa::Result<String> {
        let i = self.opened()?.clone();
        let row = i
            .row(id)
            .await?
            .ok_or_else(|| villa::Error::invalid(format!("no job {id}")))?;
        if row.status != ExecStatus::Running {
            return Err(villa::Error::invalid(format!("job {id} no longer runs")));
        }
        if let Some(why) = i.queue.refusal(id, &to).await? {
            return Err(villa::Error::refused(why));
        }
        if row.machine.as_deref().is_some_and(|m| m != queue::LOCAL) {
            let outs = i.queue.restart_on(id, to, by, now() as u64).await?;
            let me = i.clone();
            crate::clock::blocking(move |b| me.outcomes(b, outs)).await?;
            i.pump();
            return Ok(id.to_owned());
        }
        let gone = || villa::Error::invalid(format!("job {id}: its start request is gone"));
        let place = i.queue.job(id).await?.ok_or_else(gone)?.place;
        let mut spec = i
            .queue
            .pending(id)
            .await?
            .ok_or_else(gone)?
            .into_spec(place);
        spec.place.machine = to;
        spec.place.by_user = true;
        // the new job's record notes the restart: who asked, when, and the job that ended (its attempt, here)
        spec.place.restarts.push(queue::RestartNote {
            by: by.to_string(),
            at: now() as u64,
            attempt: row.attempt.unwrap_or(1),
            from: queue::LOCAL.to_string(),
        });
        i.clone()
            .stop(id)
            .await
            .map_err(|e| villa::Error::refused(e.message))?;
        i.start(spec)
            .await
            .map_err(|e| villa::Error::refused(e.message))
    }

    /// The user moves session SESSION's next jobs to TO ([`Queue::prefer`]).
    pub async fn prefer(&self, session: &str, to: Machine) -> villa::Result<()> {
        self.opened()?.queue.prefer(session, to).await
    }

    /// The end of the jobs service's run: no new start, the jobs with a network ended, the tasks stopped, the job store
    /// flushed and closed. A second call does nothing.
    pub async fn prepare_stop(&self) {
        if self.stopping.set(()).is_err() {
            return;
        }
        self.end_networked().await;
        self.stop_tasks().await;
        let owner = self.inner.get().and_then(|i| saman::lock(&i.owner).take());
        if let Some(owner) = owner {
            let ended = crate::clock::blocking(move |b| drop(owner.end(b))).await;
            if let Err(e) = ended {
                tracing::warn!("the queue did not stop: {e}");
            }
        }
    }

    /// A graceful stop of the jobs service (channel review S9): end every running networked job `infra: proxy`,
    /// its container before its sidecar, and wait until each end is recorded.  Jobs without network are left as they
    /// are (the next start adopts them).
    pub async fn end_networked(&self) {
        let Some(i) = self.inner.get() else { return };
        let stops: Vec<NetStop> = saman::lock(&i.nets).drain().map(|(_, s)| s).collect();
        let mut acks = Vec::new();
        for s in stops {
            let (tx, rx) = tokio::sync::oneshot::channel();
            if s.send((net::HUB_STOPPED, tx)).is_ok() {
                acks.push(rx);
            }
        }
        for a in acks {
            annall::done(a.await, "mod");
        }
    }

    /// How job ID ended, as the event that announced it said; none while it runs (or when it is unknown).
    pub async fn done(&self, id: &str) -> villa::Result<Option<ExecDone>> {
        let Some(i) = self.inner.get() else {
            return Ok(None);
        };
        let (Some(m), Some(end)) = (i.meta(id).await?, i.end(id).await?) else {
            return Ok(None);
        };
        Ok(Some(ExecDone {
            id: id.to_string(),
            session: m.session,
            status: end.status,
            exit: end.exit,
            summary: end.summary,
        }))
    }

    /// Whether job ID did not run, or was stopped, because its tree does not compile, by the word of another stage of its
    /// check.
    pub async fn not_run(&self, id: &str) -> villa::Result<bool> {
        let Some(i) = self.inner.get() else {
            return Ok(false);
        };
        let job = i.queue.job(id).await?;
        Ok(job.is_some_and(|j| j.phase.ended().is_some_and(|e| e.not_run().is_some())))
    }

    /// Job ID's rows (`vordr::rows`) once it ended; none while it runs or when it is unknown.
    pub async fn rows(&self, id: &str) -> villa::Result<Option<Vec<vordr::rows::Row>>> {
        let Some(i) = self.inner.get() else {
            return Ok(None);
        };
        Ok(i.end(id).await?.map(|end| end.rows))
    }

    /// Whether job ID's result may count for a gate or a job's `needs`: the job is known and didn't run on a `shared`
    /// runner.
    pub async fn counts_for_gates(&self, id: &str) -> villa::Result<bool> {
        let Some(i) = self.inner.get() else {
            return Ok(false);
        };
        Ok(i.meta(id).await?.is_some() && !eitri::fs::present_async(&i.dir(id).join(SHARED)).await)
    }

    /// Whether the job's row says running but its process is gone and nothing of this hub is ending it (the supervisor's
    /// `dead-wait`): a job whose watch waits for its end or records it is not lost, its end and its wake follow.
    pub async fn process_gone(&self, id: &str) -> villa::Result<bool> {
        let Some(i) = self.inner.get() else {
            return Ok(false);
        };
        if saman::lock(&i.watching).contains(id)
            || saman::lock(&i.finishing).contains(id)
            || saman::lock(&i.unfinished).contains_key(id)
        {
            return Ok(false);
        }
        let Some(m) = i.meta(id).await? else {
            return Ok(true);
        };
        Ok(match (m.pid, m.start_time) {
            (Some(p), Some(t)) => {
                i.end(id).await?.is_none() && !unit::same_process_async(p, t).await
            }
            _ => false,
        })
    }

    /// Connection CONN of the hub's has closed: what it followed of the jobs ends ([`Queue::conn_closed`]).
    pub fn conn_closed(&self, conn: u64) {
        if let Some(q) = self.queue() {
            q.conn_closed(conn);
        }
    }

    /// A session's `exec/start` in WORKTREE is on its way until the answer drops.
    pub fn starting(&self, worktree: PathBuf) -> Starting<'_> {
        saman::lock(&self.starting).push(worktree.clone());
        Starting {
            runner: self,
            worktree,
        }
    }

    /// The caller takes every job's end from the events and says when it has ([`Runner::settled`]): from now on a job
    /// that ended is busy in its tree until then, also after a restart. Said before [`Runner::open`], no end is missed.
    pub fn settling(&self) {
        self.owes_ends.store(true, Ordering::SeqCst);
        if let Some(q) = self.queue() {
            q.owe_ends();
        }
    }

    /// The end of job ID was taken (its evidence recorded, or it is no one's).
    pub async fn settled(&self, id: &str) -> villa::Result<()> {
        match self.inner.get() {
            Some(i) => i.queue.end_taken(id).await,
            None => Ok(()),
        }
    }

    /// The ends that the reader of the ends has not taken yet, for one that may have missed some. One that is not recorded
    /// yet is not given: its record tells it.
    pub async fn owed_ends(&self) -> villa::Result<Vec<ExecDone>> {
        let Some(i) = self.inner.get() else {
            return Ok(vec![]);
        };
        i.finish_left();
        let mut owed = vec![];
        for id in i.queue.owed_ends().await? {
            if let Some(done) = self.done(&id).await? {
                owed.push(done);
            } else if i.queue.job(&id).await?.is_none() {
                // the job's record is gone: there is nothing left to take
                i.queue.end_taken(&id).await?;
            }
        }
        Ok(owed)
    }

    /// [`Runner::busy_in`] of the tree TOP names, by its true name (read off the hub's workers): a job's folder is
    /// recorded by its true name, and a tree may be named through a link (macOS's `/var` is `/private/var`).
    pub async fn busy_in_tree(&self, top: &Path) -> bool {
        let t = top.to_path_buf();
        let real = crate::clock::blocking(move |b| eitri::fs::canonicalize(b, &t).unwrap_or(t))
            .await
            .unwrap_or_else(|_| top.to_path_buf());
        let busy = self.busy_in(&real).await;
        #[cfg(feature = "test-hooks")]
        if busy {
            self.gate_waited.notify_one();
        }
        busy
    }

    /// test-hooks (the hub's `__test_runner_line`): TEXT written as a line by a thread that the in-process local runner's
    /// `serve` started, and awaited; false when no `serve` runs on a double of the OS.
    #[cfg(all(feature = "test-hooks", feature = "test-support"))]
    pub async fn line_from_local_runner(&self, text: &str) -> bool {
        match self.inner.get() {
            Some(inner) => inner.hooks.doubles.runner_probe.line(text).await,
            None => false,
        }
    }

    /// See above: a build with no double of the OS runs no `serve` in the hub's process.
    #[cfg(all(feature = "test-hooks", not(feature = "test-support")))]
    pub async fn line_from_local_runner(&self, _text: &str) -> bool {
        false
    }

    /// test-hooks (the hub's `__test_runner_rest`): returns when the loop of the in-process local runner's `serve` rests
    /// (`sleipnir::serve::RestAsk`); false when no `serve` runs on a double of the OS.
    #[cfg(all(feature = "test-hooks", feature = "test-support"))]
    pub async fn local_runner_rests(&self) -> bool {
        match self.inner.get() {
            Some(inner) => inner.hooks.doubles.runner_probe.rest().await,
            None => false,
        }
    }

    /// See above: a build with no double of the OS runs no `serve` in the hub's process.
    #[cfg(all(feature = "test-hooks", not(feature = "test-support")))]
    pub async fn local_runner_rests(&self) -> bool {
        false
    }

    /// test-hooks (the hub's `__test_hold_fsync`): the disks of the job store; none while the queue is closed.
    #[cfg(feature = "test-hooks")]
    pub fn disks(&self) -> Option<urdr::disk::Disks> {
        Some(self.inner.get()?.hooks.disks.clone())
    }

    /// test-hooks: returns once a merge gate has found a run in a tree with no result yet (at once if one already
    /// has): a start held here answers only after the gates wait for it, as a slow machine's does, whatever the load.
    #[cfg(feature = "test-hooks")]
    pub async fn held_start(&self) {
        self.gate_waited.notified().await;
    }

    /// The rows of `status.degraded` for the ends that are not recorded yet: a merge may wait for them.
    pub fn ends_degraded(&self) -> Vec<runstav::methods::hub::Degraded> {
        let Some(i) = self.inner.get() else {
            return vec![];
        };
        let row = |(id, end): (&String, &Unfinished)| runstav::methods::hub::Degraded {
            part: "runners".into(),
            kind: "job-end".into(),
            why: format!(
                "job {id} ended, but its end is not recorded yet, so what waits for its result goes on waiting; the hub \
                 tries again: {}",
                end.why
            ),
        };
        saman::lock(&i.unfinished).iter().map(row).collect()
    }

    /// The live jobs and the ends that nobody has taken, in one look at the store; none before the runners open.
    async fn open_work(&self) -> Result<Option<crate::runners::job::owed::OpenWork>, Error> {
        let Some(i) = self.open_inner()? else {
            return Ok(None);
        };
        // someone waits for this tree: an end that met a failed read is recorded now
        i.finish_left();
        Ok(Some(i.queue.open_work().await.map_err(wire_of)?))
    }

    /// Whether a run in TOP (or a folder inside it) has no result yet: a session's `exec/start` there on its way, a
    /// job there queued or running, or one that ended whose end the reader of the ends has not taken yet.  TOP is a
    /// true name (no link on the way), as the jobs' folders are recorded: [`Runner::busy_in_tree`] finds it.
    ///
    /// A run only goes forward: on its way, then live, then owed. The store answers for the last two in one look
    /// ([`crate::runners::job::owed::OpenWork`]), and the first is read before it, so a run that moves on is still found.
    pub async fn busy_in(&self, top: &Path) -> bool {
        saman::lock(&self.starting)
            .iter()
            .any(|w| w.starts_with(top))
            || match self.open_work().await {
                Ok(work) => work.is_some_and(|w| w.is_in(top)),
                // jobs that cannot be read cannot be shown to be absent: the tree counts as busy
                Err(e) => {
                    tracing::warn!(
                        "exec: the tree {} counts as busy: {}",
                        top.display(),
                        e.message
                    );
                    true
                }
            }
    }

    /// The jobs, newest first; SESSION only that session's, RUNNING only those that run. Before the runners ever opened
    /// nothing runs, so the list is empty and true; when the runners are down ([`Runner::down`]) or the job store
    /// cannot be read it is an error, never an empty list that says "no jobs".
    pub async fn list(&self, session: Option<&str>, running: bool) -> Result<Vec<ExecRow>, Error> {
        match self.open_inner()? {
            Some(i) => i.list(session, running).await,
            None => Ok(vec![]),
        }
    }

    /// One page of [`Runner::list`], in its order: `exec/list`.
    pub async fn list_page(
        &self,
        session: Option<&str>,
        running: bool,
        page: &runstav::page::Page,
        scope: &str,
    ) -> Result<(Vec<ExecRow>, runstav::page::PageInfo), Error> {
        match self.open_inner()? {
            Some(i) => i.list_page(session, running, page, scope).await,
            None => runstav::page::page_vec(vec![], page, scope, |j: &ExecRow| j.id.clone()),
        }
    }

    /// The ended jobs that a session started ([`crate::runners::job::Store::ended_sessions`]), with no row built.
    pub async fn ended_sessions(
        &self,
        after: Option<&str>,
        limit: usize,
    ) -> Result<crate::runners::job::store::EndedPage, Error> {
        let Some(i) = self.open_inner()? else {
            return Ok((vec![], false));
        };
        i.queue
            .ended_sessions(after.map(str::to_owned), limit)
            .await
            .map_err(unread)
    }

    /// Every job's id, or the ids of SESSION's jobs ([`crate::runners::job::Store::job_ids`]), with no row built.
    pub async fn job_ids(&self, session: Option<Option<String>>) -> Result<Vec<String>, Error> {
        let Some(i) = self.open_inner()? else {
            return Ok(vec![]);
        };
        i.queue.job_ids(session).await.map_err(unread)
    }

    /// The open runner, none before the runners ever opened; an error when they are down.
    fn open_inner(&self) -> Result<Option<&Arc<Inner>>, Error> {
        if let Some(why) = self.down() {
            return Err(error(
                ErrorCode::Internal,
                format!("the jobs are down: {why}"),
            ));
        }
        Ok(self.inner.get())
    }

    /// End a running job (its group gets SIGTERM, then SIGKILL) and answer its row once it ended.
    pub async fn stop(&self, id: &str) -> Result<ExecRow, Error> {
        if let Some(why) = self.down() {
            return Err(error(
                ErrorCode::Internal,
                format!("the jobs are down: {why}"),
            ));
        }
        self.inner
            .get()
            .ok_or_else(|| no_job(id))?
            .clone()
            .stop(id)
            .await
    }

    /// The memory peaks a runner measured for job ID (biggest first); none for a job that ran here or was not
    /// sampled.
    pub fn peaks(&self, b: &saman::Blocking, id: &str) -> Vec<runstav::methods::runners::PeakLine> {
        match self.inner.get() {
            Some(i) => Self::peaks_in(b, i, id),
            None => vec![],
        }
    }

    /// [`Runner::peaks`] of every job of IDS, in order, for a task: the files are read on one blocking thread.
    pub async fn peaks_of(&self, ids: Vec<String>) -> Vec<runstav::methods::runners::PeakLine> {
        let Some(i) = self.inner.get().cloned() else {
            return vec![];
        };
        crate::clock::blocking(move |b| {
            ids.iter()
                .flat_map(|id| Self::peaks_in(b, &i, id))
                .collect()
        })
        .await
        .unwrap_or_default()
    }

    /// The memory peaks of job ID in the runner I ([`Runner::peaks`]).
    fn peaks_in(
        b: &saman::Blocking,
        i: &Inner,
        id: &str,
    ) -> Vec<runstav::methods::runners::PeakLine> {
        #[derive(serde::Deserialize)]
        struct One {
            comm: String,
            unit: String,
            peak_mib: u64,
        }
        let Ok(text) = eitri::fs::read_to_string(b, i.dir(id).join(PEAKS)) else {
            return vec![];
        };
        serde_json::from_str::<Vec<One>>(&text)
            .unwrap_or_default()
            .into_iter()
            .map(|p| runstav::methods::runners::PeakLine {
                job: id.to_string(),
                comm: p.comm,
                unit: p.unit,
                peak_mib: p.peak_mib,
            })
            .collect()
    }

    /// N lines of the job's log from line FROM (0-based), read up to the last of them only; bytes that are not UTF-8
    /// are replaced.
    pub fn log_slice(&self, b: &saman::Blocking, id: &str, from: usize, n: usize) -> Vec<String> {
        match self.inner.get() {
            Some(i) => slice_of(b, &i.dir(id).join("log"), from, n),
            None => vec![],
        }
    }

    /// [`Runner::log_slice`] for async code: the file is read on the `FS` class.
    pub async fn log_slice_async(&self, id: &str, from: usize, n: usize) -> Vec<String> {
        let Some(i) = self.inner.get() else {
            return vec![];
        };
        let path = i.dir(id).join("log");
        saman::blocking::FS
            .run("leidangr-log-slice", move |b| slice_of(b, &path, from, n))
            .await
            .unwrap_or_default()
    }

    /// At most MAX bytes of the job's log from byte AT, with the time of each line start ([`logbytes::read`]).
    pub fn log_bytes(
        &self,
        b: &saman::Blocking,
        id: &str,
        at: u64,
        max: u64,
    ) -> logbytes::LogBytes {
        match self.inner.get() {
            Some(i) => logbytes::read(b, &i.dir(id).join("log"), at, max),
            None => logbytes::LogBytes {
                at,
                next_at: at,
                ..logbytes::LogBytes::default()
            },
        }
    }

    /// [`Runner::log_bytes`] for a task: the log is read on a blocking thread.
    pub async fn log_bytes_async(&self, id: &str, at: u64, max: u64) -> logbytes::LogBytes {
        let empty = logbytes::LogBytes {
            at,
            next_at: at,
            ..logbytes::LogBytes::default()
        };
        let Some(i) = self.inner.get() else {
            return empty;
        };
        let log = i.dir(id).join("log");
        crate::clock::blocking(move |b| logbytes::read(b, &log, at, max))
            .await
            .unwrap_or(empty)
    }

    /// Connection CONN follows job ID's log from byte AT: its bytes so far, then each chunk as it is written, then the
    /// end ([`feed::LogFeed`]). A job that ended gets the rest and the end at once. The job must exist.
    pub async fn follow_log(
        &self,
        conn: u64,
        id: &str,
        at: u64,
        sink: feed::Sink,
    ) -> Result<feed::Subscribed, Error> {
        let row = self.get(id).await.map_err(wire_of)?;
        let (Some(i), Some(row)) = (self.inner.get(), row) else {
            return Err(no_job(id));
        };
        let path = i.dir(id).join("log");
        let ended = |s: ExecStatus| !matches!(s, ExecStatus::Queued | ExecStatus::Running);
        let status = ended(row.status).then_some(row.status);
        // the feed reads the log's bytes: on a blocking thread
        let (q, job, p) = (i.queue.clone(), id.to_string(), path.clone());
        let subscribed = crate::clock::blocking(move |b| {
            q.feed()
                .subscribe(b, feed::Follow::new(b, conn, &job, &p, at), status, sink)
        })
        .await
        .and_then(|r| r)
        .map_err(|e| error(ErrorCode::Internal, e.message()))?;
        // a running job's process writes its log itself: the OS tells the feed when it grew (the watch's first tell
        // reads the log, so it starts on a blocking thread too)
        if status.is_none()
            && let Some(watch) = i.hooks.log_watch.clone()
            && !saman::lock(&i.log_watches).contains_key(id)
        {
            let (tell, p) = (log_tell(i.queue.clone(), id, path.clone()), path.clone());
            let guard = crate::clock::blocking(move |b| watch(b, &p, tell))
                .await
                .ok()
                .flatten();
            if let Some(guard) = guard {
                // a second follow that won the race keeps its watch; this one ends here
                saman::lock(&i.log_watches)
                    .entry(id.to_string())
                    .or_insert(guard);
            }
        }
        // the job may have ended between the row and the registration: its end was told to no one then
        if status.is_none()
            && let Some(now) = self.get(id).await.map_err(wire_of)?
            && ended(now.status)
        {
            saman::lock(&i.log_watches).remove(id);
            let len = tokio::fs::metadata(&path).await.map_or(0, |m| m.len());
            let (q, job, st) = (i.queue.clone(), id.to_string(), now.status);
            annall::done(
                crate::clock::blocking(move |b| q.feed().ended(b, &job, &path, len, st)).await,
                "the log's followers",
            );
        }
        Ok(subscribed)
    }

    /// The end of the job's log, at most BYTES of it, as lines (the first may be cut); read from the file's end, a
    /// character cut at the start dropped and bytes that are not UTF-8 replaced.
    pub fn log_tail(&self, b2: &saman::Blocking, id: &str, bytes: u64) -> Vec<String> {
        let Some(i) = self.inner.get() else {
            return vec![];
        };
        log_lines(&tail_bytes(b2, &i.dir(id).join("log"), bytes))
    }

    /// [`Runner::log_tail`] for async code: the file is read on the `FS` class.
    pub async fn log_tail_async(&self, id: &str, bytes: u64) -> Vec<String> {
        let Some(i) = self.inner.get() else {
            return vec![];
        };
        let path = i.dir(id).join("log");
        saman::blocking::FS
            .run("leidangr-log-tail", move |b| {
                log_lines(&tail_bytes(b, &path, bytes))
            })
            .await
            .unwrap_or_default()
    }
}

/// N lines of the log at PATH from line FROM (0-based), read up to the last of them only; bytes that are not UTF-8 are
/// replaced. No lines when the file does not open.
pub(crate) fn slice_of(b: &saman::Blocking, path: &Path, from: usize, n: usize) -> Vec<String> {
    use std::io::BufRead;
    let Ok(f) = eitri::fs::open(b, path) else {
        return vec![];
    };
    std::io::BufReader::new(f)
        .split(b'\n')
        .skip(from)
        .take(n)
        .map_while(Result::ok)
        .map(|l| String::from_utf8_lossy(l.strip_suffix(b"\r").unwrap_or(&l)).into_owned())
        .collect()
}

/// The lines of BUF, the end of a log: a character the cut began inside is dropped, bytes that are not UTF-8 replaced.
fn log_lines(buf: &[u8]) -> Vec<String> {
    // the rest of a character the cut began inside (continuation bytes, at most 3)
    let skip = buf
        .iter()
        .take(3)
        .take_while(|b| (0x80..0xc0).contains(*b))
        .count();
    String::from_utf8_lossy(&buf[skip..])
        .lines()
        .map(String::from)
        .collect()
}

/// What a watch of job ID's log at LOG calls when the file may have grown: the feed hears the log's new end. The
/// watch's thread gives its token: the feed reads the new bytes.
fn log_tell(queue: Arc<Queue>, id: &str, log: PathBuf) -> LogTell {
    let job = id.to_string();
    Box::new(move |b| {
        let len = eitri::fs::metadata(b, &log).map_or(0, |m| m.len());
        queue
            .feed()
            .wrote(b, &job, 1, &log, len, crate::runners::link::wall_ms());
    })
}

/// Wait until the process PID that started at START_TIME is gone: on Linux for the pidfd's event (no polling), else (or
/// where a pidfd cannot be had) by looking every 100 ms. The agent workbench waits for an agent process the same way.
pub async fn wait_gone(pid: i32, start_time: u64) {
    #[cfg(target_os = "linux")]
    if let Some(fd) = rustix::process::Pid::from_raw(pid)
        .and_then(|p| rustix::process::pidfd_open(p, rustix::process::PidfdFlags::empty()).ok())
    {
        // checked once the descriptor is held, so a reused pid is never waited on
        if !unit::runs_async(pid, start_time).await {
            return;
        }
        // SAFETY: `fd` is an open pidfd that the `AsyncFd` now owns for as long as it lives.
        let registered = unsafe {
            tokio::io::unix::AsyncFd::register_with_interest(fd, tokio::io::Interest::READABLE)
        };
        if let Ok(a) = registered {
            annall::done(a.readable().await, "mod");
            return;
        }
    }
    looked_gone(pid, start_time).await;
}

/// [`wait_gone`] with no pidfd to wait on (not Linux, or the kernel gave none): another process's end raises no event here.
/// A zombie is gone, as its pidfd says it is: its parent may never wait for it.
async fn looked_gone(pid: i32, start_time: u64) {
    let mut look = stund::Schedule::every(
        "a process's end, where no pidfd can be had",
        Duration::from_millis(100),
    );
    while unit::runs_async(pid, start_time).await {
        look.next().await;
    }
}

/// A job run with the user's rights in ENV: a user's job and (in the conformance lane) a session's.
fn plain_spec(spec: &ExecSpec, env: Vec<(OsString, OsString)>) -> draugr::Spec {
    draugr::Spec {
        program: PathBuf::from(&spec.argv[0]),
        args: spec.argv[1..].iter().map(OsString::from).collect(),
        env,
        cwd: Some(spec.cwd.clone()),
        stdin_null: true,
        pass_fds: vec![],
        new_session: false,
    }
}

/// The base environment of a session's job run unsandboxed (the conformance lane): a short list of the hub's.
fn agent_plain_env(shell: &crate::shell_env::ShellEnv) -> Vec<(OsString, OsString)> {
    shell.build(
        &[
            "PATH",
            stig::HOME_VAR,
            "USER",
            "LOGNAME",
            "LANG",
            "TERM",
            "TMPDIR",
            "SHELL",
        ],
        &["LC_", "CARGO", "RUST", "MISE_"],
        &[],
    )
}

/// The base environment of a user's job: SOURCE (the hub's environment with the login shell's overlay, as the editor's
/// jobs had the user manager's or the editor's whole environment), less every name that looks like a key
/// (`refused_env_name`) and every provider's key variable (KEY_ENVS).
fn user_env(source: Vec<(OsString, OsString)>, key_envs: &[String]) -> Vec<(OsString, OsString)> {
    source
        .into_iter()
        .filter(|(k, _)| {
            k.to_str().is_some_and(|k| {
                !runstav::methods::hub::refused_env_name(k) && !key_envs.iter().any(|e| e == k)
            })
        })
        .collect()
}

/// Tests and `test-hooks` builds with `DRGNX_TEST_PLAIN_JOBS` set: the conformance container has no sandbox helper;
/// unit tests ask for it in their `Hooks`.
fn unsandboxed_for_tests(_hooks: &Hooks) -> bool {
    #[cfg(any(test, feature = "test-support"))]
    if _hooks.doubles.plain_sessions {
        return true;
    }
    cfg!(any(test, feature = "test-hooks", feature = "test-support"))
        && stig::var_os("DRGNX_TEST_PLAIN_JOBS").is_some()
}

/// The rows of the whole log at PATH (`vordr::rows`), read a line at a time; none when it cannot be read.
fn rows_of(b: &saman::Blocking, path: &Path) -> Vec<vordr::rows::Row> {
    use std::io::BufRead;
    let Ok(f) = eitri::fs::open(b, path) else {
        return Vec::new();
    };
    let mut r = std::io::BufReader::new(f);
    let mut reader = vordr::rows::Reader::new();
    let mut buf = Vec::new();
    while matches!(r.read_until(b'\n', &mut buf), Ok(n) if n > 0) {
        let line = String::from_utf8_lossy(&buf);
        reader.line(line.trim_end_matches(['\n', '\r']));
        buf.clear();
    }
    reader.finish()
}

/// The last megabyte of a log, as text.
fn tail_of(b: &saman::Blocking, path: &Path) -> String {
    String::from_utf8_lossy(&tail_bytes(b, path, 1 << 20)).into_owned()
}

/// The last MAX bytes of the file at PATH (seeking from its end; nothing when it cannot be read).
fn tail_bytes(b: &saman::Blocking, path: &Path, max: u64) -> Vec<u8> {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = eitri::fs::open(b, path) else {
        return Vec::new();
    };
    let len = f.metadata().map_or(0, |m| m.len());
    let mut buf = Vec::new();
    if f.seek(SeekFrom::Start(len.saturating_sub(max))).is_err()
        || f.take(max).read_to_end(&mut buf).is_err()
    {
        return Vec::new();
    }
    buf
}

/// A method's error: CODE and MESSAGE (the handlers in `ratatoskr::exec` answer with it too).
pub fn error(code: ErrorCode, message: impl ToString) -> Error {
    Error::new(code, message.to_string())
}

/// The request's `machine`: `auto` (the default), `local`, or a runner the queue knows; any other name is refused.
pub async fn machine(p: &Ask, q: &Queue) -> Result<Machine, Error> {
    let m = Machine::parse(p.machine.as_deref());
    if let Machine::Runner(n) = &m
        && !q
            .has_runner(n)
            .await
            .map_err(|e| error(ErrorCode::Internal, e.message()))?
    {
        return Err(error(
            ErrorCode::InvalidParams,
            format!("machine {n}: no runner {n} (`drgnx runner list` shows them)"),
        ));
    }
    Ok(m)
}

/// The lane `exec/start` asks for (`lane`, `whole_machine`): a timing run is an island run unless it asks for the whole
/// machine, which needs the timing lane and a named machine (design §5.6).
pub fn lane_of(p: &Ask) -> Result<forseti::Lane, Error> {
    use runstav::methods::exec::JobLane;
    let timing = p.lane == Some(JobLane::Timing);
    if !p.whole_machine {
        return Ok(if timing {
            forseti::Lane::Timing { pinned: Some(0) }
        } else {
            forseti::Lane::Work
        });
    }
    if !timing {
        return Err(crate::agents::session::invalid(
            "whole_machine",
            "a whole-machine run is a timing run: lane \"timing\"",
        ));
    }
    if matches!(Machine::parse(p.machine.as_deref()), Machine::Auto) {
        return Err(crate::agents::session::invalid(
            "whole_machine",
            "a whole-machine run names its machine (`machine`)",
        ));
    }
    Ok(forseti::Lane::Timing { pinned: None })
}

/// The hosts a container job's network grant reaches (its cell over the caps' `agents.net-hosts`): what its
/// proxy allows here, and what a runner's proxy gets for it. None without a grant.
pub fn net_hosts_of(c: Option<&ContainerJob>) -> Vec<String> {
    c.and_then(|c| {
        c.net
            .map(|n| crate::sandbox::allowed_hosts(n, &c.caps.net_hosts))
    })
    .unwrap_or_default()
}

/// The first of HOSTS (`host:port`) whose name PINS pins (names compared as hosts are: case and a trailing dot aside).
pub fn pinned_host(hosts: &[String], pins: &[(String, std::net::IpAddr)]) -> Option<String> {
    let norm = |n: &str| n.trim_end_matches('.').to_ascii_lowercase();
    hosts
        .iter()
        .find(|h| {
            let name = h.rsplit_once(':').map_or(h.as_str(), |(n, _)| n);
            pins.iter().any(|(p, _)| norm(p) == norm(name))
        })
        .cloned()
}

/// ARGV as a run on this machine takes it: [`queue::ROWS`] becomes the selector of every row of SUITE (a job here
/// runs once, whole). A suite with no dialect, or a name its dialect refuses, leaves ARGV as it is.
pub fn local_argv(argv: &[String], suite: Option<&queue::Suite>) -> Vec<String> {
    let Some(s) = suite else {
        return argv.to_vec();
    };
    s.expand(argv, &s.listed)
        .map_or_else(|_| argv.to_vec(), |(argv, _)| argv)
}

/// The time box a request asks for: its `timebox_s`, else an hour (a job that asked for none ignores it).
pub fn requested_timebox(p: &Ask) -> Duration {
    Duration::from_secs(p.timebox_s.unwrap_or(3600))
}

/// What the user's request adds to its job.  An agent's request that sets any of it is refused (its job's limits are
/// the hub's); a container job takes no environment and no memory cap of its own (the image's caps apply); macOS has
/// no memory cap for a job.
/// The progress guard's limits for a local job SPEC, or none when it has no guard: a job with a time box that names
/// its limits, runs a container or runs a test suite (the editor's servers and the user's own commands are never
/// judged by their output). Its wall is its time box, which ends it first as `timed out`.
pub fn guard_of(spec: &ExecSpec) -> Option<GuardLimits> {
    let t = spec.time_box()?;
    let named = spec.user.stall_s.is_some() || spec.user.silent_s.is_some();
    (named || spec.container.is_some() || spec.place.suite.is_some()).then(|| GuardLimits {
        stall_s: spec.user.stall_s.unwrap_or(pguard::STALL_S),
        silent_s: spec.user.silent_s.unwrap_or(pguard::SILENT_S),
        ..GuardLimits::defaults(t.as_secs().max(1))
    })
}

pub fn user_job(sid: &Option<String>, kind: CheckKind, p: &Ask) -> Result<UserJob, Error> {
    if sid.is_some()
        && let Some(field) = p.user_only_field()
    {
        return Err(error(
            ErrorCode::InvalidParams,
            format!("{field}: only the user sets this on a job"),
        ));
    }
    if kind == CheckKind::Container && (!p.env.is_empty() || p.memory_max.is_some()) {
        return Err(error(
            ErrorCode::InvalidParams,
            "a container job takes no env or memory_max: the image's caps apply",
        ));
    }
    if cfg!(target_os = "macos") && p.memory_max.is_some() {
        return Err(error(
            ErrorCode::InvalidParams,
            "memory_max: macOS has no memory cap for jobs",
        ));
    }
    Ok(UserJob {
        name: p.name.clone(),
        env: p.env.clone(),
        memory_max: p.memory_max.clone(),
        mem_mib: p.mem_mib,
        nice: p.nice,
        no_timebox: p.no_timebox,
        stall_s: p.stall_s,
        silent_s: p.silent_s,
    })
}

/// CWD (a true name) when it is WORKTREE or inside it, else a refusal that says so.
pub fn confined(b: &saman::Blocking, cwd: &Path, worktree: &Path) -> Result<PathBuf, Error> {
    let real = |p: &Path| {
        eitri::fs::canonicalize(b, p).map_err(|_| {
            error(
                ErrorCode::InvalidParams,
                format!("{} is not a folder", p.display()),
            )
        })
    };
    let (c, w) = (real(cwd)?, real(worktree)?);
    if c.starts_with(&w) {
        Ok(c)
    } else {
        Err(error(
            ErrorCode::NotAllowed,
            format!(
                "{} is outside your worktree {}: a job runs in your worktree or a folder inside it",
                cwd.display(),
                w.display()
            ),
        ))
    }
}

pub fn no_job(id: &str) -> Error {
    error(ErrorCode::InvalidParams, format!("no job {id}"))
}

/// The row of job ID, one the queue made and the user stopped before it started: it has no folder, argv or command.
fn stopped_row(id: &str) -> ExecRow {
    ExecRow {
        id: id.to_string(),
        session: None,
        task: None,
        kind: runstav::methods::exec::ExecKind::Container,
        argv: vec![],
        cwd: String::new(),
        image: None,
        name: None,
        status: ExecStatus::Stopped,
        started: now(),
        ended: Some(now()),
        timebox_s: None,
        unit: None,
        summary: None,
        machine: None,
        attempt: None,
        waiting: None,
        priority: None,
        worktree: None,
        tag: None,
        placed_why: None,
        end_reason: None,
        artifact: None,
        unreachable: None,
        tests: None,
        quiet_since: None,
        paused: None,
        cache: None,
    }
}

/// Job ID's row, when CALLER may see it: an agent only its own session's jobs (the user's hold the editor's argv, folders
/// and logs, and ids are easy to guess); the user and services every job.
pub async fn visible(r: &Runner, c: &stofn::caller::Caller, id: &str) -> Result<ExecRow, Error> {
    let row = (r.get(id).await.map_err(wire_of)?).ok_or_else(|| no_job(id))?;
    if matches!(c.class, runstav::registry::Class::Agent)
        && (c.sid.is_none() || row.session != c.sid)
    {
        return Err(error(
            ErrorCode::NotAllowed,
            format!("job {id} is not yours"),
        ));
    }
    Ok(row)
}

#[cfg(test)]
mod shape_tests;
#[cfg(test)]
mod tests;
