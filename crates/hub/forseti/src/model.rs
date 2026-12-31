//! The job model: jobs, machines, verdicts, wait reasons and the machine's limits.
//!
//! Times are `u64` seconds since the epoch, passed in; sizes are MiB unless a name says otherwise.

use std::cmp::Ordering;
use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Deserializer, Serialize};

/// A job's id, as its scheduler writes it.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct JobId(pub String);

impl fmt::Display for JobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A project's id: what a job belongs to, and what the user's per-project opt-ins, allow-lists, budgets, caches and
/// fairness name. The hub assigns it when the user registers the project (`jobs/project-add`), and a job's comes only
/// from the hub's project registry (by the clone its tree is in), never from a folder name or a pack. Empty: the job's
/// tree is no registered project.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ProjectId(pub String);

impl ProjectId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ProjectId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for ProjectId {
    fn from(s: &str) -> Self {
        ProjectId(s.to_string())
    }
}

/// A job's priority, 1 to 5. `Ord` puts P1 highest: `Priority::P1 > Priority::P5`, so `max` is the more urgent.
///
/// - 1: a job the user starts or bumps;
/// - 2: fail-fast probes and reruns of fresh reds;
/// - 3: work a blocked agent waits on;
/// - 4: a plan's or gate's bulk;
/// - 5: background work.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Priority {
    P1 = 1,
    P2,
    P3,
    P4,
    P5,
}

impl Priority {
    /// Every priority, highest first.
    pub const ALL: [Priority; 5] = [
        Priority::P1,
        Priority::P2,
        Priority::P3,
        Priority::P4,
        Priority::P5,
    ];

    /// The number, 1 (highest) to 5.
    pub fn number(self) -> u8 {
        self as u8
    }

    /// The priority numbered `n`, clamped into 1–5.
    pub fn from_number(n: u8) -> Priority {
        match n {
            0 | 1 => Priority::P1,
            2 => Priority::P2,
            3 => Priority::P3,
            4 => Priority::P4,
            _ => Priority::P5,
        }
    }
}

impl Ord for Priority {
    fn cmp(&self, other: &Self) -> Ordering {
        other.number().cmp(&self.number())
    }
}

impl PartialOrd for Priority {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Whose run a job is: an author's (an agent's or the user's tip, the default) or a gate's (a merge or push gate's).
/// Warm state and artifacts are kept apart by it: a gate never reads a build dir, cache or artifact an author run
/// wrote.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    #[default]
    Author,
    Gate,
}

impl Role {
    pub fn name(self) -> &'static str {
        match self {
            Role::Author => "author",
            Role::Gate => "gate",
        }
    }
}

/// Which lane a job runs in: ordinary work, or a timing run: on the runner's timing island (`pinned: Some(n)`, the n
/// CPUs its harness pins there, 0 when the harness picks), or the whole machine (`None`, design §5.6).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Lane {
    #[default]
    Work,
    Timing {
        pinned: Option<u8>,
    },
}

/// Heavy or light. A job is heavy only when it is marked so; [`JobSpec::heavy`] reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Weight {
    Heavy,
    Light,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    Build,
    Test,
    Check,
    Timing,
    Other,
    /// A health check's canary: the hub's own job, made only by the check, never a user's.
    Canary,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Build => "build",
            Kind::Test => "test",
            Kind::Check => "check",
            Kind::Timing => "timing",
            Kind::Other => "other",
            Kind::Canary => "canary",
        }
    }
}

/// An inclusive range a job declares: `[min, max]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Range<T> {
    pub min: T,
    pub max: T,
}

/// What a test job must show for its result to count: at least `min_ran` rows, at most `max_skipped` skips.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Expect {
    pub min_ran: Option<u32>,
    pub max_skipped: Option<u32>,
}

/// Job trust, computed at submit: `public` (a public project's job whose commit the public origin has), `private`, or
/// `private+keys` (any job that names keys).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum JobTrust {
    Public,
    Private,
    PrivateKeys,
}

/// Runner trust: `mine` gets everything, `my-cloud` private code and only its listed keys, `shared` public code only.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RunnerTrust {
    Mine,
    MyCloud,
    Shared,
}

/// What a machine is for: `dedicated` (a pure runner, nobody sits at it) or `shared` (a person works on it too). The
/// record's one fact about the machine's use; the limits and the reserves follow from it ([`Limits::for_role`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MachineRole {
    Dedicated,
    Shared,
}

/// The OS a job runs on, and a runner offers: container jobs are `linux`; a Mac runner's host jobs `macos`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Os {
    #[default]
    Linux,
    Macos,
}

/// The feature a Mac runner offers for the identity of its build tools (`mac-id:HEX`): the hub keys a Mac stage's pass
/// by it.
pub const MAC_ID: &str = "mac-id:";

/// What a job is and what it needs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JobSpec {
    /// The OS the job needs, matched before features (default `linux`).
    #[serde(default)]
    pub os: Os,
    pub name: String,
    pub kind: Kind,
    /// Heavy or light: what the send and accept modes and placement read ([`JobSpec::heavy`]).
    pub weight: Weight,
    pub suite: Option<String>,
    pub tree: PathBuf,
    pub cwd: PathBuf,
    pub command: Vec<String>,
    /// The rows a test job selects (an ERT regexp, a cargo filter).
    pub select: Option<String>,
    pub needs: Vec<JobId>,
    pub inputs_extra: Vec<PathBuf>,
    pub inputs_outside: Vec<PathBuf>,
    pub features: Vec<String>,
    pub cores: Range<u32>,
    pub mem_mib: Range<u64>,
    pub disk_gib: u32,
    pub timeout_s: u64,
    pub restartable: bool,
    pub writes_tree: bool,
    /// The user's words when an agent starts a job for the user.
    pub for_user: Option<String>,
    pub gate: Option<String>,
    pub expect: Expect,
    pub outputs: Vec<String>,
    /// Machine-local paths the job holds exclusively (build dirs, cargo targets).
    pub state: Vec<PathBuf>,
    /// The machine the job is pinned to, if any.
    pub on: Option<String>,
    pub lane: Lane,
    pub fresh: bool,
    pub stop_on_red: bool,
    pub project: ProjectId,
    /// An author's run or a gate's ([`Role`]).
    #[serde(default)]
    pub role: Role,
    pub trust: JobTrust,
    /// The names of the keys the job needs (never values).
    pub keys: Vec<String>,
    /// Pinned to the hub's own machine.
    pub local_only: bool,
    /// The paths the job writes back to the tree.
    pub writes: Vec<String>,
    /// What the hub derives for the job or its pack declares beyond the starter's request.
    #[serde(default)]
    pub derived: Derived,
    /// The artifacts the job uses: the queue makes each present (or waits for its build) before the job starts.
    /// A list of 300 KB that the job's spec and its pack share, and every job that reads the same list from the file.
    #[serde(default)]
    pub artifacts: std::sync::Arc<Vec<ArtifactUse>>,
}

