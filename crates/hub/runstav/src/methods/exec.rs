//! Jobs: long work an agent or the user starts (a build, tests, a loop, a container), run by the hub in the starter's
//! sandbox as a unit of its own (agent system part 1, Tasks 11, 11b, 15; `docs/guide/jobs.md`).  Plan runs keep
//! `job/*` ([`super::jobs`]); these are `exec/*`.  An agent starts and reads jobs through its tools (`job_*`), which
//! answer with these same shapes.

use super::hub::EnvVar;
use super::{invalid, method};
use crate::registry::Method;
use crate::types::{AbsPath, Bounded, Cursor, Id, null_as_empty};
use crate::wire::Error;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// What a job runs, for its summary's parser; `container` runs an allowed image (Task 11b). A project runner's rows are
/// a runner stage's (its pack's `regex:` parser), not a kind of local job.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ExecKind {
    Cargo,
    Ert,
    Other,
    Container,
    /// An input of a stage: a fetch, image or command artifact's build (`artifact` names it).
    Input,
}

/// The OS a job needs: `linux` (the default; this machine and Linux runners) or `macos` (a Mac runner's host job: it
/// waits for one and never runs on this machine).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum JobOs {
    Linux,
    Macos,
}

/// The lane a job runs in: `work` (the default) or `timing` (a measurement: on a runner's timing island, or with
/// `whole_machine` the whole machine; never joined, never cached).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum JobLane {
    Work,
    Timing,
}

/// Where a job is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ExecStatus {
    /// In the queue (no process yet): it starts where and when a machine admits it; `waiting` says why not yet.
    Queued,
    Running,
    /// Ended by itself (any exit code).
    Done,
    /// Ended by `exec/stop` or `job_stop`.
    Stopped,
    /// Ended by its time box.
    TimedOut,
    /// Its unit or process was gone at a hub start and left no exit.
    Lost,
    /// Ended by the hub's own infrastructure, not by the job (`infra: proxy`: a networked job's relay ended, or the hub
    /// stopped or restarted under it); the reason is the last line of its log.
    Infra,
}

/// A job's end, as the wake and `exec/get` give it: at most 20 lines.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct ExecSummary {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit: Option<i32>,
    /// The failing tests' names the parser found (cargo test, ERT).
    #[serde(default, deserialize_with = "null_as_empty")]
    pub failing: Vec<String>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub lines: Vec<String>,
    /// The whole log's path.
    pub log: String,
}

/// One job.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct ExecRow {
    pub id: String,
    /// The session that started it; none: the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    pub kind: ExecKind,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub argv: Vec<String>,
    pub cwd: String,
    /// A container job's image, by digest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// The name the user gave it, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub status: ExecStatus,
    /// When it started and ended (seconds since the epoch).
    pub started: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<f64>,
    /// Seconds before the hub ends it; absent: the job has no time box (`no_timebox`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timebox_s: Option<u64>,
    /// The transient unit's name (Linux), or none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<ExecSummary>,
    /// Where it runs or ran: `local`, or a runner's name; absent while it waits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    /// Its attempt on a runner (1, then 2 after a requeue); absent for a job of this machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u32>,
    /// Why a queued job waits, in words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting: Option<String>,
    /// Its priority, 1 (the user's) to 5 (background work), as the hub set it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<u8>,
    /// The worktree and the tag of the check that a stage's job belongs to (`jobs check WORKTREE tag=TAG`); none for a job
    /// that is no stage of a check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    /// Why it was placed on `machine` and not elsewhere ("r1: about 4 min, warm cache; local: …", or "pinned by
    /// you"); absent while it waits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placed_why: Option<String>,
    /// How an ended job ended, as data (the same reason `jobs/why` gives); none while it waits or runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_reason: Option<super::runners::EndReason>,
    /// The artifact an input job builds (the pack's name for it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact: Option<String>,
    /// Its runner is not heard, and the attempt keeps running there until the grace ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unreachable: Option<Unreachable>,
    /// How far a running job's tests are, when its stage names a test-output reader.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tests: Option<super::runners::TestCounts>,
    /// Since when it has been quiet (no CPU, no output, no test progress for `jobs.quiet-minutes`), seconds since the
    /// epoch; none: it is not quiet, or it does not run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_since: Option<u64>,
    /// Why a running job stands still (its processes are frozen: the user's pause, or its runner's), in words; none: it
    /// goes on. Its `status` stays `running`: it keeps its machine, its room and its attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused: Option<String>,
    /// What an ended job's compiler cache did for it; none while it waits or runs, and for a job with no cache stats.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<super::runners::CacheHits>,
}

