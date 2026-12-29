//! The calls and events between the jobs service and its hub, on the service link (`runstav::service`). Each method
//! name and the params and answer of its line are here once, for both sides.
//!
//! A row that asks or writes for a caller names the call with [`Handle`]: the id of the forwarded request on the link.
//! The hub finds the caller in its own record of that request and takes no caller from the service.
//!
//! An answer can reach the service before an event that the hub sent ahead of it. So an answer that depends on state
//! that the service follows carries the generation of that state, and the service waits for it, with a bound.

use crate::exec::hostgrants::{CardRead, Posted};
use crate::host::{Facts, Verdict};
use norn::write::exec::{ExecEnd, ExecNew};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::PathBuf;

/// The call that the hub forwarded and that is still open.
pub type Handle = u64;

/// The calls of the service into the hub.
pub mod hub {
    /// The items of one of the hub's disk sources ([`super::DiskAsk`]), a part at a time ([`super::DiskPart`]).
    pub const DISK_ITEMS: &str = "jobs-port/disk-items";
    /// The ids of its items that are in use now.
    pub const DISK_ACTIVE: &str = "jobs-port/disk-active";
    /// Which of these items the source keeps ([`super::DiskIds`]).
    pub const DISK_LIVE: &str = "jobs-port/disk-live";
    /// Removes these items, at most [`super::DISK_GROUP`]: the hub looks again at each before it goes
    /// ([`super::DiskRemoved`]).
    pub const DISK_REMOVE: &str = "jobs-port/disk-remove";
    pub const WORKTREE: &str = "jobs-port/worktree";
    pub const JUDGE: &str = "jobs-port/judge";
    pub const KEYS_PROTECTED: &str = "jobs-port/keys-protected";
    pub const KEY_ENV_NAMES: &str = "jobs-port/key-env-names";
    pub const PUSH_REFUSAL: &str = "jobs-port/push-refusal";
    pub const PROJECT_NAMES: &str = "jobs-port/project-names";
    pub const LOCAL_SEND_MODE: &str = "jobs-port/local-send-mode";
    pub const SET_SEND_MODE: &str = "jobs-port/set-send-mode";
    /// Writes a machine's reserve keys ([`super::ReserveWrite`]); answers the generation of the settings that hold them.
    pub const RESERVE_WRITE: &str = "jobs-port/reserve-write";
    pub const CHECKS_SHOWN: &str = "jobs-port/checks-shown";
    pub const CONTAINER_CAPS: &str = "jobs-port/container-caps";
    pub const KEY_AUDIT: &str = "jobs-port/key-audit";
    pub const RUNNERS_CHANGED: &str = "jobs-port/runners-changed";
    pub const RUNNERS_CURSOR: &str = "jobs-port/runners-cursor";
    /// The job's record in the hub's work graph starts; the answer is its entity's id.
    pub const WORK_STARTED: &str = "jobs-port/work-started";
    /// The record ends. The hub takes the same end a second time without a second wake, so the service keeps the end in
    /// its outbox until this is answered.
    pub const WORK_ENDED: &str = "jobs-port/work-ended";
    pub const SESSIONS_READ: &str = "jobs-port/sessions-read";
    pub const SESSIONS_KEEP: &str = "jobs-port/sessions-keep";
    /// A part of one file of a record, before [`HISTORY_RECORD`]: a patch's files can be larger than a line.
    pub const HISTORY_PART: &str = "jobs-port/history-part";
    pub const HISTORY_RECORD: &str = "jobs-port/history-record";
    pub const HISTORY_HELD: &str = "jobs-port/history-held";
    pub const CARD_OPEN: &str = "jobs-port/card-open";
    pub const CARD_POST: &str = "jobs-port/card-post";
    pub const CARD_READ: &str = "jobs-port/card-read";
    pub const CARD_CLOSE: &str = "jobs-port/card-close";
    pub const SECRET_LEASE: &str = "jobs-port/secret-lease";
    /// The project table of `work.db` ([`crate::runners::projects::ProjectTable`]; [`super::ProjectAt`],
    /// [`super::ProjectRegister`]). Each but [`PROJECTS`] can write.
    pub const PROJECTS: &str = "jobs-port/projects";
    pub const PROJECT_IDENTIFY: &str = "jobs-port/project-identify";
    pub const PROJECT_REGISTER: &str = "jobs-port/project-register";
    pub const PROJECT_PLACE: &str = "jobs-port/project-place";
    pub const PROJECT_FORGET: &str = "jobs-port/project-forget";
    /// The runner records of `work.db`: the registry's store ([`super::RunnerPut`], [`super::RunnerName`]).
    pub const RUNNER_ROWS: &str = "jobs-port/runner-rows";
    pub const RUNNER_PUT: &str = "jobs-port/runner-put";
    pub const RUNNER_REMOVE: &str = "jobs-port/runner-remove";
    /// A key was sent or used: its row in the graph's audit ([`runstav::methods::runners::AuditRow`]).
    pub const KEY_AUDIT_WRITE: &str = "jobs-port/key-audit-write";
    /// A check ended ([`runstav::methods::runners::CheckEnded`]). The answer says that the hub has recorded it; until
    /// then the service keeps the end in its outbox, and asks again when it starts. The hub takes the same end a second
    /// time with no second record.
    pub const CHECK_ENDED: &str = "jobs-port/check-ended";
}