/// A job's use of one artifact (`docs/develop/forseti.md`, "Artifact keys"; the index is `ratatoskr`'s `artifacts`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ArtifactUse {
    /// The pack's name for it.
    pub name: String,
    /// `image` or `command`.
    pub kind: String,
    /// `ro`, `seed`, `image`, `toolchain` or `cow`.
    pub use_: String,
    /// Where under the job's tree a `ro` or `cow` use is mounted (`/work/<at>`); none: the use's own place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    pub key: crate::artifact::ArtifactKey,
    /// Always none: the registry route is not built.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
    /// The spec of the artifact's own job, made when the index has none: its `role` is the consumer's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<Box<JobSpec>>,
}

/// The build whose results a job starts from (`outputs-from` of its stage): it reads the result `JOB/OUTPUT` of each output
/// that it declares, and no other result can take that place (docs/develop/forseti.md, "Results of builds").
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartFrom {
    pub job: String,
    /// The whole input key that the build ran on ([`Derived::result_key`]).
    pub key: String,
    /// The stage may compile (`may-build`), or it compiled in its last attempt and runs one time as a build. False: its
    /// runner stops it at the first unit that is not fresh.
    #[serde(default)]
    pub may_build: bool,
    /// The script of the stage's preset that stops its tool there (`fresh-only`): the runner gives it the command as its
    /// arguments. None: the preset has no such script, or the stage may compile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fresh_only: Option<String>,
}