/// A runner that cannot be heard: its name, and since when (seconds since the epoch).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Unreachable {
    pub runner: String,
    pub since: u64,
}

/// One argument: at most 4096 characters.
pub type Arg = Bounded<String, 4096>;

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StartParams {
    /// The command and its arguments (at most 256); never run through a shell by the hub.
    pub argv: Bounded<Vec<Arg>, 256>,
    /// The folder it runs in: the starter's worktree or a folder under it (the user's: any project folder).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<AbsPath>,
    /// Seconds before it is ended: 1 to 86400 (default 3600).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timebox_s: Option<u64>,
    /// The job has no time box: the hub never ends it for time (the user's jobs only; the editor's servers run for days).
    /// `exec/stop` and the hub's stop still end it.  With `timebox_s` it is refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_timebox: Option<bool>,
    /// The progress guard's stall limit: seconds with no output, CPU under a tenth of a core and no IO before the job
    /// ends `infra: stuck (stall)` (1 to 86400; default 1200).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stall_s: Option<u64>,
    /// The progress guard's silent limit: seconds with no output, whatever the CPU, before the job ends
    /// `infra: stuck (silent)` (1 to 86400; default 2700).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub silent_s: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<ExecKind>,
    /// A container job's image: a name on `agents-container-images` (kind container only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<Bounded<String, 256>>,
    /// A container job started by the user asks for the proxy network (default: none).  An agent's job gets the
    /// matrix's Network cell instead, and this field changes nothing for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<bool>,
    /// The machine: `auto` (the default: whichever allowed machine finishes it first), `local`, or a runner's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<Id>,
    /// The job is heavy: under the project's `runners.send heavy` (the default) only heavy jobs leave this
    /// machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heavy: Option<bool>,
    /// The keys the job needs, by name (never a value; at most 16).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keys: Option<Bounded<Vec<Bounded<String, 128>>, 16>>,
    /// The jobs (ids) this one needs: it waits, holding nothing, until each passed, and ends as infra if one did not
    /// (at most 64; each one the queue knows, and no cycle).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs: Option<Bounded<Vec<Id>, 64>>,
    /// The job runs on this machine only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_only: Option<bool>,
    /// Work nobody waits for: priority 5.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background: Option<bool>,
    /// The paths (globs) the job may write back into the tree (at most 64).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writes: Option<Bounded<Vec<Bounded<String, 512>>, 64>>,
    /// The OS it needs (default `linux`); a `macos` job needs a Mac runner with its project's Homebrew packages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<JobOs>,
    /// The lane (default `work`): a `timing` job runs on its runner's timing island while no other timing job holds it
    /// (a machine without an island refuses it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<JobLane>,
    /// A `timing` job that takes the whole machine instead of the island: it needs a named `machine`, waits while P1–P2
    /// work is pending, then drains the machine (no new work starts there) and starts once it is empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub whole_machine: Option<bool>,
    /// The job's priority, 1 (highest) to 5: the user's connections only (a session's request is refused).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<u8>,
    /// What the job is called in lists (the user's jobs only; at most 128 characters).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<Bounded<String, 128>>,
    /// Variables the job gets besides its base environment (the user's jobs only; at most 16; a name that looks like
    /// a key is refused). Their values are kept nowhere but the job's row in the job store (its `pending`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<Bounded<Vec<EnvVar>, 16>>,
    /// The most memory the job's unit may use, in systemd's syntax (`512M`, `2G`; the user's jobs only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_max: Option<Bounded<String, 16>>,
    /// The memory the scheduler reserves for the job, MiB (1 to 1048576; the user's jobs only): the job's expected peak,
    /// for a container job too, whose unit takes no cap of its own (`jobs run --mem`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mem_mib: Option<u64>,
    /// How much nicer than the hub the job runs, 0 to 19 (the user's jobs only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nice: Option<i8>,
    /// A test job whose suite selects rows: one argv item is exactly `{rows}`, and the selector's items (the dialect's
    /// syntax) take its place. Every row runs at first; a job a lost runner sends back runs only the rows that have no
    /// result yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rows: Option<RowsParam>,
    /// The runner features the job needs (a name each, at most 16): placement offers it only to a machine that has them
    /// (`jobs run --feature`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub features: Option<Bounded<Vec<Bounded<String, 64>>, 16>>,
}

