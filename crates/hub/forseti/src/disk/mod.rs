//! The disk rules (editing-model design §4.8): what drgnx keeps on a machine's disk, when each kind of item may go,
//! and whether a job's disk need fits ([`hold::disk_hold`]).
//!
//! - Every machine evicts below [`DiskRules::evict_below_gb`] free and stops running jobs below
//!   [`DiskRules::stop_below_gb`]; admission keeps the stop floor free after the job's need ([`hold::disk_hold`]).
//! - Build output may go after [`DiskRules::build_idle_s`] unused, a recording after
//!   [`DiskRules::recording_idle_s`], everything else after [`DiskRules::other_idle_s`] ([`rule_of`]).
//! - An active item is never evictable; a pinned one only to the owner's quota, never by age ([`state_of`]).
//!
//! The item kinds of every line are reserved here (runners, the streams, the records). Pure: the runner's guard
//! (`sleipnir::sync::guard`) and the hub's register (`ratatoskr::runners::disk`) read these rules and carry out what
//! they decide.
//!
//! The disk engine (runner disk design, spec §5 and §6) lives in the sub-modules, beside the rules above until the
//! callers move onto it:
//!
//! - [`policy`]: the policy resolved against the disk's size, the child shares of projects;
//! - [`value`]: the value of an item (cost to make again, decayed uses, bytes);
//! - [`plan`]: the plan of one pass in six steps, and the version rule;
//! - [`state`]: the item's lifecycle state, its one transition and its restart table.

pub mod folder;
pub mod freed;
pub mod hold;
pub mod pass;
pub mod plan;
pub mod policy;
pub mod roles;
pub mod state;
pub mod value;

#[cfg(test)]
mod folder_tests;
#[cfg(test)]
mod freed_tests;
#[cfg(test)]
mod model_tests;
#[cfg(test)]
mod pass_tests;
#[cfg(test)]
mod plan_tests;
#[cfg(test)]
mod policy_tests;
#[cfg(test)]
mod state_tests;
#[cfg(test)]
mod value_tests;

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::model::JobTrust;

pub use freed::{Measure, Sizing};

/// The compiler cache's budget, GB (the shared `sccache` of a machine).
pub const COMPILER_CACHE_GB: u64 = 15;

const HOUR_S: u64 = 3600;
const DAY_S: u64 = 24 * HOUR_S;
/// A gigabyte, as the floors and quotas count it.
const GB: u64 = 1_000_000_000;

/// A machine's disk rules ([`DiskRules::standard`]: §4.8's values).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct DiskRules {
    /// Below this much free, GB, the guard evicts until it is free again.
    pub evict_below_gb: u64,
    /// Below this much free, GB, running jobs stop (`infra: disk`), the one that grew most first; admission keeps it
    /// free after a job's need.
    pub stop_below_gb: u64,
    /// Build output (build dirs, a job's outputs) may go after this long unused.
    pub build_idle_s: u64,
    /// Everything else may go after this long unused.
    pub other_idle_s: u64,
    /// Images: the newest this many per name are kept.
    pub keep_images_per_name: u32,
    /// The owner's cap on what drgnx keeps on this machine, GB; none: no quota.
    pub quota_gb: Option<u64>,
    /// A removal waits while IO `full avg10` is above this, percent ...
    pub pace_io_full_pct: f64,
    /// ... at most this long per removal.
    pub pace_max_s: u64,
    /// A recording may go after this long unused (the user, 2026-11-23: 30 days).
    pub recording_idle_s: u64,
}

impl DiskRules {
    /// §4.8's rules: evict below 80 GB, stop below 20 GB; build output after 24 h, a recording after 30 days, the
    /// rest after 3 days; the newest two images per name; no quota; removals paced at IO full 20 %, 60 s at most.
    pub fn standard() -> DiskRules {
        DiskRules {
            evict_below_gb: 80,
            stop_below_gb: 20,
            build_idle_s: DAY_S,
            other_idle_s: 3 * DAY_S,
            keep_images_per_name: 2,
            quota_gb: None,
            pace_io_full_pct: 20.0,
            pace_max_s: 60,
            recording_idle_s: 30 * DAY_S,
        }
    }
}

impl Default for DiskRules {
    fn default() -> DiskRules {
        DiskRules::standard()
    }
}

/// What an item on a machine's disk is. The kinds of every line are here (B1's streams, urdr's backups and recordings
/// among them; the runner's bundle versions, telemetry day files and git mirrors, and the hub's model files).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ItemKind {
    // runners
    JobFolder,
    Output,
    Artifact,
    BuildDir,
    Slot,
    Cache,
    Image,
    // the streams (B1)
    StreamWorktree,
    StreamLog,
    // the records (urdr)
    RecordsBackup,
    StoreBackup,
    Recording,
    /// An installed version of a bundle (a runner's `bin/<name>`, the hub's install): [`plan::versions_to_drop`]
    /// decides, never the value.
    Version,
    /// A day file of resource telemetry.
    Telemetry,
    /// A git mirror a slot fetches from (`<root>/git/<id>`).
    Mirror,
    /// The files of one revision of a model.
    Model,
    /// A recorded debugger run (its files and snapshot refs): the project owns it.
    DebugRun,
    /// A shadow repository of the step snapshots: its owner removes inside it; the engine reports its size.
    ShadowRepo,
    /// A vector cache of the search index: rows inside a store; the engine reports its file size.
    VectorCache,
    /// A runner's content store of files (`<root>/blobs/<sha256>-<mode>`): one item for the whole store, sized by its
    /// walk. A blob goes only when no artifact copy holds it any more (the removal event of the copy), never by age or
    /// budget.
    Blobs,
    /// A folder where items live that nothing registered: reported and kept.
    Unknown,
}