/// A job's derived fields ([`JobSpec::derived`]): the hub fills them at submit, from the frozen tree and the pack.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Derived {
    /// `floor(log2(MiB))` of the frozen tree the job reads ([`tree_bucket`]): a history key class, so a tree ten times
    /// bigger keeps its own expected time and memory.
    pub tree_bucket: Option<u8>,
    /// The progress guard's stall and silent limits in seconds, when the starter or the pack names them (none: the
    /// defaults, `jord::linux::progress`).
    pub stall_s: Option<u64>,
    pub silent_s: Option<u64>,
    /// The CPU time the job may use, in CPU seconds: the hub sets it at each offer from the job's history on that
    /// runner ([`crate::history::cpu_limit_s`]); none: no limit but the pack's wall time box.
    #[serde(default)]
    pub cpu_s: Option<u64>,
    /// How many runs of the history `cpu_s` came from ([`crate::history::CpuLimit::runs`]), for a stop's words.
    #[serde(default)]
    pub cpu_runs: u32,
    /// The selector dialect that renders `select` (`dialect::Dialect::name`): part of a suite's history key, so two
    /// dialects' selections never share a history.
    #[serde(default)]
    pub dialect: Option<String>,
    /// The job gets a read-only git dir made outside its slot, mounted as the source's own `.git` (no `GIT_*` variable
    /// names it, so a git call in a temp folder never reaches it): `git describe` and the like work, and nothing it does can
    /// change the slot's history. The pack declares it (`git = "ro"`).
    #[serde(default)]
    pub git_ro: bool,
    /// A `host = true` stage: it runs on the machine, not in a container, in its own transient cgroup scope under the
    /// same ladder, guard and IO budget. It places only on a `mine` runner whose project has the `host` allow.
    #[serde(default)]
    pub host: bool,
    /// A container job (an image, by digest or an image artifact): it runs only on a machine with podman. Placement
    /// reads it; the hub sets it from the job's request.
    #[serde(default)]
    pub container: bool,
    /// The job was started past its soft holds (`jobs start --force`): the hub sets it at each offer, and the machine's
    /// admission passes its battery rule for it. The job's record names who forced it.
    #[serde(default)]
    pub forced: bool,
    /// The programs the job's image must have (its pack's and its stage's `tools`): the executor looks each up in the
    /// job's own image before its command starts, wherever the job runs ([`crate::toolcheck::argv`]).
    #[serde(default)]
    pub tools: Vec<String>,
    /// The job's `/tmp` is a folder of its job folder on disk (`tmp = "disk"`), not a tmpfs.
    #[serde(default)]
    pub tmp_disk: bool,
    /// How `peaks` names a process's unit: a regex over its joined argv (the preset's `unit-from-argv`); none: its
    /// first path argument.
    #[serde(default)]
    pub unit_from_argv: Option<String>,
    /// The reader of the job's test output (the stage's `progress`, `sleipnir::jobs::testrun::READERS`): its runner
    /// tells the hub how far the run is. None: no reader.
    #[serde(default)]
    pub progress: Option<String>,
    /// The job takes part in the machine's jobserver ([`crate::alloc`]): it gets its fifo and `MAKEFLAGS`, so its build
    /// parallelism follows the controller's token total while it runs. The pack declares it.
    #[serde(default)]
    pub jobserver: bool,
    /// The jobs of its check that wait for this one, transitively (a build before nextest and conformance): the
    /// jobserver's order of spare tokens ([`crate::alloc`]) puts the job on the critical path first.
    #[serde(default)]
    pub dependents: u32,
    /// The identity of the job's toolchain: its image's platform digest ([`crate::artifact::toolchain_identity`]). It
    /// is in the keys that name the toolchain, the env stamp and the slot family; none: the job names no toolchain.
    #[serde(default)]
    pub toolchain: Option<String>,
    /// The preset of the stage that the job runs (`plain` when the stage names none); none: the job is of no stage. With
    /// the toolchain it says what work the job does, for the first estimate of a key with no run ([`crate::history::work_of`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    /// The caches the job uses ([`crate::caches::CacheSpec`]).
    #[serde(default)]
    pub caches: Vec<crate::caches::CacheSpec>,
    /// The build-output folders the job's stage declares through its preset ([`crate::outputs::OutputDecl`]): a stage
    /// with none gets no build folder and mounts none.
    #[serde(default)]
    pub outputs: Vec<crate::outputs::OutputDecl>,
    /// `(path, git blob id)` of the lock files that `outputs` reuse by ([`crate::Reuse::Lock`]), from the tree the hub
    /// froze ([`crate::outputs::lock_blobs`]): the runner's admission and its launch key a result by these, so the two
    /// never ask for different folders (the manager's call, 2026-12-21).
    #[serde(default)]
    pub lock_blobs: Vec<(String, String)>,
    /// The preset's report, relative to the stage's folder (`junit.xml`, `target/nextest/ci/junit.xml`): the runner's
    /// parser reads it where the stage wrote it, and a report the stage did not write is its red.
    #[serde(default)]
    pub report: Option<String>,
    /// The stage leaves no result (`outputs-pool = false`): its outputs are folders of its own attempt. By default what a
    /// stage's declared outputs hold is kept as the result of its build ([`crate::results`]).
    #[serde(default)]
    pub unpooled: bool,
    /// The stage's `outputs-share`: stages with the same word build alike, so the result of one is a start for another
    /// (`build` and `nextest`; `clippy` writes other files and names another); a stage that names none is its own share. Empty: a job of no stage.
    #[serde(default)]
    pub outputs_share: String,
    /// The stage's `outputs-mode`: what it leaves of its outputs ([`crate::OutputsMode`]). `scratch`: no result.
    #[serde(default)]
    pub outputs_mode: crate::OutputsMode,
    /// The whole input key of the job's own outputs ([`crate::stage::StageId::whole_key`]): what a later job must name to
    /// start from them. Empty: no other job starts from them.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub result_key: String,
    /// The build that the job starts from; none: it starts from the closest result, or empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_from: Option<StartFrom>,
    /// An artifact job: what it builds. The runner builds it itself and commits the result ([`ArtifactBuild`]).
    #[serde(default)]
    pub build: Option<crate::artifact::ArtifactBuild>,
    /// The job came from a pack: its argv and `env` carry placeholders (`{src}`, `{art:NAME}`, `{jobs}` …) that the
    /// runner expands. A job without it runs its argv as written, so a literal `{x}` in it is never read as one.
    #[serde(default)]
    pub expand: bool,
    /// The job's own variables, placeholders unexpanded (a value that is exactly `{key:NAME}` is the key NAME).
    #[serde(default)]
    pub env: Vec<(String, String)>,
    /// The hosts (`host:port`) the job's pack entry declares (`hosts`): the only source of a pack job's `net_hosts`. A
    /// gate's are the base pack's. Empty: the job has no network.
    #[serde(default)]
    pub hosts: Vec<String>,
    /// A fetch's network lines: the plain substrings of its preset's `[fetch] net-errors` that a line of a failed
    /// step's output holds when the network failed it ([`crate::classify::fetch_network`]). Empty for every other job.
    #[serde(default)]
    pub net_errors: Vec<String>,
    /// A networked entry's identity: the full SHA-256 (64 hex digits) over its command or steps, `env`, toolchain and
    /// hosts, then `+PATH=BLOB` for each script that it runs, BLOB the git blob id of the content that this job gets. Empty
    /// for an entry with no hosts.
    #[serde(default)]
    pub net_hash: String,
    /// The same of the base commit: the base pack's entry of that name over the base's files; none when the base has none.
    /// A gate's entry is the base's, so only its scripts can differ.
    #[serde(default)]
    pub net_base: Option<String>,
    /// A fetch artifact's tree: the files it keeps (see [`FetchKeep`]); none for every other job.
    #[serde(default)]
    pub fetch: Option<FetchKeep>,
    /// The stage is traced (recorded keys): the facts it names and the tables of its preset. None: not traced.
    #[serde(default)]
    pub trace: Option<crate::recorded::TraceSpec>,
    /// The digest of the hub's frozen listing ([`crate::passkey::listing_digest`]) for a traced stage: the runner
    /// recomputes it from its slot and records only when the two are equal.
    #[serde(default)]
    pub listing_digest: Option<String>,
    /// A debug job: after the stage's command, the job's container runs this debug adapter on its stdio, joined to the
    /// hub. It runs only on the user's own runner that has the feature `debug-stream`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debug: Option<DebugSpec>,
}

/// What a debug job starts ([`Derived::debug`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DebugSpec {
    /// The adapter's command and arguments, as it speaks DAP on stdio.
    pub adapter: Vec<String>,
}

/// What a fetch artifact's tree holds: only these files of the tree under test, nothing else. Globs, as the pack's
/// `pins`, `tree` and `config` give them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FetchKeep {
    /// The files that fix what is fetched (a lock, a manifest): the branch's own.
    pub pins: Vec<String>,
    /// The paths the tool needs to exist and never reads: kept as empty files.
    pub tree: Vec<String>,
    /// The files that change how the tool behaves: a gate's come from the base commit.
    pub config: Vec<String>,
    /// The download list (`URL SHA256 NAME` per line) that the hub made from the frozen tree's lock files by the
    /// preset's `[fetch.list]`: the runner downloads it (the store first) before the fetch's `steps`, and reads no pin.
    /// None: the fetch reads the lists its pins name, or has only steps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list: Option<String>,
}