/// The calls of the hub into the service, beside the client rows that it forwards.
pub mod service {
    /// A job runs in a folder.
    pub const BUSY_IN: &str = "jobs-port/busy-in";
}

/// The events of the service to the hub.
pub mod service_events {
    /// An event for one editor connection ([`super::Tell`]).
    pub const TELL: &str = "jobs-port/tell";
    /// An event for each connection that listens ([`super::Broadcast`]).
    pub const BROADCAST: &str = "jobs-port/broadcast";
}

/// The events of the hub to the service.
pub mod hub_events {
    /// A card of job [`super::CardChanged::job`] has a new answer.
    pub const CARD_CHANGED: &str = "jobs-port/card-changed";
    /// A client's connection has closed ([`super::ConnClosed`]): what it followed ends.
    pub const CONN_CLOSED: &str = "jobs-port/conn-closed";
}

/// The connection that closed ([`hub_events::CONN_CLOSED`]). The hub gives an id once in its life.
#[derive(Debug, Serialize, Deserialize)]
pub struct ConnClosed {
    pub conn: u64,
}

/// Whether a job runs in the folder `top` ([`service::BUSY_IN`]).
#[derive(Debug, Serialize, Deserialize)]
pub struct BusyIn {
    pub top: PathBuf,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Of {
    pub call: Handle,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Judge {
    pub call: Handle,
    pub action: norn::matrix::Action,
    pub facts: Facts,
}

pub type Judged = Verdict;

#[derive(Debug, Serialize, Deserialize)]
pub struct PushRefusal {
    pub argv: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ProjectNames {
    pub cwd: PathBuf,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ProjectAt {
    pub dir: PathBuf,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ProjectForget {
    pub id: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ProjectRegister {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct LocalSendMode {
    pub at: PathBuf,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SetSendMode {
    pub call: Handle,
    pub folders: Vec<PathBuf>,
    pub mode: String,
}

/// The edit of MACHINE's reserve keys in the user's settings.
#[derive(Debug, Serialize, Deserialize)]
pub struct ReserveWrite {
    pub machine: String,
    pub edit: crate::runners::registry::ReserveEdit,
}

/// Who set the mode, and the generation of the settings that hold it.
#[derive(Debug, Serialize, Deserialize)]
pub struct SendModeSet {
    pub by: String,
    pub settings: u64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RunnersChanged {
    pub runners: Vec<runstav::methods::runners::Runner>,
}

#[cfg(all(unix, not(target_os = "android")))]
#[derive(Debug, Serialize, Deserialize)]
pub struct RunnerPut {
    pub record: crate::runners::registry::Record,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RunnerName {
    pub name: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct WorkStarted {
    pub new: ExecNew,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct WorkEnded {
    pub entity: String,
    pub end: ExecEnd,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SessionsKeep {
    pub sid: String,
    pub machine: String,
}

/// Bytes of the file FILE of the record RECORD, after those that came before.
#[derive(Debug, Serialize, Deserialize)]
pub struct HistoryPart {
    pub record: u64,
    pub file: u32,
    pub bytes: Vec<u8>,
}

/// The writes of an applied patch, recorded as one version before the service makes them. The bytes of each file that
/// is not removed came in [`HistoryPart`]s of this record.
#[derive(Debug, Serialize, Deserialize)]
pub struct HistoryRecord {
    pub record: u64,
    pub tree: PathBuf,
    pub files: Vec<HistoryFile>,
    pub session: Option<String>,
    pub runner: String,
    pub at: f64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct HistoryFile {
    pub path: String,
    /// The bytes it has after the write; none: it is removed.
    pub size: Option<u64>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct HistoryHeld {
    pub sid: String,
    pub job: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct CardOpen {
    pub job: String,
    pub sid: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct CardPost {
    pub job: String,
    /// `host.drgnx.internal:PORT`, the text of a [`gleipnir::net::host::Target`].
    pub target: String,
}

pub type CardPosted = Posted;

#[derive(Debug, Serialize, Deserialize)]
pub struct CardAsk {
    pub job: String,
    pub open: Vec<i64>,
}

pub type CardState = Option<CardRead>;

#[derive(Debug, Serialize, Deserialize)]
pub struct CardJob {
    pub job: String,
}

pub type CardChanged = CardJob;

/// One key for one job.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SecretLease {
    pub job: String,
    pub name: String,
    pub purpose: runstav::methods::runners::KeyPurpose,
}

/// What [`hub::SECRET_LEASE`] asks. The job and its project are what the service says: the jobs are the service's, so the
/// hub checks neither.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseAsk {
    pub lease: SecretLease,
    /// None: the job's tree is in no registered project.
    pub project: Option<String>,
}

/// The hub's answer to a [`LeaseAsk`], made from the key names of `generation` ([`KeyNames`]). It has no `Debug`, and
/// a link line never shows it.
#[derive(Serialize, Deserialize)]
pub struct Leased {
    pub generation: u64,
    pub answer: Lease,
}

/// The value, or why the hub does not give it.
#[derive(Serialize, Deserialize)]
pub enum Lease {
    Value(String),
    Refused(String),
}

/// The names of the job keys, never a value ([`KEY_NAMES`]). A new `generation` also says that a value can be another
/// one: what was leased before it is no longer good.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyNames {
    pub generation: u64,
    /// The keys that the hub holds.
    pub held: BTreeSet<String>,
    /// `runners.job-keys`.
    pub listed: BTreeSet<String>,
}

/// The feed of [`KeyNames`]: a line before the service runs, and an event at each change.
pub const KEY_NAMES: &str = "jobs-port/key-names";

/// The feed of [`ShellVars`]: a line before the service runs, and an event at each change. The service's queue waits
/// for the first one.
pub const SHELL_ENV: &str = "jobs-port/shell-env";

/// The environment that a job starts with, as the hub has it now, and the providers' key variables, which are not in it
/// and which no job or project may add. No `Debug`: the values can hold secrets.
#[derive(Serialize, Deserialize)]
pub struct ShellVars {
    pub generation: u64,
    pub vars: Vec<(String, String)>,
    pub key_envs: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Tell {
    pub conn: u64,
    pub event: String,
    pub data: Value,
    pub lossy: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Broadcast {
    pub event: String,
    pub data: Value,
}

/// What the hub asks the jobs service for its own work (the client rows that it forwards are not here). Each call has
/// the link's bound; no answer is `unavailable`, never "no job".
pub mod calls {
    use runstav::methods::exec::{StartParams, Started};
    use serde::{Deserialize, Serialize};
    use std::path::PathBuf;

    pub const GET: &str = "jobs-port/job-get";
    pub const DONE: &str = "jobs-port/job-done";
    /// The jobs that wait or run, each with its row. No call asks for every job: the answer would grow with the store and
    /// pass the link's line limit.
    pub const LIVE: &str = "jobs-port/job-live";
    /// The ended jobs that a session started, as (id, session), by id, [`ENDED_PAGE`] at most, and whether more follow.
    pub const ENDED: &str = "jobs-port/job-ended";
    /// The most jobs one answer of [`ENDED`] has.
    pub const ENDED_PAGE: usize = 1000;
    pub const STOP: &str = "jobs-port/job-stop";
    pub const PROCESS_GONE: &str = "jobs-port/job-process-gone";
    pub const BUSY_IN_TREE: &str = "jobs-port/busy-in-tree";
    pub const SETTLED: &str = "jobs-port/job-settled";
    pub const OWED_ENDS: &str = "jobs-port/owed-ends";
    pub const SLOTS: &str = "jobs-port/slots";
    pub const LOG_HEAD: &str = "jobs-port/job-log-head";
    pub const MOVED: &str = "jobs-port/job-moved";
    pub const EVIDENCE: &str = "jobs-port/job-evidence";
    pub const NO_EVIDENCE: &str = "jobs-port/job-no-evidence";
    pub const META: &str = "jobs-port/job-meta";
    pub const PREFER: &str = "jobs-port/prefer";
    pub const MOVE: &str = "jobs-port/job-move";
    pub const RESTART_ON: &str = "jobs-port/job-restart-on";
    /// The hub's own start of a sealed job, made with a call of the hub so that the gate can be asked.
    pub const START_SEALED: &str = "jobs-port/start-sealed";
    /// The start of a debug job ([`super::DebugStart`]), made with a call of the hub so that the gate can be asked; the
    /// answer is [`runstav::methods::runners::CheckStarted`].
    pub const DEBUG_START: &str = "jobs-port/debug-start";

    /// What `status` says of the jobs ([`Status`]).
    pub const STATUS: &str = "jobs-port/status";

    /// The jobs that a restart would cut short (`job:ID`), and the parts of the runners that are reduced.
    #[derive(Debug, Serialize, Deserialize)]
    pub struct Status {
        pub busy: Vec<String>,
        pub degraded: Vec<runstav::methods::hub::Degraded>,
    }

    /// The request of a job by its id.
    #[derive(Debug, Serialize, Deserialize)]
    pub struct Id {
        pub id: String,
    }

    #[derive(Debug, Serialize, Deserialize)]
    pub struct Top {
        pub top: PathBuf,
    }

    /// The request of the page of [`ENDED`] after the job AFTER (none: the first page).
    #[derive(Debug, Serialize, Deserialize)]
    pub struct After {
        pub after: Option<String>,
    }

    #[derive(Debug, Serialize, Deserialize)]
    pub struct EvidenceOf {
        pub id: String,
        pub task: String,
    }

    #[derive(Debug, Serialize, Deserialize)]
    pub struct Prefer {
        pub session: String,
        pub machine: String,
    }

    #[derive(Debug, Serialize, Deserialize)]
    pub struct On {
        pub id: String,
        pub machine: String,
        pub by: String,
    }

    #[derive(Debug, Serialize, Deserialize)]
    pub struct Slots {
        pub total: usize,
        pub free: usize,
    }

    #[derive(Debug, Serialize, Deserialize)]
    pub struct MovedTree {
        pub files: Vec<String>,
        pub facts: vordr::facts::Facts,
    }

    #[derive(Debug, Serialize, Deserialize)]
    pub struct JobMeta {
        pub cwd: String,
        pub argv: Vec<String>,
        pub kind: String,
        pub image: Option<String>,
    }

    /// What a move did ([`crate::runners::queue::Moved`]).
    #[derive(Debug, Serialize, Deserialize)]
    pub enum Moved {
        Requeued,
        Same,
        Running(String),
    }

    /// A sealed job ([`START_SEALED`]). The service answers a second request with the same `req` with the first outcome,
    /// also after it started again.
    #[derive(Debug, Serialize, Deserialize)]
    pub struct SealedStart {
        pub req: String,
        pub label: String,
        pub tree: PathBuf,
        pub params: StartParams,
    }

    pub type SealedStarted = Started;

    /// A debug job ([`DEBUG_START`]): the check of one stage word, the adapter that its job runs after the stage's command,
    /// and the socket of the hub's session, on which the hub listens. The service connects to it before it starts the job.
    #[derive(Debug, Serialize, Deserialize)]
    pub struct DebugStart {
        pub params: runstav::methods::runners::CheckParams,
        pub adapter: Vec<String>,
        pub socket: PathBuf,
    }
}

/// The jobs as the hub follows them: the service owns both and is their one writer.
pub mod live {
    use serde::{Deserialize, Serialize};

    /// An event of the service ([`Set`]): the live jobs of sessions.
    pub const SET: &str = "jobs-port/live";
    /// An event of the service: a job ended (`runstav::methods::exec::ExecDone`). A job that ended while the link was
    /// away is told too, before the whole set of the new link.
    pub const ENDED: &str = "jobs-port/ended";

    /// Each answer of the service says which `generation` of the set it saw, and the hub waits for that generation
    /// before it gives the answer on.
    #[derive(Debug, Serialize, Deserialize)]
    pub struct Set {
        pub generation: u64,
        /// The set of all sessions, which replaces what the hub holds; else only the sessions named.
        pub whole: bool,
        pub sessions: Vec<SessionJobs>,
        /// The service's runner is down: no set of its jobs will come, and `sessions` says nothing.
        #[serde(default)]
        pub down: bool,
    }

    #[derive(Debug, Serialize, Deserialize)]
    pub struct SessionJobs {
        pub session: String,
        pub jobs: Vec<LiveJob>,
    }

    #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
    pub struct LiveJob {
        pub id: String,
        pub label: String,
        pub started: f64,
        /// `queued`, `on RUNNER` or `here`.
        pub at: String,
    }
}

/// The disk sources of the hub that the service's disk engine plans over: each by its name, and whether it only
/// reports the size of what its owner removes.
pub const HUB_SOURCES: [(&str, bool); 7] = [
    ("models", false),
    ("debug-runs", false),
    ("shadow-repos", true),
    ("vector-caches", true),
    ("records", true),
    ("recordings", false),
    ("streams", false),
];

/// The most items in one [`hub::DISK_REMOVE`] and in one [`DiskPart`].
pub const DISK_GROUP: usize = 32;
pub const DISK_PART: usize = 1000;

#[derive(Debug, Serialize, Deserialize)]
pub struct DiskAsk {
    pub source: String,
    pub now: u64,
    /// The first item asked for.
    pub from: usize,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DiskPart {
    pub items: Vec<forseti::disk::DiskItem>,
    /// Where the next part starts; none: that was the last.
    pub next: Option<usize>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DiskIds {
    pub source: String,
    pub ids: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DiskRemoved {
    pub id: String,
    pub outcome: DiskOutcome,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub enum DiskOutcome {
    Removed { bytes: u64 },
    InUse,
    Failed { why: String },
}

/// The field of a wire error's data that holds the kind.
const KIND: &str = "villa";

/// ERROR as it crosses the link: the hub's side and the service's keep its kind, so that "try again" is not read as a
/// refusal.
pub fn wire_of(error: villa::Error) -> runstav::wire::Error {
    use runstav::wire::ErrorCode;
    let code = match error.kind() {
        villa::Kind::Invalid => ErrorCode::InvalidParams,
        villa::Kind::Refused => ErrorCode::NotAllowed,
        _ => ErrorCode::Internal,
    };
    let mut sent = runstav::wire::Error::new(code, error.message());
    sent.data = Some(Box::new(serde_json::json!({ KIND: error.kind().wire() })));
    sent
}

/// What [`wire_of`] sent; an error that carries no kind has that of its code.
pub fn villa_of(error: runstav::wire::Error) -> villa::Error {
    use runstav::wire::ErrorCode;
    let said = error
        .data
        .as_ref()
        .and_then(|data| data.get(KIND))
        .and_then(serde_json::Value::as_str)
        .and_then(villa::Kind::from_wire);
    let kind = said.unwrap_or(match error.code {
        ErrorCode::InvalidParams => villa::Kind::Invalid,
        ErrorCode::NotAllowed => villa::Kind::Refused,
        ErrorCode::Unavailable => villa::Kind::Unavailable,
        _ => villa::Kind::Internal,
    });
    villa::Error::new(kind, error.message)
}

#[cfg(test)]
mod tests {
    use super::{villa_of, wire_of};

    #[test]
    fn an_error_keeps_its_kind_across_the_link() {
        for kind in [
            villa::Kind::NotFound,
            villa::Kind::Conflict,
            villa::Kind::Unavailable,
            villa::Kind::Refused,
            villa::Kind::Io,
            villa::Kind::Timeout,
            villa::Kind::Invalid,
            villa::Kind::Cancelled,
            villa::Kind::Internal,
        ] {
            let sent = wire_of(villa::Error::new(kind, "why"));
            let line = serde_json::to_value(&sent).unwrap();
            let got = villa_of(serde_json::from_value(line).unwrap());
            assert_eq!((got.kind(), got.message()), (kind, "why"));
        }
    }
}