impl ItemKind {
    /// Every kind, in the order a report lists them.
    pub const ALL: [ItemKind; 21] = [
        ItemKind::JobFolder,
        ItemKind::Output,
        ItemKind::Artifact,
        ItemKind::BuildDir,
        ItemKind::Slot,
        ItemKind::Cache,
        ItemKind::Image,
        ItemKind::StreamWorktree,
        ItemKind::StreamLog,
        ItemKind::RecordsBackup,
        ItemKind::StoreBackup,
        ItemKind::Recording,
        ItemKind::Version,
        ItemKind::Telemetry,
        ItemKind::Mirror,
        ItemKind::Model,
        ItemKind::DebugRun,
        ItemKind::ShadowRepo,
        ItemKind::VectorCache,
        ItemKind::Blobs,
        ItemKind::Unknown,
    ];

    /// The kind's word, as the wire and the CLI write it.
    pub fn name(self) -> &'static str {
        match self {
            ItemKind::JobFolder => "job-folder",
            ItemKind::Output => "output",
            ItemKind::Artifact => "artifact",
            ItemKind::BuildDir => "build-dir",
            ItemKind::Slot => "slot",
            ItemKind::Cache => "cache",
            ItemKind::Image => "image",
            ItemKind::StreamWorktree => "stream-worktree",
            ItemKind::StreamLog => "stream-log",
            ItemKind::RecordsBackup => "records-backup",
            ItemKind::StoreBackup => "store-backup",
            ItemKind::Recording => "recording",
            ItemKind::Version => "version",
            ItemKind::Telemetry => "telemetry",
            ItemKind::Mirror => "mirror",
            ItemKind::Model => "model",
            ItemKind::DebugRun => "debug-run",
            ItemKind::ShadowRepo => "shadow-repo",
            ItemKind::VectorCache => "vector-cache",
            ItemKind::Blobs => "blobs",
            ItemKind::Unknown => "unknown",
        }
    }
}

/// Which age rule a kind follows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KindRule {
    /// [`DiskRules::build_idle_s`].
    BuildAge,
    /// [`DiskRules::other_idle_s`].
    OtherAge,
    /// [`DiskRules::recording_idle_s`].
    RecordingAge,
    /// Never by age.
    Pinned,
}

/// The age rule of kind K: build dirs and outputs the build age; a stream log never ages; a recording the recording
/// age; every other kind (backups included: their source keeps the newest two nightlies live) the other age.
pub const fn rule_of(k: ItemKind) -> KindRule {
    match k {
        ItemKind::BuildDir | ItemKind::Output => KindRule::BuildAge,
        ItemKind::StreamLog
        | ItemKind::Version
        | ItemKind::ShadowRepo
        | ItemKind::VectorCache
        | ItemKind::Blobs => KindRule::Pinned,
        ItemKind::Recording => KindRule::RecordingAge,
        ItemKind::Telemetry | ItemKind::Mirror | ItemKind::Model | ItemKind::DebugRun => {
            KindRule::OtherAge
        }
        ItemKind::JobFolder
        | ItemKind::Artifact
        | ItemKind::Slot
        | ItemKind::Cache
        | ItemKind::Image
        | ItemKind::StreamWorktree
        | ItemKind::RecordsBackup
        | ItemKind::StoreBackup
        | ItemKind::Unknown => KindRule::OtherAge,
    }
}

/// An item's state now.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ItemState {
    /// In use (a running job, a held lock): never evicted.
    Active,
    /// Used within its kind's age.
    Idle,
    /// Unused past its kind's age.
    Evictable,
    /// Kept by a pin (a queued job's, the user's, or its kind's): the owner's quota never takes it.
    Pinned,
}

/// One item drgnx put on a machine's disk. Times are epoch seconds; `id` is unique on its machine.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DiskItem {
    pub id: String,
    pub kind: ItemKind,
    /// Its owner: the project, or the source that made it.
    pub owner: String,
    pub machine: String,
    /// Its exclusive bytes: what its removal frees at once ([`freed`]). 0 while `sizing` is `Measuring`.
    pub bytes: u64,
    /// The bytes of its extents that other files hold (a clone's, a seed's): they come free with the last holder
    /// of its [`DiskItem::family`].
    #[serde(default)]
    pub shared: u64,
    /// The seed lineage it holds shared extents with; none: it shares with no item of drgnx.
    #[serde(default)]
    pub family: Option<String>,
    /// Whether `bytes` is a size.
    #[serde(default)]
    pub sizing: Sizing,
    pub last_used: u64,
    pub created: u64,
    /// An image's repository, a cache's name.
    #[serde(default)]
    pub name: Option<String>,
    /// A cache's budget, bytes.
    #[serde(default)]
    pub budget_bytes: Option<u64>,
    pub trust: JobTrust,
}

/// Whether SET (a set of pins) names item ID. The hub knows a job's slot by its family (`slot:F`, `build:F`: the project,
/// trust, toolchain and cone), the runner leases it as instances (`slot:F-0`, `slot:F-1`, …): a pin on the family
/// covers every instance. Any other id is named by itself alone.
pub fn names(set: &BTreeSet<String>, id: &str) -> bool {
    if set.contains(id) {
        return true;
    }
    let Some((head, n)) = id.rsplit_once('-') else {
        return false;
    };
    (head.starts_with("slot:") || head.starts_with("build:"))
        && !n.is_empty()
        && n.bytes().all(|b| b.is_ascii_digit())
        && set.contains(head)
}

/// I's state at NOW: active beats pinned beats age; the age is [`rule_of`]'s.
pub fn state_of(
    i: &DiskItem,
    now: u64,
    active: &BTreeSet<String>,
    pinned: &BTreeSet<String>,
    r: &DiskRules,
) -> ItemState {
    if names(active, &i.id) {
        return ItemState::Active;
    }
    let limit = match rule_of(i.kind) {
        KindRule::Pinned => return ItemState::Pinned,
        _ if names(pinned, &i.id) => return ItemState::Pinned,
        KindRule::BuildAge => r.build_idle_s,
        KindRule::OtherAge => r.other_idle_s,
        KindRule::RecordingAge => r.recording_idle_s,
    };
    if now.saturating_sub(i.last_used) >= limit {
        ItemState::Evictable
    } else {
        ItemState::Idle
    }
}

