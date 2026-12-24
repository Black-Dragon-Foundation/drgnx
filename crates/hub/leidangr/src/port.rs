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
use std::path::PathBuf;

/// The call that the hub forwarded and that is still open.
pub type Handle = u64;

/// The calls of the service into the hub.
pub mod hub {
    pub const WORKTREE: &str = "jobs-port/worktree";
    pub const JUDGE: &str = "jobs-port/judge";
    pub const KEYS_PROTECTED: &str = "jobs-port/keys-protected";
    pub const KEY_ENV_NAMES: &str = "jobs-port/key-env-names";
    pub const PUSH_REFUSAL: &str = "jobs-port/push-refusal";
    pub const PROJECT_NAMES: &str = "jobs-port/project-names";
    pub const LOCAL_SEND_MODE: &str = "jobs-port/local-send-mode";
    pub const SET_SEND_MODE: &str = "jobs-port/set-send-mode";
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
    /// The runner records of `work.db`: the registry's store ([`super::RunnerPut`], [`super::RunnerName`]).
    pub const RUNNER_ROWS: &str = "jobs-port/runner-rows";
    pub const RUNNER_PUT: &str = "jobs-port/runner-put";
    pub const RUNNER_REMOVE: &str = "jobs-port/runner-remove";
    /// A key was sent or used: its row in the graph's audit ([`runstav::methods::runners::AuditRow`]).
    pub const KEY_AUDIT_WRITE: &str = "jobs-port/key-audit-write";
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
pub struct LocalSendMode {
    pub at: PathBuf,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SetSendMode {
    pub call: Handle,
    pub folders: Vec<PathBuf>,
    pub mode: String,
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

#[derive(Debug, Serialize, Deserialize)]
pub struct SecretLease {
    pub job: String,
    pub name: String,
}

/// The value that the hub holds for the name; a name that it does not hold is refused. It has no `Debug`, and a link
/// line never shows it.
#[derive(Serialize, Deserialize)]
pub struct Leased {
    pub value: String,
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