/// The history class of a tree of BYTES: `floor(log2(MiB))`, 0 below 2 MiB.
pub fn tree_bucket(bytes: u64) -> u8 {
    let mib = (bytes >> 20).max(1);
    (63 - mib.leading_zeros()) as u8
}

impl JobSpec {
    /// Whether the job is marked heavy.
    pub fn heavy(&self) -> bool {
        self.weight == Weight::Heavy
    }

    /// The digest (`sha256:…`) of the image that the job's own container runs in, as the job's key names it: its
    /// toolchain's. The hub sends this image and the runner starts no other, so a pass is of the image its key names.
    /// None: the job names no toolchain, its image is an image artifact (run by its image ID and label), or no container
    /// of its own runs it (a `host` stage, an image build).
    pub fn image_digest(&self) -> Option<&str> {
        let d = &self.derived;
        let no_container = d.host || d.build.as_ref().is_some_and(|b| b.kind == "image");
        let by_id = self
            .artifacts
            .iter()
            .any(|u| u.kind == "image" && matches!(u.use_.as_str(), "image" | "toolchain"));
        d.toolchain.as_deref().filter(|_| !no_container && !by_id)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum JobState {
    Queued,
    Running {
        machine: String,
        since: u64,
        grant: Grant,
    },
    Done(Verdict),
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Job {
    pub id: JobId,
    pub spec: JobSpec,
    /// The job's own priority, as the scheduler set it at submit.
    pub own: Priority,
    pub submitted: u64,
    pub state: JobState,
    pub attempt: u32,
    pub evicted_once: bool,
    pub disturbed: bool,
    /// A caller (an agent) is blocked on this job.
    pub blocked_caller: bool,
}

/// What a job gets at start: cores, its memory cap, and the memory admission counts for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grant {
    pub cores: u32,
    pub mem_cap_mib: u64,
    pub reserve_mib: u64,
}

/// A job's expected time, mean CPU (cores) and p95 peak memory, from history.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Expected {
    pub minutes: f64,
    pub cpu: f64,
    pub mem_p95_mib: Option<u64>,
    /// The p95 of the job's IO bandwidth over its runs, MiB/s (reads and writes together); none: not measured.
    #[serde(default)]
    pub io_p95_mbps: Option<f64>,
}

impl Expected {
    /// Whether history stands behind it: CPU and memory come from the same rows, so a known memory figure means a
    /// known CPU figure. An unknown job's CPU counts as its grant.
    pub fn known(&self) -> bool {
        self.mem_p95_mib.is_some()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunningJob {
    pub id: JobId,
    pub priority: Priority,
    pub started: u64,
    pub reserve_mib: u64,
    pub current_mib: u64,
    /// The cores of its grant: a job with no history counts these in the CPU budget.
    pub cores: u32,
    pub expected: Expected,
    pub restartable: bool,
    pub evicted_once: bool,
    pub long_build: bool,
}

/// One machine as its probe read it at `now`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MachineState {
    pub name: String,
    pub role: MachineRole,
    pub now: u64,
    pub boot_id: String,
    pub mem_total_mib: u64,
    pub mem_available_mib: u64,
    pub disk_free_gb: u64,
    pub disk_total_gb: u64,
    /// The running jobs' declared disk need they have not yet written, GB: admission counts it as taken
    /// ([`crate::disk::hold::disk_hold`]).
    #[serde(default)]
    pub disk_unused_gib: u64,
    /// What the work disk's adapter reads that admission acts on (Task 28).
    #[serde(default)]
    pub disk_health: crate::disk::DiskHealth,
    pub on_ac: bool,
    pub running: Vec<RunningJob>,
    pub features: Vec<String>,
    pub reachable: bool,
    /// The runner's timing island (its profile's `island`) and the timing job on it; none on a machine without one.
    #[serde(default)]
    pub island: Option<Island>,
}

/// A runner's timing island (design §5.6): CPUS of its own (a whole L3 group), and the timing job that holds it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Island {
    pub cpus: u32,
    pub busy: Option<JobId>,
}

/// How a job ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Verdict {
    Pass,
    Red,
    Crash,
    Timeout,
    Oom,
    /// The runner's controller killed it to save the machine (the machine's, never the job's fault): it runs again.
    Shed,
    /// The kernel's OOM killer ended it in a crowd's stop at the work slice, not at its own limit: the machine's
    /// contention, not the job's size. It runs again; its peak is no censored row.
    ContentionOom,
    Suspect(String),
    /// Not the job's fault: a named reason without the `infra: ` prefix (`runner lost`, `disk`, `oomd/killed`, …).
    Infra(String),
    Cancelled,
    Cached(JobId),
}

impl fmt::Display for Verdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Verdict::Pass => f.write_str("pass"),
            Verdict::Red => f.write_str("red"),
            Verdict::Crash => f.write_str("crash"),
            Verdict::Timeout => f.write_str("timeout"),
            Verdict::Oom => f.write_str("oom"),
            Verdict::Shed => f.write_str("shed"),
            Verdict::ContentionOom => f.write_str("contention-oom"),
            Verdict::Suspect(why) => write!(f, "suspect: {why}"),
            Verdict::Infra(why) => write!(f, "infra: {why}"),
            Verdict::Cancelled => f.write_str("cancelled"),
            Verdict::Cached(from) => write!(f, "cached ({from})"),
        }
    }
}