/// What the hub tells a runner to keep: the items in use (`active`: running and queued jobs' slots and artifacts) and
/// the pinned ones (the user's pins, and what queued jobs will need). `learned_at`: when the runner had them from the
/// hub (none: never; the guard then keeps its own live state only).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pins {
    #[serde(default)]
    pub active: BTreeSet<String>,
    #[serde(default)]
    pub pinned: BTreeSet<String>,
    /// The items the user pinned (`runner pin`): they are in `pinned` too, and the runner's plan keeps them over the
    /// owner's quota, where a queued job's pin yields.
    #[serde(default)]
    pub user: BTreeSet<String>,
    #[serde(default)]
    pub learned_at: Option<u64>,
    /// The items of worktrees that are merged or retired (Task 28): they go first, at any age; never an active or
    /// pinned one. The hub names them ([`merged_ids`]); a family names its instances like the other sets ([`names`]).
    #[serde(default)]
    pub merged: BTreeSet<String>,
    /// The measured cost (whole seconds, `max(cpu_s, wall_s)` of its build) of each artifact copy the runner holds, by its
    /// register id: the hub's artifact table is its one holder, and the runner's plan values the copy by it in place of
    /// its kind's prior (the disk plan review of 2026-12-20, option B). An artifact with no measured build is not named.
    #[serde(default)]
    pub costs: BTreeMap<String, u64>,
}

/// Which rule of the guard's order for the output pool's folders chose one: the folder holds nothing, no stage borrowed
/// it, or it is a stage's folder (the newest of each stage is kept to the stop floor, then goes too).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FolderRule {
    Empty,
    NoStage,
    NotNewest,
}

impl FolderRule {
    /// The rule in words.
    pub fn text(self) -> &'static str {
        match self {
            FolderRule::Empty => "it holds nothing",
            FolderRule::NoStage => "no stage borrowed it",
            FolderRule::NotNewest => {
                "it is a stage's folder (an older one first, the newest at the stop floor)"
            }
        }
    }
}

/// Why an item is evicted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Why {
    /// Free space is below the evict floor.
    Floor,
    /// What drgnx keeps is over the owner's quota.
    Quota,
    /// A cache is over its budget.
    CacheBudget,
    /// The hub ordered it, for this reason.
    Ordered(String),
    /// A pool folder went for WHY, and RULE of the folder order chose it.
    Folder { rule: FolderRule, why: Box<Why> },
}

impl Why {
    /// The reason in words, as a record keeps it.
    pub fn text(&self) -> String {
        match self {
            Why::Floor => "floor".into(),
            Why::Quota => "quota".into(),
            Why::CacheBudget => "cache budget".into(),
            Why::Ordered(why) => format!("ordered: {why}"),
            Why::Folder { rule, why } => format!("{}; {}", why.text(), rule.text()),
        }
    }
}

/// One planned eviction.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evict {
    pub id: String,
    pub why: Why,
}

/// One eviction carried out, or refused (`refused`: why it was kept, e.g. `in use`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evicted {
    pub id: String,
    pub kind: ItemKind,
    pub bytes: u64,
    pub why: Why,
    pub at: u64,
    #[serde(default)]
    pub refused: Option<String>,
    /// What the filesystem really gave back: the free space after the removal less before it (the `df` truth; on btrfs
    /// `bytes` overcounts shared extents). None: not read (a refusal, or a failed `statvfs`).
    #[serde(default)]
    pub freed: Option<u64>,
}

/// One kind's use of a machine's disk: its items, their bytes, and the bytes that are evictable now.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClassUse {
    pub kind: ItemKind,
    pub items: u32,
    pub bytes: u64,
    pub evictable_bytes: u64,
}

/// ITEMS per kind at NOW under PINS, in [`ItemKind::ALL`]'s order; a kind with no item is left out.
pub fn classes(items: &[DiskItem], now: u64, pins: &Pins, r: &DiskRules) -> Vec<ClassUse> {
    // a clone family's shared bytes count once, with its first member ([`freed`])
    let weights = freed::Freeing::new(items);
    ItemKind::ALL
        .iter()
        .filter_map(|&kind| {
            let of: Vec<&DiskItem> = items.iter().filter(|i| i.kind == kind).collect();
            if of.is_empty() {
                return None;
            }
            let evictable_bytes = of
                .iter()
                .filter(|i| {
                    kind != ItemKind::Unknown
                        && state_of(i, now, &pins.active, &pins.pinned, r) == ItemState::Evictable
                })
                .map(|i| weights.weight(&i.id))
                .sum();
            Some(ClassUse {
                kind,
                items: of.len() as u32,
                bytes: of.iter().map(|i| weights.weight(&i.id)).sum(),
                evictable_bytes,
            })
        })
        .collect()
}

/// The owner's cap on a machine, GB: the smaller of the machine's own (`runner.conf` `[disk] quota_gb`) and the hub's,
/// so the hub's value can lower it but never raise it; none when neither is set.
pub fn owners_quota(machine_gb: Option<u64>, hub_gb: Option<u64>) -> Option<u64> {
    match (machine_gb, hub_gb) {
        (Some(m), Some(h)) => Some(m.min(h)),
        (m, h) => m.or(h),
    }
}

