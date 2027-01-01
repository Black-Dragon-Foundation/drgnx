//! The hub's own methods: `hello`, `ping`, `status`, the subscription, the event log, `env/set`, ending and
//! restarting.

use super::gateway::ProviderWarning;
use super::{Empty, method};
use crate::registry::{Class, Method};
use crate::types::{AbsPath, Bounded, EnvName, Hex64, Nonce, null_as_empty};
use crate::wire::{Error, ErrorCode};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct HelloParams {
    /// The newest protocol the client speaks.
    pub proto: u64,
    /// The client's nonce for the proofs.
    pub nonce: Nonce,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drgnx_version: Option<Bounded<String, 64>>,
    /// The work.db schema the client's code knows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<u64>,
    /// The records layout the client reads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub records: Option<u64>,
    /// `editor`, `cli`, `mcp-bridge`, …
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<Bounded<String, 32>>,
    /// HMAC-SHA256 with the cap of `"drgnx-hub client " + hub nonce + " " + nonce`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof: Option<Hex64>,
    /// The folder the client started in: an outside agent's bridge sends it, and `mcp/attach` makes it the tools'
    /// home.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<AbsPath>,
    /// The editor session the connection carries (an editor sends it): its terminals draw on its subscribed
    /// connection, and end when no connection says it for a minute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<Bounded<String, 64>>,
}

/// The binary that serves: its version and build commit.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Runtime {
    pub version: String,
    pub commit: String,
}

/// The hub's answer to `hello`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct HelloReply {
    pub proto: u64,
    pub proto_min: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drgnx_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub records: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<Class>,
    /// The API list: every method the hub serves. It is bounded by the build (the registry), not by a client's data, so
    /// its cap is far over the registry's size and no `hello` is ever cut: a client that sees a cut list takes the
    /// method it asks for as missing.
    #[serde(default, deserialize_with = "null_as_empty")]
    #[schemars(length(max = 4096))]
    pub methods: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<Runtime>,
    /// The hub's own proof, only after a valid client proof.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PingResult {
    pub pid: u64,
}

/// `stalls/list`'s answer: the hub's last stalls, the newest first (the hub's stall ring, written only by the stall
/// watchdog's judge; the bus store `stalls` names the rows each change wrote). The ring holds at most 64 rows.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct StallsList {
    #[serde(default, deserialize_with = "null_as_empty")]
    pub stalls: Vec<Stall>,
}

/// One stall of the hub's runtime, as the stall watchdog judged it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Stall {
    /// The row's number in this run of the hub (it grows; a new hub starts again at 1).
    pub id: u64,
    /// When it was found (milliseconds since the epoch).
    pub at_ms: u64,
    /// How late the runtime was when it was found, in milliseconds.
    pub late_ms: u64,
    pub kind: StallKind,
    /// What held the runtime: the task of the longest-held poll (its spawn name: a hub service, a method, an
    /// extension's call), `unnamed` for a hold no task names, `machine` for the machine's lateness.
    pub owner: String,
    /// The watchdog's line: each held thread with its task, time and kernel wait, then the judge's reason.
    pub summary: String,
    pub state: StallState,
}

/// What the judge said of a stall.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StallKind {
    /// The hub's own code held a worker.
    Held,
    /// Late, and nothing that the evidence shows explains it.
    Unexplained,
    /// The machine did not run the hub's threads (or the disk was loaded): told once, with no end.
    Machine,
}

/// Where a stall is now. Each state carries its reason.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum StallState {
    /// The runtime is still held.
    Going,
    /// The runtime ran again after LASTED_MS.
    Ended { lasted_ms: u64 },
    /// The hub stopped while the runtime was held.
    HubStopped,
    /// A machine's lateness: told once, nothing to end.
    Told,
}