/// Why a job waits.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum WaitReason {
    Needs(JobId),
    Behind(Priority),
    NoRoom {
        need_mib: u64,
        free_mib: i64,
    },
    /// The machine has the memory free, but the job goes over the ceiling that the machine sets for all its jobs: they
    /// hold or still take USED_MIB, the job takes NEED_MIB, and the ceiling is CEILING_MIB.
    OverCeiling {
        need_mib: u64,
        used_mib: u64,
        ceiling_mib: u64,
    },
    HeadProtection(JobId),
    State {
        dir: PathBuf,
        holder: JobId,
    },
    IslandBusy,
    /// A timing run pinned to an island, on a machine without one: it never takes the whole machine unasked.
    NoIsland,
    DrainWaits,
    DesktopUnreachable {
        since: u64,
    },
    SpillIn {
        minutes: u32,
    },
    /// The disk has no more than its stop floor free: nothing starts on it until free space rises (a pass that frees
    /// space is no reason to hold a job above the floor).
    DiskFloorStop {
        free_mib: u64,
        stop_mib: u64,
    },
    /// The job's disk need, with the need of the jobs admitted before it that have not written yet (`reserved_mib`),
    /// does not fit above the stop floor.
    DiskNeed {
        free_mib: u64,
        need_mib: u64,
        reserved_mib: u64,
        stop_mib: u64,
    },
    OnBattery,
    Pressure {
        #[serde(deserialize_with = "pressure_name")]
        what: PressureName,
        value: f64,
        limit: f64,
    },
    /// The machine's controller holds: its signal WHAT's pressure is VALUE %, over the TARGET % of the machine's MODE
    /// (the allocator design, 5.6: `jobs why` names the signal, its value and the target of the mode).
    Over {
        #[serde(deserialize_with = "pressure_name")]
        what: PressureName,
        value: f64,
        target: f64,
        mode: crate::ceiling::Mode,
    },
    Gap {
        secs: u64,
    },
    Threads,
    /// Its runner's admission has no place to answer this offer now (its queue of offers is full): held off that runner
    /// until it finishes an attempt, answers another offer, says a newer room or reads more free CPU. The refusal took no
    /// admission, so it is no attempt.
    Busy,
    /// The job's least memory, NEED_MIB, is more than the machine's one ceiling for a job, CEILING_MIB
    /// ([`crate::ceiling::machine`]): it never fits there, whatever is free (R-G 2 part 2). A refusal, not a wait.
    BelowFloor {
        #[serde(default)]
        need_mib: u64,
        #[serde(default)]
        ceiling_mib: u64,
    },
    /// The job fits the runner's last state, but the runner has not asked for a job: it takes none while it settles
    /// after a start or answers an offer. The hub never words this wait as a lack of memory.
    NoPull,
    /// The runner keeps room for a waiting job of priority PRIO (its number, 1 for urgent): it slowed or froze lower jobs
    /// for it, and holds every other start until the room ends (the priority-room design).
    PriorityRoom {
        #[serde(default)]
        prio: u8,
    },
    /// The job named is paused there because memory was short: it goes on before a job of an equal or a lower priority
    /// starts.
    PausedFirst(JobId),
    /// The trust table forbids every runner that could take it; the text says why.
    Trust(String),
    /// Fixed to the machine named, which can't take it now: a pin (`on`, or local only), not that machine's own limit.
    Pinned(String),
    NeedsLogin,
    NeedsKeys,
    CloudCap(String),
    Benched,
    /// Its runner speaks another runner protocol than the hub: it gets no job until `runner upgrade`.
    OldProtocol,
    /// Its runner's bundle has not passed a health check yet (added, or upgraded): its canary runs first.
    Unproven,
    /// The project's send mode or the runner's accept mode keeps it off.
    Mode,
    /// The machine takes light jobs only now (its light-only mode, until its window opens): a heavy job waits.
    LightOnly,
    /// The user paused the runner (`runner pause NAME`; for this machine also `runner switch --jobs off`): no job runs or
    /// is made there until they resume it. A record of an older hub names it `JobsOff`.
    #[serde(alias = "JobsOff")]
    PausedByUser,
    /// Its runner's health checks got no answer several times in a row (a slow probe, a late tool, no reading), so its
    /// health is not known: WHY, in the words of the last check. Not a failure and not a bench; the next check that
    /// answers ends it.
    Unanswered(String),
    /// No runner offers the OS the job needs (`macos`: "needs a Mac runner").
    Os(Os),
    /// The runner lacks these features.
    Features(Vec<String>),
    /// The starter's `machines` matrix cell keeps it on this machine.
    Matrix,
    /// The runner waits for the user's confirm.
    AwaitingConfirm,
    /// No machine is offered at all.
    NoRunner,
    /// Its tree is in no registered project (or its clone is shallow, or matches two): no runner takes it. The text
    /// says why and what to do (`jobs/project-add`, `git fetch --unshallow`).
    NotRegistered(String),
    /// What the job needs is on no allow-list of its project: each entry that is missing, with the words that name it and
    /// the command that allows it (`ratatoskr jobs allow PROJECT CLASS VALUE`). Never empty.
    NotAllowed(Vec<AllowNeed>),
    /// Every folder of the old output pool for the output OUTPUT was held by a running job. No runner gives this reason now
    /// (a job starts from a closed result): only old records have it.
    OutputBusy {
        output: String,
    },
    /// A folder of the old output pool for the output OUTPUT waited for its merge. No runner gives this reason now: only old
    /// records have it, and what else they say of it is not read.
    MergeWaiting {
        output: String,
    },
    /// The result NAME that the job starts from is gone on its runner, for WHY: its build runs again.
    ResultGone {
        name: crate::results::Name,
        why: crate::results::Gone,
    },
    /// The result NAME that the job starts from was built from other files than the job's: a fault of the hub, never a
    /// reason to build again.
    ResultOfOtherTree {
        name: crate::results::Name,
    },
    /// The result that the job starts from is on this other machine.
    ResultOn(String),
    /// The runner could not read the old output pool's record for the output OUTPUT (an I/O fault): it cannot tell whether a
    /// folder is free, so it says so and takes nothing, never "free". Ends at the runner's next state or a job's end there.
    /// No runner gives this reason now (such a job gets a private folder): only old records have it.
    OutputsUnreadable {
        output: String,
    },
    /// The work disk went read-only (an `errors=remount-ro` flip): every job that writes there waits.
    DiskReadOnly,
    /// It is held on MACHINE while the artifacts it uses are made present there, each NAME by its way (artifact
    /// placement spec §8). Ends when every one is present: then it is offered.
    InputsMaking {
        machine: String,
        inputs: Vec<(String, Way)>,
    },
    /// No machine can make its input NAME present, for WHY. Ends when the user gives the consent `why` names, or never
    /// (`BuildFails`).
    InputUnreachable {
        name: String,
        why: Box<Unreach>,
    },
    /// For one tick: a copy of its input NAME it had on MACHINE was evicted; the next plan makes it again.
    InputEvicted {
        name: String,
        machine: String,
    },
    /// The hub's job store is behind: DEPTH batches wait for its writer, the oldest for AGE_MS. No new start is decided
    /// until the writer catches up (a decision with a reason, not a retry); the writer's own bounds end the wait.
    StoreBehind {
        depth: u64,
        age_ms: u64,
    },
    /// The runner was told to stop the job's attempt ATTEMPT and has not said that it ended: it does not get the job again
    /// before UNTIL (seconds since the epoch), so one machine never has two attempts of a job. Any other machine may take
    /// the job at once.
    LastAttempt {
        attempt: u32,
        until: u64,
    },
    /// The hub has not put the log of the job's last attempt aside yet: no machine gets the job before, so the next attempt
    /// never writes into that log.
    LogAside,
    /// RUNNING disk jobs run on the machine or wait for their place there, and LIMIT is the number that its disk takes
    /// well ([`crate::disk_learn`]): a disk job starts there when one of them ends. With KEPT_MIB, the job does not fit
    /// beside the memory that is kept for a more urgent disk job that waits so. The hub decides it; no runner says it.
    DiskLimit {
        #[serde(default)]
        running: u32,
        #[serde(default)]
        limit: u32,
        #[serde(default)]
        kept_mib: u64,
    },
}