/// A runner's disk report (`Frame::Disk`; the laptop's local runner builds it in-process): free and total bytes of its
/// folder's filesystem, the bytes drgnx keeps there, the owner's quota (bytes), btrfs's unallocated bytes where the
/// filesystem is btrfs, the use per kind, and every item it keeps (the whole set: the hub replaces what it had).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DiskReport {
    pub free: u64,
    pub total: u64,
    pub ours: u64,
    #[serde(default)]
    pub quota: Option<u64>,
    #[serde(default)]
    pub btrfs_unallocated: Option<u64>,
    #[serde(default)]
    pub classes: Vec<ClassUse>,
    /// Every item the runner's register holds, each with its size, family and sizing. The hub replaces its own list by
    /// this one: the report is a whole, never a delta (an older report never replaces a newer: [`DiskReport::round`]).
    #[serde(default)]
    pub items: Vec<DiskItem>,
    /// Every registered root's filesystem as the adapters read it (the runner folder's first).
    #[serde(default)]
    pub fs: Vec<FsReading>,
    /// The storage may vanish (an instance store, a hosted runner's work disk): the hub pins nothing there.
    #[serde(default)]
    pub ephemeral: bool,
    /// A hosted CI machine: no user to ask, so a notice goes into the job's log.
    #[serde(default)]
    pub hosted: bool,
    /// The number of this report on its runner: it grows with each one, across restarts. The hub drops a report
    /// older than the last it kept (a late one never overwrites a newer view).
    #[serde(default)]
    pub round: u64,
    /// The hash of the policy the runner keeps (empty: none from a hub yet): the hub sends its policy when it differs.
    #[serde(default)]
    pub policy_hash: String,
    /// The runner's profile: the policy the hub resolves for its disk depends on it.
    #[serde(default)]
    pub profile: Option<crate::model::Profile>,
    /// The state of each item, with its reason (`kept: in budget`, `doomed`, `held by a job`).
    #[serde(default)]
    pub states: BTreeMap<String, state::ItemState>,
    /// The value of each item (spec §5.5), by id.
    #[serde(default)]
    pub values: BTreeMap<String, value::ItemValue>,
    /// What other programs hold on the disk (spec §5.5): listed, never planned.
    #[serde(default)]
    pub foreign: Vec<Foreign>,
    /// The budget (the owner's quota, a kind's `max`, `total`) that the runner's last pass could not meet: it removed no
    /// live item for it, and this names what holds the rest and the biggest pool folder (none: every budget met).
    #[serde(default)]
    pub quota_short: Option<QuotaShort>,
}

/// A budget that no removal can meet ([`plan::Shortfall`] on the wire): BUDGET (the quota, a kind's `max`, `total`) stays
/// OVER bytes above it although everything that may go would go, and the pass removed no live item for it; HOLDER (an item
/// id) is the biggest item that stays, HOLDER_BYTES its size, held by a running job, a pin or its `min-age`, as HELD_BY
/// says; POOL is the biggest pool folder that stays.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuotaShort {
    #[serde(default)]
    pub budget: plan::Budget,
    pub over: u64,
    pub holder: String,
    pub holder_bytes: u64,
    pub held_by: plan::HeldBy,
    /// The clone family of the holder, when it has one: the quota takes a family whole or not at all.
    #[serde(default)]
    pub family: Option<String>,
    #[serde(default)]
    pub pool: Option<plan::PoolFolder>,
}

/// Disk use that is not drgnx's, as a runner reads it: the container engine's total, a path of `disk.report-paths`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Foreign {
    /// What it is (`podman images`, `/var/cache`).
    pub what: String,
    pub bytes: u64,
}

/// A gibibyte, as btrfs's levels count it.
pub const GIB: u64 = 1 << 30;

/// btrfs's allocation as sysfs says it (`/sys/fs/btrfs/<uuid>/allocation/…`), bytes. A reading the kernel lacks is
/// `None`, never an error.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Btrfs {
    pub uuid: String,
    /// What no chunk holds yet.
    pub unallocated: u64,
    pub data_total: u64,
    pub data_used: u64,
    pub meta_total: u64,
    pub meta_used: u64,
    #[serde(default)]
    pub reclaim_count: Option<u64>,
    #[serde(default)]
    pub reclaim_bytes: Option<u64>,
    #[serde(default)]
    pub dynamic_reclaim: Option<bool>,
}

/// How little unallocated space btrfs has left, worst last.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BtrfsLevel {
    Ok,
    /// Under 32 GiB unallocated.
    Warn,
    /// Under 16 GiB: a guard pass runs as if the disk were below the floor.
    Floor,
    /// Under 4 GiB: `io_heavy` jobs wait (`WaitReason::DiskAlloc`).
    Hold,
}

/// B's level by its unallocated bytes (the shell's: 32 / 16 / 4 GiB).
pub fn btrfs_level(b: &Btrfs) -> BtrfsLevel {
    match b.unallocated {
        u if u < 4 * GIB => BtrfsLevel::Hold,
        u if u < 16 * GIB => BtrfsLevel::Floor,
        u if u < 32 * GIB => BtrfsLevel::Warn,
        _ => BtrfsLevel::Ok,
    }
}

/// Metadata over 80 % used with under 16 GiB unallocated: its own alarm (a full metadata chunk set stops writes
/// whatever the free space says).
pub fn btrfs_meta_alarm(b: &Btrfs) -> bool {
    b.meta_total > 0
        && u128::from(b.meta_used) * 100 > u128::from(b.meta_total) * 80
        && b.unallocated < 16 * GIB
}

/// The slack in data chunks: allocated less used.
pub fn btrfs_slack(b: &Btrfs) -> u64 {
    b.data_total.saturating_sub(b.data_used)
}

/// How bad a finding is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FsLevel {
    #[default]
    Ok,
    Warn,
    Alarm,
}

/// What an adapter found: a level, the reading in words, and the command for the user to run (never run by the runner).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DiskNote {
    pub level: FsLevel,
    pub text: String,
    #[serde(default)]
    pub command: Option<String>,
}

