//! `runners/audit`: where the job keys went, by name.

use crate::types::{Cursor, Id, KeyName, null_as_empty};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// `runners/audit`'s params: the rows of one job, one key, or every row.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AuditParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<Id>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<KeyName>,
    /// How many rows at most: 1 to [`AUDIT_MAX_LIMIT`]; [`AUDIT_DEFAULT_LIMIT`] when not given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// The `next` of the page before; the same `job` and `key` must come with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Cursor>,
}

/// How many rows `runners/audit` answers when `limit` is not given.
pub const AUDIT_DEFAULT_LIMIT: u32 = 200;
/// The most rows `limit` of `runners/audit` may ask for.
pub const AUDIT_MAX_LIMIT: u32 = 1000;

/// What an audit row records.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum AuditKind {
    /// The hub sent the key to the attempt (what the hub knows for sure).
    Sent,
    /// The job read the key, as its runner reports it.
    Use,
    /// The jobs service asked the hub for the key, for one job: given, or [`AuditRow::refused`].
    Lease,
}

/// What a key is leased for.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize, JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum KeyPurpose {
    /// A variable of the job (`runners.job-keys`).
    Job,
    /// The deploy key that a runner fetches the job's commit with (`runners.origin-key`).
    Origin,
}

impl KeyPurpose {
    pub fn name(self) -> &'static str {
        match self {
            KeyPurpose::Job => "job",
            KeyPurpose::Origin => "origin",
        }
    }
}

/// One `key_sent`, `key_use` or `key_lease` record: the key's name, never its value.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AuditRow {
    pub kind: AuditKind,
    /// The job's id. Of a `lease` row it is what the jobs service said: the hub does not check that the job exists.
    pub job: String,
    /// 0 when no attempt is named (a job on the hub's machine, a `lease` row).
    pub attempt: u32,
    pub key: KeyName,
    /// Empty in a `lease` row: the key has not gone to a runner.
    pub runner: String,
    /// Seconds since the epoch.
    pub at: u64,
    /// The runner said so; the hub can't check it (every `use` row).
    #[serde(default)]
    pub runner_reported: bool,
    /// What the key was leased for (every `lease` row).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<KeyPurpose>,
    /// The job's project, as the jobs service said it (a `lease` row; the hub does not check it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// Why the hub refused the lease; one row for each job, key, purpose and reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<String>,
}

/// `runners/audit`'s answer, oldest first.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Audit {
    #[serde(default, deserialize_with = "null_as_empty")]
    #[schemars(length(max = 1000))]
    pub rows: Vec<AuditRow>,
    /// The `cursor` of the next page; missing at the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Cursor>,
    /// How many rows follow this page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<u64>,
}