/// One entry a project's allow-list lacks for a job: CLASS (`net`, `host`, `image`) and VALUE as `ratatoskr jobs allow` takes
/// them, and TEXT, the words that say why and name the command.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AllowNeed {
    pub project: String,
    pub class: String,
    pub value: String,
    pub text: String,
}

impl AllowNeed {
    /// The command that adds the entry.
    pub fn command(&self) -> String {
        format!(
            "drgnx jobs allow {} {} {}",
            self.project, self.class, self.value
        )
    }
}

/// How one input of a held job is made present on its machine (artifact placement spec §8).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Way {
    /// It is there.
    Present,
    /// A copy from FROM: DONE of TOTAL bytes, ETA_S seconds left.
    Copying {
        from: String,
        done: u64,
        total: u64,
        eta_s: f64,
    },
    /// Built there by job JOB, ETA_S seconds left.
    Building { job: String, eta_s: f64 },
    /// Copied once job JOB on ON (its build) ends.
    Waiting { job: String, on: String },
}

/// Why no machine (or one machine, in a refusal) can make an input present (artifact placement spec §8).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Unreach {
    /// A build needs FEATURE, which MACHINES lack for the project; COMMAND grants it. LOST: the allow-list that may have
    /// granted it cannot be read, in words.
    NoGrant {
        feature: String,
        machines: Vec<String>,
        command: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lost: Option<String>,
    },
    /// The project's CLASS allow-list lacks VALUE; COMMAND adds it. LOST: the list cannot be read, in words.
    NoAllow {
        class: String,
        value: String,
        command: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lost: Option<String>,
    },
    /// MACHINE's trust (TRUST) may not hold it.
    TrustForbids { machine: String, trust: String },
    /// Its build JOB failed with ERROR: nothing the user grants changes it.
    BuildFails { job: String, error: String },
    /// MACHINE may keep FREE bytes more, and it needs NEED (with what is reserved there).
    NoRoom {
        machine: String,
        need: u64,
        free: u64,
    },
    /// No machine holds it and none may build it.
    NoSource,
    /// MACHINE may build it, but can't start its build now (WHY: its light-only rule, its battery, its memory).
    CantStart { machine: String, why: WaitReason },
}

/// The pressure names [`WaitReason::Pressure`] carries.
pub const PRESSURE_NAMES: [&str; 4] = ["memory", "cpu", "io", "app memory"];

/// One of [`PRESSURE_NAMES`]. An alias, so serde's derive doesn't borrow the field from its input (which would tie
/// every `WaitReason` read to `'static` input): `pressure_name` maps the text to the static name.
pub type PressureName = &'static str;

fn pressure_name<'de, D: Deserializer<'de>>(d: D) -> Result<PressureName, D::Error> {
    let s = String::deserialize(d)?;
    PRESSURE_NAMES
        .iter()
        .copied()
        .find(|n| *n == s)
        .ok_or_else(|| serde::de::Error::custom(format!("unknown pressure name {s:?}")))
}

/// The memory a light runner keeps for its user, MiB ([`Limits::light_runner`]).
pub const LIGHT_RESERVE_MIB: u64 = 2048;

/// The smallest reserve a shared machine keeps for its user ([`Limits::with_reserve`]).
pub const MIN_RESERVE_MIB: u64 = 1024;

/// The stop floor of a machine whose disk policy is not read, GB (§4.8).
pub const DEFAULT_STOP_FLOOR_GB: u64 = 20;

fn default_stop_floor_gb() -> u64 {
    DEFAULT_STOP_FLOOR_GB
}