/// The user's notice for btrfs B mounted at MOUNT, when one is due: under 16 GiB unallocated, or over 50 GiB of data
/// slack while the reclaim counters have not moved for an hour (STILL_S). The text carries the command for the user;
/// with `dynamic_reclaim` off it adds the line that turns it on.
pub fn btrfs_notice(b: &Btrfs, mount: &str, still_s: u64) -> Option<DiskNote> {
    let low = b.unallocated < 16 * GIB;
    let slack = btrfs_slack(b);
    if !low && !(slack > 50 * GIB && still_s >= HOUR_S) {
        return None;
    }
    let gib = |n: u64| n as f64 / GIB as f64;
    let mut command = format!("sudo btrfs balance start -dusage=50 {mount}");
    if b.dynamic_reclaim == Some(false) {
        command.push_str(&format!(
            "; echo 1 | sudo tee /sys/fs/btrfs/{}/allocation/data/dynamic_reclaim",
            b.uuid
        ));
    }
    Some(DiskNote {
        level: if low { FsLevel::Alarm } else { FsLevel::Warn },
        text: format!(
            "btrfs on {mount}: {:.1} GiB unallocated, {:.1} GiB of data chunks allocated but unused",
            gib(b.unallocated),
            gib(slack)
        ),
        command: Some(command),
    })
}

/// One filesystem as the runner's adapters read it. Bytes unless said.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FsReading {
    pub mount: String,
    pub fstype: String,
    pub free: u64,
    pub total: u64,
    #[serde(default)]
    pub inodes_free: Option<u64>,
    #[serde(default)]
    pub inodes_total: Option<u64>,
    /// Blocks only root may use.
    #[serde(default)]
    pub reserved: Option<u64>,
    /// An `errors=remount-ro` flip, or a read-only mount.
    #[serde(default)]
    pub read_only: bool,
    /// What the runner's user may still write under a quota (the smallest of its quotas).
    #[serde(default)]
    pub quota_free: Option<u64>,
    /// The device's mean time per IO since boot, ms.
    #[serde(default)]
    pub latency_ms: Option<f64>,
    #[serde(default)]
    pub temp_c: Option<f64>,
    /// An adapter read this type; false: only the common readings.
    #[serde(default)]
    pub adapter: bool,
    /// NFS, SMB, 9p, virtiofs.
    #[serde(default)]
    pub network: bool,
    /// tmpfs: its use is memory.
    #[serde(default)]
    pub memory: bool,
    #[serde(default)]
    pub btrfs: Option<Btrfs>,
    #[serde(default)]
    pub notes: Vec<DiskNote>,
}

impl FsReading {
    /// What may really be written: the smaller of the free space and the quota's.
    pub fn effective_free(&self) -> u64 {
        self.quota_free.map_or(self.free, |q| q.min(self.free))
    }

    /// The worst finding under R: bytes (the effective free space against the floors), inodes (under a twentieth
    /// free warns, under a hundredth alarms), a read-only flip, btrfs's levels, and what the adapter noted. A tmpfs
    /// is memory: the memory ladder judges it, never the disk.
    pub fn level(&self, r: &DiskRules) -> FsLevel {
        if self.memory {
            return FsLevel::Ok;
        }
        if self.read_only {
            return FsLevel::Alarm;
        }
        let free = self.effective_free();
        let mut level = if free < r.stop_below_gb.saturating_mul(GB) {
            FsLevel::Alarm
        } else if free < r.evict_below_gb.saturating_mul(GB) {
            FsLevel::Warn
        } else {
            FsLevel::Ok
        };
        if let (Some(free), Some(total)) = (self.inodes_free, self.inodes_total)
            && total > 0
        {
            let share = if u128::from(free) * 100 < u128::from(total) {
                FsLevel::Alarm
            } else if u128::from(free) * 20 <= u128::from(total) {
                FsLevel::Warn
            } else {
                FsLevel::Ok
            };
            level = level.max(share);
        }
        if let Some(b) = &self.btrfs {
            level = level.max(match btrfs_level(b) {
                BtrfsLevel::Ok => FsLevel::Ok,
                BtrfsLevel::Warn => FsLevel::Warn,
                BtrfsLevel::Floor | BtrfsLevel::Hold => FsLevel::Alarm,
            });
            if btrfs_meta_alarm(b) {
                level = FsLevel::Alarm;
            }
        }
        self.notes.iter().fold(level, |l, n| l.max(n.level))
    }

    /// What admission reads of it.
    pub fn health(&self) -> DiskHealth {
        DiskHealth {
            unallocated: self.btrfs.as_ref().map(|b| b.unallocated),
            network: self.network,
            read_only: self.read_only,
        }
    }
}

/// What admission reads of the runner's work disk ([`FsReading::health`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskHealth {
    /// btrfs's unallocated bytes.
    #[serde(default)]
    pub unallocated: Option<u64>,
    #[serde(default)]
    pub network: bool,
    #[serde(default)]
    pub read_only: bool,
}

impl DiskRules {
    /// The rules for a machine of TOTAL_GB: the standard ones, but on a hosted CI machine (a ~14 GB disk) the floors
    /// scale to it: stop at a seventh of the disk, evict at twice that.
    pub fn for_machine(total_gb: u64, hosted: bool) -> DiskRules {
        let standard = DiskRules::standard();
        if !hosted {
            return standard;
        }
        DiskRules {
            stop_below_gb: (total_gb / 7).clamp(1, standard.stop_below_gb),
            evict_below_gb: (total_gb * 2 / 7).clamp(2, standard.evict_below_gb),
            ..standard
        }
    }
}

/// What the hub does with the balance notice, from the memory of the last one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeStep {
    None,
    /// Send the notice.
    Send,
    /// The condition ended: send one "cleared" line.
    Cleared,
}

/// One machine's notice memory: one notice at most per 24 h while the condition holds, one "cleared" after it, and how
/// long the reclaim counters have stood still.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NoticeMemory {
    sent_at: Option<u64>,
    holding: bool,
    counters: Option<(u64, u64)>,
}

impl NoticeMemory {
    /// Seconds the reclaim count has stood still at NOW (zero when it moved or is unknown).
    pub fn still_s(&mut self, b: &Btrfs, now: u64) -> u64 {
        let Some(count) = b.reclaim_count else {
            self.counters = None;
            return 0;
        };
        match self.counters {
            Some((last, since)) if last == count => now.saturating_sub(since),
            _ => {
                self.counters = Some((count, now));
                0
            }
        }
    }