/// `exec/start`'s `rows`: the parser that reads the rows from the job's log, the dialect that renders a selection, and
/// the rows in listing order.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RowsParam {
    /// One of `exit`, `regex:PATTERN`, `tap`, `junit`.
    pub parser: Bounded<String, 256>,
    /// The selector dialect (`args:TEMPLATE`); none: the job cannot select rows, and a
    /// requeue runs it whole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dialect: Option<Bounded<String, 256>>,
    /// The rows' names (at most 20000, each at most 512 characters).
    pub listed: Bounded<Vec<Bounded<String, 512>>, 20000>,
}

/// `job_start`'s arguments: `exec/start`'s without `priority` (the hub sets an agent's job's priority; `background`
/// can only lower it). A request that names a priority is refused as an unknown field.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JobStartParams {
    /// The command and its arguments (at most 256); never run through a shell by the hub.
    pub argv: Bounded<Vec<Arg>, 256>,
    /// The folder it runs in: your worktree or a folder under it (default: your worktree).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<AbsPath>,
    /// Seconds before it is ended: 1 to 86400 (default 3600).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timebox_s: Option<u64>,
    /// The user's jobs only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_timebox: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<ExecKind>,
    /// A container job's image: a name on `agents-container-images` (kind container only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<Bounded<String, 256>>,
    /// The user's container jobs only (yours get the matrix's Network cell).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<bool>,
    /// `auto` (the default), `local`, or a runner's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<Id>,
    /// The user's jobs only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<Bounded<String, 128>>,
    /// The user's jobs only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<Bounded<Vec<EnvVar>, 16>>,
    /// The user's jobs only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_max: Option<Bounded<String, 16>>,
    /// The user's jobs only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nice: Option<i8>,
    /// The job is heavy (a long build, a whole test suite): it may run on another machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heavy: Option<bool>,
    /// The keys the job needs, by name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keys: Option<Bounded<Vec<Bounded<String, 128>>, 16>>,
    /// The job runs on this machine only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_only: Option<bool>,
    /// Work nobody waits for: it runs after everything else (priority 5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background: Option<bool>,
    /// The paths (globs) the job may write back into your tree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writes: Option<Bounded<Vec<Bounded<String, 512>>, 64>>,
    /// `macos`: the job needs a Mac runner (a Naglfar build, macOS tests); default `linux`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<JobOs>,
}

/// `exec/start`'s answer (and `job_start`'s): the job's id and what the agent does now.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Started {
    pub id: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct ById {
    pub id: Id,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct ListParams {
    /// Only the jobs this session started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<Id>,
    /// Only running jobs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running: Option<bool>,
    /// How many jobs at most: 1 to [`LIST_MAX_LIMIT`]; [`LIST_DEFAULT_LIMIT`] when not given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// The `next` of the page before; the same `session` and `running` must come with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Cursor>,
}

/// How many jobs `exec/list` answers when `limit` is not given.
pub const LIST_DEFAULT_LIMIT: u32 = 50;
/// The most jobs `limit` of `exec/list` may ask for.
pub const LIST_MAX_LIMIT: u32 = 200;

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Jobs {
    #[serde(default, deserialize_with = "null_as_empty")]
    #[schemars(length(max = 200))]
    pub jobs: Vec<ExecRow>,
    /// The `cursor` of the next page; missing at the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Cursor>,
    /// How many jobs follow this page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct LogParams {
    pub id: Id,
    /// The first line (0-based).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<u64>,
    /// At most 1000 lines (default 200).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub n: Option<u64>,
    /// The end of the log instead of a slice: its last bytes, at most this many (1 to 1048576), as lines (the first may
    /// be cut).  Read from the file's end, never the whole file.  Not with `from` or `n`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tail_bytes: Option<u64>,
    /// A read by bytes instead of lines: from this byte of the log (the answer's `next_at` is where the next read
    /// starts).  Not with `from`, `n` or `tail_bytes`; `max_bytes` says how much.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
    /// With `at`: at most this many bytes (1 to 1048576, default 65536), cut before a character that would be split.
    /// The answer's line is at most `REPLY_BUDGET` (1 MiB) after JSON escaping (a control byte is six): a read that
    /// would be longer is made for fewer bytes, and `next_at` says where the next read starts (`tail_bytes` and `n`
    /// are cut the same way).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
}

/// The most bytes of a log's end one `exec/log` call answers.
pub const LOG_TAIL_MAX: u64 = 1 << 20;

/// The time a line of a log began: its first byte's offset and when the runner read the chunk it came in
/// (milliseconds since the epoch on the runner's clock; the hub's own for a job that ran here).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct LineTime {
    pub offset: u64,
    pub at_ms: u64,
}