/// A machine's thresholds. [`Limits::for_role`] gives the design's.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Limits {
    /// The role these limits are for ([`Limits::for_role`]): the one place `serve` keeps the machine's role.
    pub role: MachineRole,
    /// Memory never given out.
    pub floor_mib: u64,
    /// Memory kept for the person at the machine.
    pub reserve_user_mib: u64,
    /// Threads kept for the person at the machine when present (`reserve-threads`): the controller's token cap takes
    /// them out of the cores (the allocator design, 5.3.4), nothing else does.
    pub reserve_user_threads: u32,
    /// The machine's cores, all of them: no reserve is taken out here (the allocator design, 5.1).
    pub cores_usable: u32,
    /// The controller's IO hold target, IO `full avg10` of the system in percent, as the runner's `--io-pct` set it
    /// ([`Limits::with_io_pct`]): the ONE store of a machine's IO limit (the manager's call, 2026-12-21). None: the
    /// control table's value for the role and mode (the allocator design, 5.3.2).
    #[serde(default)]
    pub io_full_pct: Option<f64>,
    /// The stop floor, GB (§4.8): admission keeps it free after the job's need. A runner sets it from its disk policy's
    /// `stop_floor` for each offer; this value stands where no policy is read ([`DEFAULT_STOP_FLOOR_GB`]).
    #[serde(default = "default_stop_floor_gb")]
    pub disk_stop_gb: u64,
    /// Only light jobs start here (the laptop as a runner).
    #[serde(default)]
    pub light_only: bool,
    pub no_jobs_on_battery: bool,
    /// The laptop-only mode's end (`runner profile local --heavy-until TIME`, unix seconds): until then a light-only
    /// machine takes heavy jobs too, still keeping its floor; after it the rule is back by itself.
    #[serde(default)]
    pub heavy_until: Option<u64>,
}

impl Limits {
    /// The design's values for a role (runners design §6.5):
    ///
    /// - `dedicated`: floor 2 GiB, no user reserve;
    /// - `shared`: floor 1.5 GiB, the user's 4 GiB and 4 threads (taken by the controller only while the user is
    ///   present).
    ///
    /// Both take jobs on battery: the pause is the user's choice ([`Limits::with_battery_ok`]).
    /// Both count every core, take §4.8's stop floor ([`DEFAULT_STOP_FLOOR_GB`]) and every job.
    /// `mem_total_mib` isn't read by these values.
    pub fn for_role(role: MachineRole, _mem_total_mib: u64, cores: u32) -> Limits {
        match role {
            MachineRole::Dedicated => Limits {
                role,
                floor_mib: 2048,
                reserve_user_mib: 0,
                reserve_user_threads: 0,
                cores_usable: cores.max(1),
                io_full_pct: None,
                disk_stop_gb: DEFAULT_STOP_FLOOR_GB,
                light_only: false,
                no_jobs_on_battery: false,
                heavy_until: None,
            },
            MachineRole::Shared => Limits {
                role,
                floor_mib: 1536,
                reserve_user_mib: 4096,
                reserve_user_threads: 4.min(cores.saturating_sub(1)),
                cores_usable: cores.max(1),
                io_full_pct: None,
                disk_stop_gb: DEFAULT_STOP_FLOOR_GB,
                light_only: false,
                no_jobs_on_battery: false,
                heavy_until: None,
            },
        }
    }

    /// These limits as a light runner's (the laptop, §4.8): light jobs only, [`LIGHT_RESERVE_MIB`] kept for its user.
    /// The hub's own machine and any `serve` started as light take them.
    pub fn light_runner(self) -> Limits {
        Limits {
            light_only: true,
            reserve_user_mib: LIGHT_RESERVE_MIB,
            ..self
        }
    }

    /// `battery_ok` (the runner's setting): jobs may start on battery, the product default; a run that starts on battery
    /// is flagged ([`crate::admit::on_battery_run`]). False is the user's pause.
    pub fn with_battery_ok(self, ok: bool) -> Limits {
        Limits {
            no_jobs_on_battery: !ok,
            ..self
        }
    }

    /// The laptop-only mode until UNTIL (unix seconds), none to end it.
    pub fn with_heavy_until(self, until: Option<u64>) -> Limits {
        Limits {
            heavy_until: until,
            ..self
        }
    }

    /// Whether the light-only rule holds at NOW: it does not while a `heavy_until` is in the future.
    pub fn light_only_at(&self, now: u64) -> bool {
        self.light_only && self.heavy_until.is_none_or(|t| now >= t)
    }

    /// These limits with the reserve for the user set to MIB and THREADS (the `jobs.sizing` keys `reserve-mib` and
    /// `reserve-threads` of the machine; none keeps the profile's value). It holds for every profile: a dedicated machine
    /// keeps none by default and may be given one. The controller takes the memory from what is free for jobs and the
    /// threads from its token cap while the user is present (the allocator design, 5.3.3, 5.3.4); at least one core
    /// stays. A memory reserve above 0 is at least [`MIN_RESERVE_MIB`]; 0 keeps only the floor.
    pub fn with_reserve(self, mib: Option<u64>, threads: Option<u32>) -> villa::Result<Limits> {
        let mut out = self;
        if let Some(n) = mib {
            if n != 0 && n < MIN_RESERVE_MIB {
                return Err(villa::Error::invalid(format!(
                    "a reserve is at least {MIN_RESERVE_MIB} MiB (or 0 for none), not {n}"
                )));
            }
            out.reserve_user_mib = n;
        }
        if let Some(t) = threads {
            out.reserve_user_threads = t.min(self.cores_usable.saturating_sub(1));
        }
        Ok(out)
    }