/// `browser/check`: what a throwaway browser session did (the doctor's smoke run).  `browser` is the program found
/// (`{path, kind, version, source}`); `start_ms` the time from the start to the first answer; `peak_bytes` the
/// scope's peak memory where a user systemd answers; `sys_missed` that the browser's stderr named a `/sys/` path (a
/// read the layer does not allow); `why` what stopped it, and `at` when it ran (RFC 3339, UTC).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BrowserCheckResult {
    pub ok: bool,
    pub browser: Option<Value>,
    pub start_ms: u64,
    pub peak_bytes: Option<u64>,
    pub sys_missed: bool,
    pub screenshot_bytes: u64,
    pub why: Option<String>,
    pub at: String,
}

/// `browser/found`: the browser an agent session of this hub gets now, the answer of the one lookup (`kanna::resolve`) over
/// the hub's own shell environment (the login shell's `PATH` first). `found` is `{path, kind, version, source}`; with none,
/// `fix` says what to do. The doctor and `drgnx browser list` ask this, since only the hub knows that environment.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BrowserFoundResult {
    pub found: Option<Value>,
    pub fix: Option<String>,
}

/// The refusals the hub counted, and the last ones (method, code, class, path; never params).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Refusals {
    pub count: u64,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub last: Vec<Value>,
}

/// Whether the front's writer can write work.db: a file of this schema the hub made (`not-ready` while it cannot be
/// opened or after it failed; a file of another schema is deleted and made again at start, never opened).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum WriterState {
    Ready,
    NotReady,
}

/// One store file's end at open (`urdr::schema::Outcome`), for the doctor and the editor's notices.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StoreOutcome {
    /// The file kind (`work.db`, `runtime.db`, `streams/streams.db`).
    pub file: String,
    /// `migrated`, `rebuilt` or `refused`.
    pub outcome: String,
    /// The number the file had (none: unreadable).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<u64>,
    /// The number this binary makes.
    pub to: u64,
    /// Why, for a rebuilt or refused file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// The folder of the backup made first (none for a derived store, or a refusal).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup: Option<String>,
}

/// work.db as the front's writer has it.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct StoreStatus {
    /// `meta.schema` at the last look (0: no file).
    pub schema: u64,
    pub writer: WriterState,
    /// The transactions the front's methods committed since the hub started.
    pub writes: u64,
    /// This incarnation of the file (`meta.instance`, made with it): a file made again after a reset has another, so a
    /// subscriber resyncs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<String>,
    /// What the file was made again from (`meta.rebuilt`, JSON with the old number and the reason): the schema manager
    /// backed it up and made it again, and the records are imported again. None for a file that was not rebuilt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rebuilt: Option<String>,
    /// The records that no fact places in a project, counted by kind now (JSON): no agent sees them.  None while there
    /// are none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unplaced: Option<String>,
    /// Why work.db is not ready and will not be until the user acts (a refused file: the text names the fix).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_ready: Option<String>,
    /// What the schema manager did to each store file this hub opened and did not find current.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stores: Vec<StoreOutcome>,
    /// Why the file could not be made (it is not tried again until the hub restarts).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<String>,
    /// The size of `work.db-wal` (0 without one).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wal_bytes: Option<u64>,
    /// The newest backup copy (Task 17's daily ones).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_backup: Option<String>,
    /// Whether that copy passed its check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_ok: Option<bool>,
    /// The graph writer's batches (group commits) since the hub started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batches: Option<u64>,
    /// Keyed requests answered from their stored first answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replays: Option<u64>,
    /// The read pool's connections in use now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readers: Option<u64>,
    /// The start's give-back of free space, a step of the open before the store was served (none: nothing to give back).
    /// A slow start says why here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gave_back: Option<GaveBack>,
}

/// What the start's give-back of free space did.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GaveBack {
    /// The free bytes the file held, which went back to the disk.
    pub bytes: u64,
    /// How long the step took, in milliseconds.
    pub ms: f64,
}

/// The coordination tools the front serves: the sessions' sockets, and the outside bridges connected now.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpStatus {
    pub sessions: u64,
    pub outside: u64,
}