/// A slice of a job's log (bytes that are not UTF-8 replaced).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LogSlice {
    pub id: String,
    /// The slice's first line; absent for the end of the log (`tail_bytes`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<u64>,
    #[serde(default, deserialize_with = "null_as_empty")]
    #[schemars(length(max = 1000))]
    pub lines: Vec<String>,
    /// The line after the slice, when there is more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<u64>,
    pub running: bool,
    /// A read by bytes (`at`): the byte it started at, the byte the next read starts at, the first byte the hub still
    /// holds (0 until a retention rule cuts a head), the text, and the time of each line start in it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(
        default,
        deserialize_with = "null_as_empty",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[schemars(length(max = 32768))]
    pub times: Vec<LineTime>,
}

/// `exec/log/subscribe`: the connection hears job `id`'s log from byte `at` on, as `exec/log-chunk` events.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LogSubscribe {
    pub id: Id,
    /// The first byte to send (0: the whole log).
    #[serde(default)]
    pub at: u64,
}

/// The answer to `exec/log/subscribe`: the chunks start at `from`.  `pruned`: the hub no longer holds bytes below this
/// one, which `at` asked for.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LogSubscribed {
    pub id: String,
    pub from: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pruned: Option<u64>,
}

/// The `exec/log-chunk` event: bytes `from` to `to` of a job's log, as text, at most 64 KiB.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LogChunk {
    pub id: String,
    pub attempt: u32,
    pub from: u64,
    pub to: u64,
    /// When the runner read the chunk (its clock; the hub's for a job that ran here); 0: not known.
    pub at_ms: u64,
    pub text: String,
}

/// The `exec/log-resync` event: the client was too slow, so the hub dropped the chunks it had queued.  Bytes up to
/// `end` are not sent; read them with `exec/log` (`at`, `max_bytes`).  The next chunk starts at `end`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LogResync {
    pub id: String,
    pub end: u64,
}

/// The `exec/log-end` event: the job ended and its log is all sent, up to `end`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LogEnd {
    pub id: String,
    pub end: u64,
    pub status: ExecStatus,
}

/// The `exec-done` event: a job ended.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExecDone {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    pub status: ExecStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit: Option<i32>,
    pub summary: ExecSummary,
}

fn check_start(p: &StartParams) -> Result<(), Error> {
    if p.argv.is_empty() || p.argv[0].is_empty() {
        return Err(invalid("argv", "a command: argv's first item"));
    }
    if p.timebox_s.is_some_and(|t| !(1..=86_400).contains(&t)) {
        return Err(invalid("timebox_s", "a time box of 1 to 86400 seconds"));
    }
    for (name, v) in [("stall_s", p.stall_s), ("silent_s", p.silent_s)] {
        if v.is_some_and(|t| !(1..=86_400).contains(&t)) {
            return Err(invalid(name, "a limit of 1 to 86400 seconds"));
        }
    }
    if p.no_timebox == Some(true) && p.timebox_s.is_some() {
        return Err(invalid(
            "no_timebox",
            "either a time box (timebox_s) or none, not both",
        ));
    }
    if let Some(m) = &p.memory_max {
        let size = m.as_str();
        let digits = size.strip_suffix(['K', 'M', 'G']).unwrap_or(size);
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(invalid(
                "memory_max",
                "a size such as 512M or 2G (digits, then K, M or G)",
            ));
        }
    }
    if p.mem_mib.is_some_and(|m| !(1..=1_048_576).contains(&m)) {
        return Err(invalid("mem_mib", "a reservation of 1 to 1048576 MiB"));
    }
    if p.nice.is_some_and(|n| !(0..=19).contains(&n)) {
        return Err(invalid("nice", "a niceness of 0 to 19"));
    }
    if p.priority.is_some_and(|n| !(1..=5).contains(&n)) {
        return Err(invalid("priority", "a priority of 1 (highest) to 5"));
    }
    if let Some(vars) = &p.env {
        for (i, v) in vars.iter().enumerate() {
            if super::hub::refused_env_name(v.name.as_str()) {
                return Err(invalid(
                    &format!("env[{i}].name"),
                    "a name that looks like a key is not passed to a job",
                ));
            }
        }
    }
    match (p.kind, &p.image) {
        (Some(ExecKind::Input), _) => Err(invalid(
            "kind",
            "an input job is made by the hub for a stage's artifact, never started",
        )),
        (Some(ExecKind::Container), None) => {
            Err(invalid("image", "a container job names an image"))
        }
        (k, Some(_)) if k != Some(ExecKind::Container) => {
            Err(invalid("image", "only a container job names an image"))
        }
        _ => Ok(()),
    }
}