    /// DUE: the condition holds at NOW.
    pub fn step(&mut self, now: u64, due: bool) -> NoticeStep {
        if due {
            self.holding = true;
            if self.sent_at.is_none_or(|t| now.saturating_sub(t) >= DAY_S) {
                self.sent_at = Some(now);
                NoticeStep::Send
            } else {
                NoticeStep::None
            }
        } else if self.holding {
            self.holding = false;
            NoticeStep::Cleared
        } else {
            NoticeStep::None
        }
    }
}

/// The ids of the items of worktrees that are retired or merged into an integration ref (WORKTREES: each worktree
/// with its item ids). A worktree on an integration ref itself (INTEGRATION) is never one.
pub fn merged_ids(
    worktrees: &[(String, Vec<String>)],
    retired: &BTreeSet<String>,
    merged: &BTreeSet<String>,
    integration: &BTreeSet<String>,
) -> BTreeSet<String> {
    worktrees
        .iter()
        .filter(|(wt, _)| !integration.contains(wt))
        .filter(|(wt, _)| retired.contains(wt) || merged.contains(wt))
        .flat_map(|(_, ids)| ids.iter().cloned())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn item(id: &str, kind: ItemKind, last_used: u64) -> DiskItem {
        DiskItem {
            id: id.into(),
            kind,
            owner: "alpha".into(),
            machine: "m".into(),
            bytes: 1 << 30,
            last_used,
            created: last_used,
            name: None,
            budget_bytes: None,
            shared: 0,
            family: None,
            sizing: Default::default(),
            trust: JobTrust::Private,
        }
    }

    const NOW: u64 = 10_000_000;

    fn state(i: &DiskItem, active: &[&str], pinned: &[&str]) -> ItemState {
        let set = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<BTreeSet<_>>();
        state_of(i, NOW, &set(active), &set(pinned), &DiskRules::standard())
    }

    /// [D] pure (§4.8): build output may go after 24 h unused, everything else after 3 days.
    #[test]
    fn build_output_is_evictable_after_24h_and_the_rest_after_3_days() {
        for k in [ItemKind::BuildDir, ItemKind::Output] {
            assert_eq!(
                state(&item("b", k, NOW - DAY_S + 1), &[], &[]),
                ItemState::Idle
            );
            assert_eq!(
                state(&item("b", k, NOW - DAY_S), &[], &[]),
                ItemState::Evictable
            );
        }
        for k in [
            ItemKind::JobFolder,
            ItemKind::Artifact,
            ItemKind::Slot,
            ItemKind::Cache,
            ItemKind::Image,
        ] {
            assert_eq!(
                state(&item("o", k, NOW - DAY_S), &[], &[]),
                ItemState::Idle,
                "{k:?}"
            );
            assert_eq!(
                state(&item("o", k, NOW - 3 * DAY_S + 1), &[], &[]),
                ItemState::Idle
            );
            assert_eq!(
                state(&item("o", k, NOW - 3 * DAY_S), &[], &[]),
                ItemState::Evictable
            );
        }
        assert_eq!(COMPILER_CACHE_GB, 15);
        let r = DiskRules::standard();
        assert_eq!(
            (r.evict_below_gb, r.stop_below_gb, r.keep_images_per_name),
            (80, 20, 2)
        );
        assert_eq!(r.quota_gb, None);
    }

    /// [D] pure (parallel lines §2.1): every reserved kind has its rule: a stream log never ages, a recording at 30
    /// days, a backup at 3 days.
    #[test]
    fn each_reserved_kind_has_its_rule() {
        assert_eq!(rule_of(ItemKind::StreamLog), KindRule::Pinned);
        assert_eq!(rule_of(ItemKind::Recording), KindRule::RecordingAge);
        assert_eq!(rule_of(ItemKind::RecordsBackup), KindRule::OtherAge);
        assert_eq!(rule_of(ItemKind::StoreBackup), KindRule::OtherAge);
        assert_eq!(rule_of(ItemKind::StreamWorktree), KindRule::OtherAge);
        assert_eq!(
            state(&item("l", ItemKind::StreamLog, 0), &[], &[]),
            ItemState::Pinned
        );
        let month = 30 * DAY_S;
        let rec = |at| state(&item("r", ItemKind::Recording, at), &[], &[]);
        assert_eq!(rec(NOW - month + 1), ItemState::Idle);
        assert_eq!(rec(NOW - month), ItemState::Evictable);
        for k in [ItemKind::RecordsBackup, ItemKind::StoreBackup] {
            assert_eq!(
                state(&item("k", k, NOW - 3 * DAY_S), &[], &[]),
                ItemState::Evictable
            );
        }
        // every kind has a word of its own, and the wire writes it
        let words: BTreeSet<&str> = ItemKind::ALL.iter().map(|k| k.name()).collect();
        assert_eq!(words.len(), ItemKind::ALL.len());
        for k in ItemKind::ALL {
            assert_eq!(
                serde_json::to_string(&k).unwrap(),
                format!("\"{}\"", k.name())
            );
        }
    }

    /// [D] pure (Task 9): the hub pins a slot by its family; the runner's instances of it are all kept. Only slot and
    /// build ids are families: `jobs/a.1` is itself, and one family never names another's instances.
    #[test]
    fn a_pin_on_a_slots_family_covers_its_instances() {
        let fam: BTreeSet<String> = ["slot:abc".to_string(), "build:abc".to_string()].into();
        for id in ["slot:abc", "slot:abc-0", "slot:abc-12", "build:abc-3"] {
            assert!(names(&fam, id), "{id}");
        }
        for id in [
            "slot:abd-0",
            "slot:ab",
            "slot:abc-x",
            "slot:abc-",
            "jobs/abc-0",
            "build:ab-1",
        ] {
            assert!(!names(&fam, id), "{id}");
        }
        let old = item("slot:abc-1", ItemKind::Slot, 0);
        assert_eq!(state(&old, &["slot:abc"], &[]), ItemState::Active);
        assert_eq!(state(&old, &[], &["slot:abc"]), ItemState::Pinned);
        assert_eq!(state(&old, &["slot:other"], &[]), ItemState::Evictable);
    }

    /// [D] pure: active beats pinned beats age.
    #[test]
    fn an_active_or_pinned_item_is_never_evictable() {
        let old = item("s", ItemKind::Slot, 0);
        assert_eq!(state(&old, &[], &[]), ItemState::Evictable);
        assert_eq!(state(&old, &["s"], &[]), ItemState::Active);
        assert_eq!(state(&old, &[], &["s"]), ItemState::Pinned);
        assert_eq!(state(&old, &["s"], &["s"]), ItemState::Active);
        assert_eq!(
            state(&item("l", ItemKind::StreamLog, 0), &["l"], &[]),
            ItemState::Active
        );
    }

    /// [D] the report's classes: per kind, the bytes and the evictable bytes; an unknown folder is never evictable.
    #[test]
    fn classes_sum_per_kind() {
        let items = vec![
            item("a", ItemKind::BuildDir, 0),
            item("b", ItemKind::BuildDir, NOW),
            item("c", ItemKind::Unknown, 0),
        ];
        let pins = Pins::default();
        let c = classes(&items, NOW, &pins, &DiskRules::standard());
        assert_eq!(c.len(), 2);
        assert_eq!(
            (c[0].kind, c[0].items, c[0].bytes, c[0].evictable_bytes),
            (ItemKind::BuildDir, 2, 2 << 30, 1 << 30)
        );
        assert_eq!((c[1].kind, c[1].evictable_bytes), (ItemKind::Unknown, 0));
    }

    fn btrfs(unallocated_gib: u64) -> Btrfs {
        Btrfs {
            uuid: "u-1".into(),
            unallocated: unallocated_gib * GIB,
            data_total: 300 * GIB,
            data_used: 100 * GIB,
            meta_total: 10 * GIB,
            meta_used: 5 * GIB,
            reclaim_count: Some(7),
            reclaim_bytes: Some(1 << 20),
            dynamic_reclaim: Some(true),
        }
    }

    /// [D] pure (Task 28): the shell's levels: under 32 GiB unallocated warns, under 16 a pass runs as if below the
    /// floor, under 4 `io_heavy` jobs wait.
    #[test]
    fn btrfs_levels_follow_the_unallocated_bytes() {
        let at = |g| btrfs_level(&btrfs(g));
        assert_eq!(at(40), BtrfsLevel::Ok);
        assert_eq!(at(32), BtrfsLevel::Ok);
        assert_eq!(at(31), BtrfsLevel::Warn);
        assert_eq!(at(16), BtrfsLevel::Warn);
        assert_eq!(at(15), BtrfsLevel::Floor);
        assert_eq!(at(4), BtrfsLevel::Floor);
        assert_eq!(at(3), BtrfsLevel::Hold);
        assert!(BtrfsLevel::Hold > BtrfsLevel::Floor && BtrfsLevel::Floor > BtrfsLevel::Warn);
        // the slack in data chunks: allocated less used (the "126 GB stuck")
        assert_eq!(btrfs_slack(&btrfs(40)), 200 * GIB);
    }

    /// [D] pure: metadata over 80 % used with under 16 GiB unallocated is its own alarm.
    #[test]
    fn metadata_over_80_pct_with_little_unallocated_alarms() {
        let mut b = btrfs(10);
        b.meta_used = 9 * GIB;
        assert!(btrfs_meta_alarm(&b));
        b.meta_used = 8 * GIB;
        assert!(!btrfs_meta_alarm(&b), "80 % exactly is not over");
        b.meta_used = 9 * GIB;
        b.unallocated = 20 * GIB;
        assert!(!btrfs_meta_alarm(&b), "plenty unallocated");
        let r = FsReading {
            fstype: "btrfs".into(),
            free: 500 * GIB,
            total: 900 * GIB,
            btrfs: Some(btrfs(10)),
            ..FsReading::default()
        };
        let mut meta = r.clone();
        meta.btrfs.as_mut().unwrap().meta_used = 9 * GIB;
        assert_eq!(meta.level(&DiskRules::standard()), FsLevel::Alarm);
    }

    /// [D] pure: the notice comes under 16 GiB unallocated, or with over 50 GiB of slack while the reclaim counters
    /// stood still for an hour; it carries the command for the user, and with `dynamic_reclaim` off the line for it.
    #[test]
    fn the_balance_notice_names_the_command_for_the_user() {
        // 20 GiB unallocated, 200 GiB slack, the counters still for two hours: the slack rule fires
        assert!(btrfs_notice(&btrfs(20), "/srv", 7200).is_some());
        assert!(
            btrfs_notice(&btrfs(20), "/srv", 600).is_none(),
            "the counters moved within the hour"
        );
        let n = btrfs_notice(&btrfs(12), "/srv", 0).expect("under 16 GiB");
        assert_eq!(
            n.command
                .as_deref()
                .map(|c| c.contains("sudo btrfs balance start -dusage=50 /srv")),
            Some(true),
            "{n:?}"
        );
        assert!(n.text.contains("12"), "{}", n.text);
        assert!(!n.command.unwrap().contains("dynamic_reclaim"));
        let mut off = btrfs(12);
        off.dynamic_reclaim = Some(false);
        let n = btrfs_notice(&off, "/srv", 0).unwrap();
        assert!(n.command.unwrap().contains("dynamic_reclaim"));
        let mut small = btrfs(40);
        small.data_total = small.data_used + 10 * GIB;
        assert!(btrfs_notice(&small, "/srv", 9999).is_none());
    }

    /// [D] pure: at most one notice a day while the condition holds, then one "cleared" line.
    #[test]
    fn the_balance_notice_is_sent_once_a_day_and_cleared() {
        let mut m = NoticeMemory::default();
        let day = DAY_S;
        assert_eq!(m.step(1000, false), NoticeStep::None);
        assert_eq!(m.step(1000, true), NoticeStep::Send);
        assert_eq!(m.step(1000 + 3600, true), NoticeStep::None);
        assert_eq!(m.step(1000 + day - 1, true), NoticeStep::None);
        assert_eq!(m.step(1000 + day, true), NoticeStep::Send);
        assert_eq!(m.step(1000 + day + 5, false), NoticeStep::Cleared);
        assert_eq!(m.step(1000 + day + 10, false), NoticeStep::None);
        // a new episode within the day of the last notice waits for the day to pass
        assert_eq!(m.step(1000 + day + 20, true), NoticeStep::None);
        assert_eq!(m.step(1000 + 2 * day, true), NoticeStep::Send);
    }

    /// [D] pure: the counters' stillness is how long the reclaim count has stood at one value.
    #[test]
    fn the_reclaim_counters_stillness_is_measured() {
        let mut m = NoticeMemory::default();
        let mut b = btrfs(40);
        assert_eq!(m.still_s(&b, 100), 0);
        assert_eq!(m.still_s(&b, 4000), 3900);
        b.reclaim_count = Some(8);
        assert_eq!(m.still_s(&b, 4100), 0);
        b.reclaim_count = None;
        assert_eq!(
            m.still_s(&b, 9000),
            0,
            "an unknown counter never reads as still"
        );
    }

    fn fs(free_gib: u64) -> FsReading {
        FsReading {
            mount: "/srv".into(),
            fstype: "ext4".into(),
            free: free_gib * GIB,
            total: 900 * GIB,
            inodes_free: Some(1_000_000),
            inodes_total: Some(2_000_000),
            ..FsReading::default()
        }
    }

    /// [D] pure: bytes against the floors (evict 80 GB warns, stop 20 GB alarms); inodes use the same bars as a share
    /// of the total (ext4 and xfs run out of inodes before bytes).
    #[test]
    fn free_inodes_below_the_bar_warn_like_bytes() {
        let r = DiskRules::standard();
        assert_eq!(fs(200).level(&r), FsLevel::Ok);
        assert_eq!(fs(70).level(&r), FsLevel::Warn);
        assert_eq!(fs(15).level(&r), FsLevel::Alarm);
        let mut f = fs(200);
        f.inodes_free = Some(100_000); // 5 % of 2 M
        assert_eq!(f.level(&r), FsLevel::Warn);
        f.inodes_free = Some(10_000); // 0.5 %
        assert_eq!(f.level(&r), FsLevel::Alarm);
        f.inodes_free = Some(400_000);
        assert_eq!(f.level(&r), FsLevel::Ok);
        f.inodes_total = Some(0); // a filesystem with no inode count (btrfs, zfs): never judged by it
        f.inodes_free = Some(0);
        assert_eq!(f.level(&r), FsLevel::Ok);
    }

    /// [D] pure: the smallest of the free space and the quota is what may be written.
    #[test]
    fn a_quota_smaller_than_free_space_wins() {
        let mut f = fs(500);
        assert_eq!(f.effective_free(), 500 * GIB);
        f.quota_free = Some(30 * GIB);
        assert_eq!(f.effective_free(), 30 * GIB);
        assert_eq!(f.level(&DiskRules::standard()), FsLevel::Warn);
        f.quota_free = Some(900 * GIB);
        assert_eq!(f.effective_free(), 500 * GIB);
    }

    /// [D] pure: a read-only flip alarms and holds every job that writes there.
    #[test]
    fn a_remount_ro_flip_holds_writers_and_alarms() {
        let mut f = fs(500);
        assert!(!f.health().read_only);
        f.read_only = true;
        assert_eq!(f.level(&DiskRules::standard()), FsLevel::Alarm);
        assert!(f.health().read_only);
    }

    /// [D] pure: what admission reads of the work disk: btrfs's unallocated bytes, the network flag, the ro flip.
    #[test]
    fn health_carries_what_admission_reads() {
        let mut f = fs(500);
        f.btrfs = Some(btrfs(3));
        f.network = true;
        assert_eq!(
            f.health(),
            DiskHealth {
                unallocated: Some(3 * GIB),
                network: true,
                read_only: false
            }
        );
    }

    /// [D] pure: on a hosted machine (about 14 GB) the floors scale to it: stop 2 GB, evict (warn) 4 GB; a big
    /// machine keeps the standard rules, and so does a small one that is not hosted.
    #[test]
    fn hosted_floors_scale_to_the_machine() {
        let h = DiskRules::for_machine(14, true);
        assert_eq!((h.stop_below_gb, h.evict_below_gb), (2, 4));
        assert_eq!(DiskRules::for_machine(14, false), DiskRules::standard());
        let big = DiskRules::for_machine(2000, true);
        assert_eq!(
            (big.stop_below_gb, big.evict_below_gb),
            (20, 80),
            "never above the standard floors"
        );
        assert_eq!(DiskRules::for_machine(0, true).stop_below_gb, 1);
    }

    /// [D] pure: a merged or retired worktree's items are named; one on an integration ref never is.
    #[test]
    fn merged_ids_name_retired_and_merged_worktrees_but_never_an_integration_one() {
        let wts = vec![
            ("/w/a".to_string(), vec!["slot:a-0".to_string()]),
            ("/w/b".to_string(), vec!["slot:b-0".to_string()]),
            ("/w/c".to_string(), vec!["slot:c-0".to_string()]),
            ("/w/rel".to_string(), vec!["slot:rel-0".to_string()]),
        ];
        let set = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>();
        let got = merged_ids(
            &wts,
            &set(&["/w/a"]),
            &set(&["/w/b", "/w/rel"]),
            &set(&["/w/rel"]),
        );
        assert_eq!(got, set(&["slot:a-0", "slot:b-0"]));
    }

    /// [D] pure: a merged id is a set of its own; a family names its instances like the other sets do.
    #[test]
    fn a_merged_family_names_its_instances() {
        let merged: BTreeSet<String> = ["slot:abc".to_string()].into();
        assert!(names(&merged, "slot:abc-3"));
        assert!(!names(&merged, "slot:abd-3"));
    }
}