/// The hub's status: its identity and protocol, then the front's parts.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct HubStatus {
    pub pid: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub socket: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proto: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proto_min: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub records: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drgnx_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<u64>,
    /// The front's writer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<StoreStatus>,
    /// The front's MCP hosting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp: Option<McpStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<Runtime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusals: Option<Refusals>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_agents: Option<String>,
    /// The gateway the front serves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<GatewayStatus>,
    /// The gateway's port (the hub also says it as `gateway.port`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway_port: Option<u64>,
    /// The gateway's registrations (the hub also says it as `gateway.registrations`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registrations: Option<u64>,
    /// What the hub read of `settings.toml` and the shipped defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<SettingsStatus>,
    /// The sessions in a turn, or with a closed step still to be written (what `ratatoskr update` waits for); empty
    /// when none is.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub busy: Vec<String>,
    /// The run this hub records or replays (`DRGNX_RECORD`, `DRGNX_REPLAY`); absent for a hub that does neither.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recording: Option<RecordingStatus>,
    /// Hrafn's file watches: what is watched and which projects run unwatched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watch: Option<WatchStatus>,
    /// The pressure of the stores whose thread has said it moved: the newest `store-pressure/*` fact of each, read from
    /// the change bus (each store thread is the one publisher of its own). A store whose pressure never left `normal`
    /// is not listed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pressure: Vec<StorePressure>,
    /// The pressure of the disks, as every store on a disk shares it (`urdr::disk`): the newest `disk-pressure/*` fact of
    /// each, read from the change bus (each disk is the one publisher of its own), with the store whose level holds it.
    /// A disk whose pressure never left `normal` is not listed. Producers wait on this state, not on a store's own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disk_pressure: Vec<DiskPressure>,
    /// The stores whose read lane has reads that hold their snapshot past `urdr::readers::READER_LIMIT` (30 s): the
    /// newest `store-readers/*` fact of each, read from the change bus (each lane is the one publisher of its own). A store
    /// with no such read is not listed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub held_readers: Vec<StoreReaders>,
    /// The parts that are down or reduced and still answer (`runners/local`, `search/embed`); empty when every part
    /// works as it should. Read from each part's own state when asked, never kept here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub degraded: Vec<Degraded>,
    /// The user's deny-list while its file has a problem: the search is stopped, or the user bypasses it
    /// (`search/bypass-deny`). Absent while the file is right.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deny_list: Option<super::search::DenyListStatus>,
    /// The embedder, for a client with no project open (the start page), from the hub's start, the same whatever path
    /// serves `status`: `none` (no engine runs here, and `why`: no GPU is visible and the CPU is not chosen), `waiting`
    /// (the engine would run and cannot yet, and `why`: not installed, a driver that does not answer), `planned` (the
    /// GPU, or by the user's choice the CPU, the engine will run on: what the machine offers, the reading `doctor`'s
    /// `vendors` come from) and `running` (the device a built-in worker said it runs on, as `search/status`'s `worker`
    /// has it, or the planned device once the engine's pool is up). Absent only in the first moments of the hub, before
    /// the machine's GPUs are read. The indexer never falls back to the CPU silently: a machine without a GPU says so
    /// here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedder: Option<EmbedderStatus>,
}

/// What the embedder's state is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum EmbedderState {
    None,
    Waiting,
    Planned,
    Running,
}

/// The embedder with no project named.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EmbedderStatus {
    pub state: EmbedderState,
    /// The device, for `planned` and `running`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<super::search::Device>,
    /// Why, for `none` and `waiting`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// Set when a lost GPU sent the work to the CPU path: the reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback: Option<String>,
}

/// A part of the hub that is down or reduced and still answers: its state, never a silent fallback. A part with no row
/// here works as it should.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Degraded {
    /// The part: `runners` (every job, on every machine), `runners/local` (this machine's job admission), `search` (its
    /// process), `search/embed` (the built-in embedder).
    pub part: String,
    /// `down` (the job store did not open, or it ended while the hub ran; the search's process does not answer),`probe-down` or `probe-missing` (jobs admitted by count), `jobs-off` (the user switched this machine's jobs off),
    /// `account-taken` (another runner has this machine's account, so this hub's own runner is off), `cpu-fallback` (the
    /// embedder lost its GPU).
    pub kind: String,
    /// The reason in words.
    pub why: String,
}