    /// These limits with the controller's IO hold target (IO `full avg10`, percent) set to PCT (`runner add --io-pct`;
    /// the desktop passes 35); none keeps the role's. Refused outside (0, 100].
    pub fn with_io_pct(self, pct: Option<f64>) -> villa::Result<Limits> {
        let Some(p) = pct else {
            return Ok(self);
        };
        if !(p > 0.0 && p <= 100.0) {
            return Err(villa::Error::invalid(format!(
                "the IO limit is a percent above 0 and at most 100, not {p}"
            )));
        }
        Ok(Limits {
            io_full_pct: Some(p),
            ..self
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_for_role_match_the_design() {
        // [D] pure
        let d = Limits::for_role(MachineRole::Dedicated, 65536, 24);
        assert_eq!(d.floor_mib, 2048);
        assert_eq!(d.reserve_user_mib, 0);
        assert_eq!(d.reserve_user_threads, 0);
        assert_eq!(d.cores_usable, 24);
        assert!(!d.no_jobs_on_battery);
        assert_eq!(d.disk_stop_gb, 20);
        assert!(!d.light_only);

        // a shared machine counts every core: its reserve threads are the controller's to take, while present (M3)
        let w = Limits::for_role(MachineRole::Shared, 32768, 16);
        assert_eq!(w.reserve_user_mib, 4096);
        assert_eq!(w.reserve_user_threads, 4);
        assert_eq!(w.cores_usable, 16);
        assert!(!w.no_jobs_on_battery, "nothing waits on battery by default");
    }

    /// [D] The reserve for the user can be set, to no less than 1024 MiB (or 0).
    #[test]
    fn a_workstation_reserve_is_set() {
        let w = Limits::for_role(MachineRole::Shared, 7168, 4);
        let small = w.with_reserve(Some(1024), None).unwrap();
        assert_eq!(small.reserve_user_mib, 1024);
        assert_eq!(small.floor_mib, w.floor_mib);
        assert_eq!(w.with_reserve(None, None).unwrap(), w);
        let e = w.with_reserve(Some(MIN_RESERVE_MIB - 1), None).unwrap_err();
        assert!(e.message().contains("1024"), "{e}");
        assert_eq!(w.with_reserve(Some(0), None).unwrap().reserve_user_mib, 0);
    }

    /// [D] A reserve on a dedicated machine is kept as set and never leaves the cores (the controller takes it, M3);
    /// one core always stays for jobs; a shared machine's own defaults come back with no setting.
    #[test]
    fn a_reserve_never_leaves_the_cores() {
        let d = Limits::for_role(MachineRole::Dedicated, 65_536, 24);
        let kept = d.with_reserve(Some(2048), Some(2)).unwrap();
        assert_eq!(
            (kept.reserve_user_mib, kept.reserve_user_threads),
            (2048, 2)
        );
        assert_eq!(kept.cores_usable, 24);
        assert_eq!(
            d.with_reserve(None, Some(99)).unwrap().reserve_user_threads,
            23
        );
        let w = Limits::for_role(MachineRole::Shared, 32_768, 16);
        assert_eq!(w.with_reserve(None, None).unwrap(), w);
        let two = w.with_reserve(Some(2048), Some(2)).unwrap();
        assert_eq!(
            (
                two.reserve_user_mib,
                two.reserve_user_threads,
                two.cores_usable
            ),
            (2048, 2, 16)
        );
    }

    #[test]
    fn priority_orders_p1_highest() {
        // [D] pure
        assert!(Priority::P1 > Priority::P2);
        assert_eq!(Priority::P3.max(Priority::P5), Priority::P3);
        assert_eq!(Priority::from_number(4).number(), 4);
    }

    // [D] pure: the one rule that the hub sends an image by and the runner refuses one by: a stage's and a build's is the
    // digest of the key; an image artifact, a `host` stage, an image build and a job with no toolchain have none
    #[test]
    fn the_image_of_a_job_is_its_toolchains_digest() {
        let digest = format!("sha256:{}", "a".repeat(64));
        let mut stage = crate::testkit::spec("s");
        stage.derived.toolchain = Some(digest.clone());
        let build = |kind: &str| {
            let mut s = stage.clone();
            s.derived.build = Some(crate::artifact::ArtifactBuild {
                kind: kind.into(),
                key: crate::artifact::ArtifactKey("k".into()),
                name: "n".into(),
                steps: vec![],
                keep: None,
                image: None,
            });
            s
        };
        assert_eq!(stage.image_digest(), Some(digest.as_str()));
        assert_eq!(build("command").image_digest(), Some(digest.as_str()));
        assert_eq!(build("image").image_digest(), None);
        let mut host = stage.clone();
        host.derived.host = true;
        assert_eq!(host.image_digest(), None);
        let uses = |kind: &str, how: &str| {
            let mut s = stage.clone();
            s.artifacts = vec![ArtifactUse {
                name: "a".into(),
                kind: kind.into(),
                use_: how.into(),
                at: None,
                key: crate::artifact::ArtifactKey("k".into()),
                route: None,
                build: None,
            }]
            .into();
            s.image_digest().is_some()
        };
        assert!(!uses("image", "image") && !uses("image", "toolchain"));
        assert!(uses("image", "ro") && uses("command", "ro"));
        stage.derived.toolchain = None;
        assert_eq!(stage.image_digest(), None);
    }

    #[test]
    fn a_wait_reason_round_trips_through_json() {
        // [D] pure
        let r = WaitReason::Pressure {
            what: "memory",
            value: 12.0,
            limit: 10.0,
        };
        let s = serde_json::to_string(&r).unwrap();
        assert_eq!(serde_json::from_str::<WaitReason>(&s).unwrap(), r);
        let bad = s.replace("memory", "swap");
        assert!(serde_json::from_str::<WaitReason>(&bad).is_err());
    }

    // [D] pure (the wire) The reasons a runner's `refuse` frame carries keep their wire names: a runner and a hub of one
    // bundle read each other's. `Busy` is the runner's full admission (an offer it has no place to answer).
    #[test]
    fn the_wait_reasons_a_runner_refuses_with_keep_their_wire_names() {
        for (r, wire) in [
            (WaitReason::Busy, r#""Busy""#),
            (WaitReason::Threads, r#""Threads""#),
            (WaitReason::IslandBusy, r#""IslandBusy""#),
        ] {
            assert_eq!(serde_json::to_string(&r).unwrap(), wire);
            assert_eq!(serde_json::from_str::<WaitReason>(wire).unwrap(), r);
        }
        assert!(serde_json::from_str::<WaitReason>(r#""Occupied""#).is_err());
    }
}
