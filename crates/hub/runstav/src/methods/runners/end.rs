//! How a job ended, as the wire says it: the typed reason, the last lines of its log and what its compiler cache did
//! (`docs/develop/hub.md`, "Runners").

use crate::types::null_as_empty;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Why a job ended, as data (`kind` names the case; the other fields are that case's own). The one map from the job
/// store's end is `leidangr::runners::job::end_reason`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "kebab-case")]
#[schemars(transform = crate::cap::lists_256)]
pub enum EndReason {
    /// It ran to its end and passed.
    Passed,
    /// Step STEP of STEPS ended with EXIT (or SIGNAL).
    StepFailed {
        step: u32,
        steps: u32,
        exit: Option<i32>,
        signal: Option<i32>,
    },
    /// The download step of a fetch artifact failed; HOSTS are the hosts its network reaches.
    FetchFailed {
        hosts: Vec<String>,
        step: u32,
        steps: u32,
        exit: Option<i32>,
    },
    /// Its tests ran and FAILED of RAN did not pass; FIRST names the first failing tests.
    TestsFailed {
        ran: u32,
        failed: u32,
        first: Vec<String>,
    },
    /// The machine or the hub failed it, not the job: CLASS is the short name (`setup`, `proxy`, `stuck`), DETAIL the words.
    Infra { class: String, detail: String },
    /// It ran past its time box of LIMIT_S seconds.
    TimedOut { limit_s: u64 },
    /// The tree does not compile: LINE is the job's own word for it, with its EXIT.
    DoesNotCompile { line: String, exit: Option<i32> },
    /// BY stopped it.
    Stopped { by: String },
    /// The hub stopped it, or did not start it: stage STAGE of its check (job JOB) says that the tree does not compile. It
    /// is no red and no pass.
    NotRun { stage: String, job: String },
    /// A job it needs ended VERDICT, not passed.
    NeedFailed { job: String, verdict: String },
    /// No machine can take it.
    NoMachine,
    /// An artifact it uses (INPUT) could not be made: its download or build, job JOB, failed. LAST is the last line of
    /// that job's output, when it left one.
    InputFailed {
        input: String,
        job: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last: Option<String>,
    },
    /// It waited past its limit of LIMIT_S seconds.
    WaitedPast { limit_s: u64 },
    /// The user denied its card.
    Denied,
    /// Its runner went, and it could not run again.
    RunnerLost { runner: String },
    /// The hub restarted while it ran here, and its unit was gone.
    HubRestarted,
    /// It ran out of memory, and no larger attempt was left.
    Oom,
}

/// How an ended job ended: the typed reason, when, and the last lines of its log.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct JobEnd {
    pub reason: EndReason,
    /// Seconds since the epoch.
    pub at: u64,
    /// The last lines of its log (at most 20, at most 4 KiB).
    #[serde(default, deserialize_with = "null_as_empty")]
    pub log_tail: Vec<String>,
    /// What the job's compiler cache did for it; none: the job has no cache with stats, or the cache did nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheHits>,
}

/// What a job's compiler cache did for it, in an ended job's row (`jobs/why`, `exec/get`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CacheHits {
    /// The compile steps the cache answered.
    pub hits: u64,
    /// The compile steps it did not have.
    pub misses: u64,
    /// `hits` of both, in whole percent (0 to 100, rounded).
    pub rate_pct: u8,
}