/// One store thread's pressure (`urdr::pressure`): the state its thread judged from its own commits, and when.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StorePressure {
    /// The store's file, with its folder (`code/ab12.db`).
    pub store: String,
    /// `normal`, `elevated` or `saturated`.
    pub state: String,
    /// The reason in words, with its number (none for `normal`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// Seconds since the thread last measured (none: it has not yet). A reading past a minute is no evidence of the disk
    /// now: producers no longer wait on it. `search/status` gives it, from the thread's own reading.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen_ago_s: Option<u64>,
    /// Seconds since the state was entered, as the fact on the bus says it (`hub/status`, `doctor`): the bus carries
    /// the moves of the state, so this is the age of the move, not of the last measurement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_s: Option<u64>,
}

/// The hub's pressure facts: the newest `store-pressure/*` change of each store, from the bus.
pub const PRESSURE_FACTS: &str = "store-pressure/";

/// One disk's pressure (`urdr::disk`): the one state that every store on the disk shares.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiskPressure {
    /// The disk's device id, as text.
    pub disk: String,
    /// `normal`, `elevated` or `saturated`.
    pub state: String,
    /// The store whose own level holds the disk (`code/ab12.db`); none for `normal`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_by: Option<String>,
    /// That store's reason in words, with its number (none for `normal`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// Seconds since the state was entered, as the fact on the bus says it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_s: Option<u64>,
}

/// The hub's disk facts: the newest `disk-pressure/*` change of each disk, from the bus.
pub const DISK_FACTS: &str = "disk-pressure/";

impl DiskPressure {
    /// The entry the fact CHANGE says, at the time of day NOW_MS (milliseconds since the epoch); none for another change.
    pub fn from_change(change: &straumr::Change, now_ms: u64) -> Option<DiskPressure> {
        match &change.delta {
            straumr::Delta::DiskPressure {
                disk,
                state,
                held_by,
                why,
                at_ms,
            } => Some(DiskPressure {
                disk: disk.clone(),
                state: state.clone(),
                held_by: held_by.clone(),
                why: why.clone(),
                since_s: Some(now_ms.saturating_sub(*at_ms) / 1000),
            }),
            _ => None,
        }
    }
}

/// One store's reads that hold their snapshot too long (`urdr::readers`): a checkpoint cannot copy the log back past them.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct StoreReaders {
    /// The store's file, with its folder (`code/ab12.db`).
    pub store: String,
    /// The reads, the oldest first: at most `urdr::readers::NAMED_MAX` (64) of them; the lane names the oldest and counts
    /// the rest in `more`.
    pub readers: Vec<HeldReader>,
    /// How many more reads hold their snapshot and are not named (none past the bound: zero is left out).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub more: u64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// One read that holds its snapshot.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HeldReader {
    /// The code line that asked for the read (`file.rs:12`).
    pub label: String,
    /// Seconds the read has run, at the time asked.
    pub held_s: u64,
}

/// The hub's held-reader facts: the newest `store-readers/*` change of each store, from the bus.
pub const READERS_FACTS: &str = "store-readers/";

impl StoreReaders {
    /// The entry the fact CHANGE says, at the time of day NOW_MS (milliseconds since the epoch); none for another change,
    /// and none for a list that is empty (the last read ended).
    pub fn from_change(change: &straumr::Change, now_ms: u64) -> Option<StoreReaders> {
        match &change.delta {
            straumr::Delta::Readers { store, held, more } if !held.is_empty() => {
                Some(StoreReaders {
                    store: store.clone(),
                    more: *more,
                    readers: held
                        .iter()
                        .map(|r| HeldReader {
                            label: r.label.clone(),
                            held_s: now_ms.saturating_sub(r.since_ms) / 1000,
                        })
                        .collect(),
                })
            }
            _ => None,
        }
    }
}

