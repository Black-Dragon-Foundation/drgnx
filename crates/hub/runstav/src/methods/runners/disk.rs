//! The disk of each machine as `runners/disk` answers it.

use crate::types::null_as_empty;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Whether N says nothing.
fn none(n: &u32) -> bool {
    *n == 0
}

/// One kind's use of a machine's disk.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiskClass {
    /// `job-folder`, `output`, `artifact`, `build-dir`, `slot`, `cache`, `image`, … (`forseti::disk::ItemKind`).
    pub kind: String,
    pub items: u32,
    pub bytes: u64,
    /// What may go now (past its age, not pinned or in use).
    pub evictable_bytes: u64,
    /// How many of the items have a size that the runner did not read yet: the two sums above are too low until then.
    #[serde(default, skip_serializing_if = "none")]
    pub measuring: u32,
    /// The kind's soft budget there (its share of `budget`; none: the hub has no policy for the machine).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<u64>,
}

/// One item on a machine's disk.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiskEntry {
    pub id: String,
    pub kind: String,
    pub owner: String,
    pub bytes: u64,
    /// The runner reads the size now: `bytes` is not the size.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub measuring: bool,
    /// Seconds since the epoch.
    pub last_used: u64,
    /// `active`, `idle`, `evictable` or `pinned`; `refused: REASON` for an item the runner refused to remove.
    pub state: String,
    /// What the runner says of the state (`in budget`, `held by a job`, `planned: past max-age`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// CPU-seconds saved per gigabyte it holds (none: the runner has not said).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<f64>,
    /// The value rests on the kind's prior cost: nothing was measured.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prior: bool,
    /// What it costs to make the item again, seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_s: Option<f64>,
    /// Its decayed use count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uses: Option<f64>,
    /// The style of its kind there: `value`, `lru` or `never`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<String>,
}

/// One machine's disk, as its runner last reported it (bytes; GB is 10⁹).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct MachineDisk {
    pub name: String,
    pub free: u64,
    pub total: u64,
    /// What drgnx keeps there, in bytes that the disk gave: the limits compare with it.
    pub ours: u64,
    /// How many items have a size that the runner did not read yet: `ours` and `counted` are too low until then, and the
    /// runner judges no limit with them.
    #[serde(default, skip_serializing_if = "none")]
    pub measuring: u32,
    /// The same items counted before compression, where the disk holds less: the size of one item or kind is then an
    /// estimate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counted: Option<u64>,
    /// The owner's cap there, when one is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota: Option<u64>,
    /// btrfs's unallocated bytes, on a btrfs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub btrfs_unallocated: Option<u64>,
    /// The budget (the quota, a kind's `max`, `total`) the runner's last disk pass could not meet: it removed no live item
    /// for it, and this names the biggest item that stays (held by a running job, a pin or its `min-age`) and the biggest
    /// pool folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_short: Option<QuotaShort>,
    /// Each filesystem the runner's folders live on, as its adapters read them (the runner folder's first).
    #[serde(default, deserialize_with = "null_as_empty")]
    pub fs: Vec<DiskFs>,
    /// The storage may vanish (an instance store, a hosted runner's work disk): nothing is pinned there.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ephemeral: bool,
    /// The policy's stop floor `S`: below it running jobs stop (none: the hub has no policy for the machine).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_floor: Option<u64>,
    /// `F_low`: below it cleanup starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clean_below: Option<u64>,
    /// `F_high`: cleanup goes on until this much is free.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clean_to: Option<u64>,
    /// What drgnx may keep there, all kinds (`disk.total`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<u64>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub classes: Vec<DiskClass>,
    /// A page of the items, the biggest first, when the caller named the machine: at most 256.
    #[serde(default, deserialize_with = "null_as_empty")]
    pub items: Vec<DiskEntry>,
    /// All of the machine's items, also the ones that are not in the page.
    #[serde(default, skip_serializing_if = "none")]
    pub items_total: u32,
    /// The `offset` of the next page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items_next: Option<u32>,
    /// The hub's sources that did not answer the last disk pass: their size is not known.
    #[serde(
        default,
        deserialize_with = "null_as_empty",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub unknown: Vec<String>,
    /// Why a build there starts from an older result than the last one, a line for each cause.
    #[serde(
        default,
        deserialize_with = "null_as_empty",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub stuck: Vec<String>,
}

/// A budget that no removal can meet (bytes): OVER stay above it although everything that may go would go.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QuotaShort {
    /// Which budget: `quota`, `total`, or `max/KIND` (a kind's hard `max`, `max/output`).
    pub budget: String,
    pub over: u64,
    /// The biggest item that stays (its disk register id), and its size.
    pub holder: String,
    pub holder_bytes: u64,
    /// What holds it.
    pub held_by: HeldBy,
    /// The biggest pool folder that stays (its disk register id), and its size: what the user may remove.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool_bytes: Option<u64>,
}

/// What holds the biggest item that stays over an unmet quota.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum HeldBy {
    /// A running job uses it.
    Running,
    /// A queued job needs it.
    QueuedJob,
    /// The user pinned it.
    UserPin,
    /// It was used within its kind's `min-age`.
    Young,
    /// It is the blob store, which goes by its sweep only.
    BlobStore,
}

/// One filesystem of a machine (bytes). `level` is `ok`, `warn` or `alarm`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct DiskFs {
    pub mount: String,
    pub fstype: String,
    pub free: u64,
    pub total: u64,
    /// The smaller of the free space and a quota's.
    pub effective_free: u64,
    pub level: String,
    /// An adapter read this type; false: only the common readings.
    pub adapter: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub read_only: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub network: bool,
    /// A tmpfs: its use is memory.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub memory: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inodes_free: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inodes_total: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_free: Option<u64>,
    /// The device's mean time per IO since boot, ms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temp_c: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub btrfs: Option<DiskBtrfs>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub notes: Vec<DiskNote>,
}

/// btrfs's allocation (bytes) and where its levels put it.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiskBtrfs {
    pub unallocated: u64,
    pub data_total: u64,
    pub data_used: u64,
    pub meta_total: u64,
    pub meta_used: u64,
    /// Allocated less used, in data chunks.
    pub slack: u64,
    /// `ok`, `warn` (under 32 GiB unallocated) or `low` (under 16); shown only, no job waits for it.
    pub level: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reclaim_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reclaim_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dynamic_reclaim: Option<bool>,
    /// How long the reclaim counters have stood still, seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub still_s: Option<u64>,
}

/// What an adapter found on a filesystem; `command` is for the user to run, never the runner.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiskNote {
    pub level: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
}

/// `runners/disk`'s answer.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Disks {
    #[serde(default, deserialize_with = "null_as_empty")]
    pub machines: Vec<MachineDisk>,
}