fn check_log(p: &LogParams) -> Result<(), Error> {
    if p.max_bytes.is_some() && p.at.is_none() {
        return Err(invalid("max_bytes", "max_bytes goes with at"));
    }
    if let Some(m) = p.max_bytes
        && !(1..=LOG_TAIL_MAX).contains(&m)
    {
        return Err(invalid("max_bytes", "1 to 1048576 bytes"));
    }
    if p.at.is_some() && (p.from.is_some() || p.n.is_some() || p.tail_bytes.is_some()) {
        return Err(invalid(
            "at",
            "either bytes (at, max_bytes), lines (from, n) or the end (tail_bytes), not a mix",
        ));
    }
    if let Some(t) = p.tail_bytes {
        if !(1..=LOG_TAIL_MAX).contains(&t) {
            return Err(invalid("tail_bytes", "1 to 1048576 bytes"));
        }
        if p.from.is_some() || p.n.is_some() {
            return Err(invalid(
                "tail_bytes",
                "either the end of the log (tail_bytes) or a slice (from, n), not both",
            ));
        }
    }
    match p.n {
        Some(n) if !(1..=1000).contains(&n) => Err(invalid("n", "1 to 1000 lines")),
        _ => Ok(()),
    }
}

pub(crate) fn methods() -> Vec<Method> {
    vec![
        method!(
            "exec/start", ExecStart(StartParams) -> Started,
            size: Small,
            classes: [User], writes: true, program: Asks, served_by: Runners,
            doc: "a job the hub queues and runs on whichever allowed machine finishes it first (machine auto), this one (local) or a runner; a container job from the allowed images only",
            check: check_start,
        ),
        method!(
            "exec/bump", ExecBump(ById) -> ExecRow,
            size: Small,
            classes: [User], writes: true, program: Never, served_by: Runners,
            doc: "a queued job raised to priority 1 (the user's own connections only)",
        ),
        method!(
            "exec/get", ExecGet(ById) -> ExecRow,
            size: Small,
            classes: [User], writes: false, program: Free, served_by: Runners,
            doc: "one job: its status and, once it ended, its summary",
        ),
        method!(
            "exec/list", ExecList(ListParams) -> Jobs,
            size: Paged { default: LIST_DEFAULT_LIMIT, max: LIST_MAX_LIMIT },
            classes: [User], writes: false, program: Free, served_by: Runners,
            doc: "the jobs (a session's, or the running ones), newest first",
        ),
        method!(
            "exec/stop", ExecStop(ById) -> ExecRow,
            size: Small,
            classes: [User], writes: true, program: Never, served_by: Runners,
            doc: "a running job ended (its unit stopped); its starter is woken as for any end",
        ),
        method!(
            "exec/log", ExecLog(LogParams) -> LogSlice,
            size: Ranged { default_bytes: 65536 },
            classes: [User], writes: false, program: Free, served_by: Runners,
            doc: "lines of a job's log (at most 1000 a call), its end (tail_bytes), or bytes of it with the time of each line (at, max_bytes)",
            check: check_log,
        ),
        method!(
            "exec/log/subscribe", ExecLogSubscribe(LogSubscribe) -> LogSubscribed,
            size: Small,
            classes: [User], writes: false, program: Free, served_by: Runners,
            doc: "the connection hears a job's log from byte `at` on: its bytes so far, then each new chunk (`exec/log-chunk`, at most 64 KiB, cut at a line end), a `exec/log-resync` when it is too slow, and `exec/log-end` when the job ends; a job that ended sends the rest and the end at once",
        ),
        method!(
            "exec/log/unsubscribe", ExecLogUnsubscribe(ById) -> bool,
            size: Small,
            classes: [User], writes: false, program: Free, served_by: Runners,
            doc: "the connection no longer hears a job's log; refused for a job the hub does not know",
        ),
    ]
}