impl StorePressure {
    /// The entry the fact CHANGE says, at the time of day NOW_MS (milliseconds since the epoch); none for another change.
    pub fn from_change(change: &straumr::Change, now_ms: u64) -> Option<StorePressure> {
        match &change.delta {
            straumr::Delta::Pressure {
                store,
                state,
                why,
                at_ms,
            } => Some(StorePressure {
                store: store.clone(),
                state: state.clone(),
                why: why.clone(),
                seen_ago_s: None,
                since_s: Some(now_ms.saturating_sub(*at_ms) / 1000),
            }),
            _ => None,
        }
    }
}

/// `status.watch`: the inotify budget and each open project's watches.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct WatchStatus {
    /// `fs.inotify.max_user_watches` (none off Linux or when unreadable).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_user_watches: Option<u64>,
    pub projects: Vec<ProjectWatch>,
}

/// One project's file watches.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectWatch {
    pub root: String,
    /// Directories under watch.
    pub watched: u64,
    /// Why the project runs unwatched (the watch budget is spent, or the watcher could not start); none: it is watched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Whether a hub records its run or replays one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum RecordingMode {
    Record,
    Replay,
}

/// `status.recording`: the mode and the run's directory.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RecordingStatus {
    pub mode: RecordingMode,
    pub dir: String,
}

/// Whether `settings.toml` read (`ok`, also when there is none) or not (`failed`: the agents' settings use the shipped
/// defaults, the others their last good values).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SettingsFileState {
    Ok,
    Failed,
}

/// `status.settings`: the file's state, the problems of the runtime settings (each a `notice`), and how many
/// providers and agent profiles the hub has (the presets and built-in profiles count, with no editor too).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SettingsStatus {
    pub file: SettingsFileState,
    pub problems: u64,
    pub presets: u64,
    pub profiles: u64,
}

/// The gateway the front serves: its loopback port (none until it listens), the registrations held, and what it
/// carried since the hub started (requests answered, those that failed, fallbacks, request and answer bytes); the
/// provider table's size, the ids whose key the hub holds (never a key) and the clear-text warnings.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct GatewayStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u64>,
    pub registrations: u64,
    pub requests: u64,
    /// Requests whose provider answered 4xx or 5xx, or none at all.
    pub errors: u64,
    pub fallbacks: u64,
    pub bytes_in: u64,
    pub bytes_out: u64,
    pub providers: u64,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub keys_held: Vec<String>,
    /// Why this hub refuses keys (it could not keep other processes out of its memory); absent when it takes them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keys_refused: Option<String>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub warnings: Vec<ProviderWarning>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct EventsSinceParams {
    /// The events after this id (default 0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<u64>,
    /// At most this many (default 200, at most 1000).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(max = 1000))]
    pub limit: Option<u64>,
}

/// One row of the store's event log; `data` is the stored JSON object, absent when there is none.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EventRow {
    pub id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Map<String, Value>>,
}

/// Events oldest first: those after `since`, up to `last`.  `events/since`'s answer and the `events` event.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EventsPage {
    pub since: u64,
    pub last: u64,
    #[serde(default, deserialize_with = "null_as_empty")]
    #[schemars(length(max = 1000))]
    pub events: Vec<EventRow>,
    /// `true` when the log has events after `last`: the client reads again with `since` = `last`.  The cursor of this
    /// method is `since` and `last`, so it has no `cursor` and `next` of the shared page.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub more: bool,
    /// `true` when the retention removed events after `since`: the client reads the log again from 0 (retention, hub
    /// supervisor design S4). Absent when its cursor is whole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resync: Option<bool>,
}

/// One variable from the user's login shell.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct EnvVar {
    pub name: EnvName,
    pub value: Bounded<String, 32768>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct EnvSetParams {
    /// At most 16; the `{NAME: value}` object form is refused.
    pub env: Bounded<Vec<EnvVar>, 16>,
}

/// The variables whose value is a `:`-separated list of directories.
pub const DIR_LISTS: [&str; 3] = ["PATH", "MANPATH", "INFOPATH"];

/// Whether NAME is never taken from a login shell: uppercased it contains `KEY`, `TOKEN`, `SECRET`, `PASSWORD`,
/// `PASSPHRASE` or `CREDENTIAL` (keys come from the keyring).  A provider's own key variable is refused too; the
/// hub knows those from its settings.
pub fn refused_env_name(name: &str) -> bool {
    let up = name.to_uppercase();
    [
        "KEY",
        "TOKEN",
        "SECRET",
        "PASSWORD",
        "PASSPHRASE",
        "CREDENTIAL",
    ]
    .iter()
    .any(|w| up.contains(w))
}

/// `PATH`, `MANPATH` and `INFOPATH` must be `:`-separated absolute directories (SB-T12-7): no empty, relative, `~`
/// or remote entry.
fn check_env(p: &EnvSetParams) -> Result<(), Error> {
    for (i, var) in p.env.iter().enumerate() {
        if DIR_LISTS.contains(&var.name.as_str())
            && !var
                .value
                .split(':')
                .all(|d| d.starts_with('/') && !d.contains('\0'))
        {
            return Err(Error::new(
                ErrorCode::InvalidParams,
                format!(
                    "{} is a `:`-separated list of absolute directories",
                    var.name.as_str()
                ),
            )
            .with_path(format!("env[{i}].value")));
        }
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct EnvSetResult {
    /// The names the hub allowed and applied.
    #[serde(default, deserialize_with = "null_as_empty")]
    pub applied: Vec<String>,
}

pub(crate) fn methods() -> Vec<Method> {
    vec![
        method!(
            "hello", Hello(HelloParams) -> HelloReply,
            size: Small,
            classes: [User, Agent, Service], writes: false, program: Free,
            doc: "a connection's first line: versions, and the proofs that make it a user connection",
        ),
        method!(
            "ping", Ping(Empty) -> PingResult,
            size: Small,
            classes: [User, Agent, Service], writes: false, program: Free,
            doc: "the hub's pid",
        ),
        method!(
            "status", Status(Empty) -> HubStatus,
            size: Small,
            classes: [User, Agent, Service], writes: false, program: Free,
            doc: "the hub's state: versions, refusals, read-only, the gateway",
        ),
        method!(
            "browser/check", BrowserCheck(Empty) -> BrowserCheckResult,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "runs a throwaway browser session (a screenshot of a data: page) and caches the result for the doctor",
        ),
        method!(
            "browser/found", BrowserFound(Empty) -> BrowserFoundResult,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "the browser an agent session gets now, looked up over the hub's own shell environment (the doctor and `browser list` ask it)",
        ),
        method!(
            "restart", Restart(Empty) -> bool,
            size: Small,
            classes: [User], writes: false, program: Asks,
            doc: "answers true, then the hub exits 75 for its supervisor to start it again",
        ),
        method!(
            "shutdown", Shutdown(Empty) -> bool,
            size: Small,
            classes: [User], writes: false, program: Asks,
            doc: "answers true, then the hub exits",
        ),
        method!(
            "subscribe", Subscribe(Empty) -> bool,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "this connection receives the events from now on",
        ),
        method!(
            "events/since", EventsSince(EventsSinceParams) -> EventsPage,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "the event log after since (0), oldest first, at most limit (200; at most 1000)",
        ),
        method!(
            "env/set", EnvSet(EnvSetParams) -> EnvSetResult,
            size: Small,
            classes: [User], writes: false, program: Never,
            doc: "Emacs-era, re-decide at B1: the user's login-shell variables the hub allows (never a key), for the agents and jobs it starts next",
            check: check_env,
        ),
        method!(
            "stalls/list", StallsList(Empty) -> StallsList,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "the hub's last stalls (at most 64), the newest first: when, how late, what held the runtime (its owner and the watchdog's line) and whether it ended; the bus store `stalls` names the rows each change wrote",
        ),
    ]
}

#[cfg(test)]
mod pressure_tests {
    //! test-pattern: pure (no store, no clock, no process): the hub status entry a pressure fact on the bus makes.
    use super::*;

    /// A pressure fact makes one entry, with the age of the move at the time asked; a change of another kind makes none.
    #[test]
    fn a_pressure_fact_is_one_entry_with_the_age_of_its_move() {
        let fact = straumr::Change::new(
            straumr::StoreId::from("store-pressure/code/ab.db"),
            "i1".into(),
            3,
            None,
            straumr::Delta::Pressure {
                store: "code/ab.db".into(),
                state: "saturated".into(),
                why: Some("the WAL holds 80 MiB".into()),
                at_ms: 10_000,
            },
        );
        let got = StorePressure::from_change(&fact, 52_500).unwrap();
        assert_eq!(got.store, "code/ab.db");
        assert_eq!(got.state, "saturated");
        assert_eq!(got.why.as_deref(), Some("the WAL holds 80 MiB"));
        assert_eq!((got.since_s, got.seen_ago_s), (Some(42), None));
        let other = straumr::Change::new(
            straumr::StoreId::from("docs"),
            "i1".into(),
            1,
            None,
            straumr::Delta::Snapshot,
        );
        assert!(StorePressure::from_change(&other, 0).is_none());
        assert!(fact.store.as_str().starts_with(PRESSURE_FACTS));
    }
}

#[cfg(test)]
mod status_fields_tests {
    //! test-pattern: table
    use super::*;

    /// The top-level fields of `status` in the installed release (build 4804211086). Its `update` refuses a `status` with
    /// a field that it does not know, and then rolls the new build back. So a new field needs a release whose update
    /// accepts it first (this one does); when that release is the installed one, this test can go.
    const INSTALLED: &str = "pid socket started proto proto_min records drgnx_version schema store mcp runtime \
        refusals job_agents gateway gateway_port registrations settings busy recording watch pressure disk_pressure \
        held_readers degraded deny_list embedder";

    #[test]
    fn a_status_has_no_field_that_the_installed_update_refuses() {
        let schema = serde_json::to_value(schemars::schema_for!(HubStatus)).unwrap();
        let fields = schema["properties"].as_object().expect("the fields");
        let new: Vec<&String> = fields
            .keys()
            .filter(|f| !INSTALLED.split_whitespace().any(|i| i == f.as_str()))
            .collect();
        assert!(new.is_empty(), "{new:?}");
        assert!(fields.len() > 20, "{}", fields.len());
    }
}

#[cfg(test)]
mod readers_tests {
    //! test-pattern: pure (no store, no clock, no process): the hub status entry a held-readers fact on the bus makes.
    use super::*;

    fn fact(held: Vec<straumr::HeldRead>) -> straumr::Change {
        straumr::Change::new(
            straumr::StoreId::from("store-readers/code/ab.db"),
            "i1".into(),
            2,
            None,
            straumr::Delta::Readers {
                store: "code/ab.db".into(),
                held,
                more: 3,
            },
        )
    }

    /// A fact makes one entry with the age of each read at the time asked; an empty list (the last read ended) makes none.
    #[test]
    fn a_readers_fact_is_one_entry_and_an_empty_list_is_none() {
        let named = fact(vec![straumr::HeldRead {
            label: "a.rs:7".into(),
            since_ms: 10_000,
        }]);
        let got = StoreReaders::from_change(&named, 52_500).unwrap();
        assert_eq!(got.store, "code/ab.db");
        assert_eq!(got.more, 3, "the reads past the bound are counted");
        assert_eq!(
            got.readers,
            vec![HeldReader {
                label: "a.rs:7".into(),
                held_s: 42
            }]
        );
        assert!(StoreReaders::from_change(&fact(vec![]), 52_500).is_none());
        assert!(named.store.as_str().starts_with(READERS_FACTS));
    }
}
