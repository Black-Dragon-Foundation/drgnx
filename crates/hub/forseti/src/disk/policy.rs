//! The disk policy (spec §5.2, §5.3, §5.4): every floor, budget and rule resolved against the size of the disk, and the
//! child shares of projects (§5.4.1). Pure: the settings are read elsewhere and arrive as a [`RawPolicy`].
//!
//! - [`resolve`] turns the raw parent policy into a [`DiskPolicy`] in bytes. The defaults scale with the disk (a share
//!   of its size, between a lower and an upper clamp); a joined rule that is out of order falls back to the built-in
//!   values and returns a [`Notice`].
//! - [`child_budgets`] and [`clamp_child`] give a project its part of a kind's budget and keep its values inside its
//!   parent's.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{DAY_S, GB, ItemKind};
use crate::model::MachineRole;

/// A size as a setting writes it. Percent values are the number the user wrote (`2%` is `Pct(2.0)`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Size {
    /// A share of the disk (or, for a folder cap, of `total`).
    Pct(f64),
    Bytes(u64),
    /// The floor before it plus a share of the disk (`clean-to = "+4%"`).
    PlusPct(f64),
}

/// A size setting: `N%`, `+N%`, `NGB` (10^9 bytes) or `NGiB` (2^30 bytes); `N` may have a fraction.
pub fn parse_size(s: &str) -> villa::Result<Size> {
    let bad =
        || villa::Error::invalid(format!("{s:?} is not a size: write 2%, +4%, 20GB or 20GiB"));
    let (plus, rest) = match s.strip_prefix('+') {
        Some(rest) => (true, rest),
        None => (false, s),
    };
    if let Some(num) = rest.strip_suffix('%') {
        let p = number(num).ok_or_else(bad)?;
        if p > 100.0 {
            return Err(bad());
        }
        return Ok(if plus { Size::PlusPct(p) } else { Size::Pct(p) });
    }
    if plus {
        return Err(bad());
    }
    let (num, unit) = if let Some(n) = rest.strip_suffix("GiB") {
        (n, (1u64 << 30) as f64)
    } else if let Some(n) = rest.strip_suffix("GB") {
        (n, GB as f64)
    } else {
        return Err(bad());
    };
    let v = number(num).ok_or_else(bad)?;
    Ok(Size::Bytes((v * unit) as u64))
}

/// A number of digits with an optional fraction: no sign, no space, no exponent.
fn number(s: &str) -> Option<f64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return None;
    }
    s.parse::<f64>().ok().filter(|v| v.is_finite())
}

/// A time setting in seconds: `Ns`, `Nm`, `Nh` or `Nd`, `N` a whole number.
pub fn parse_duration(s: &str) -> villa::Result<u64> {
    let bad = || villa::Error::invalid(format!("{s:?} is not a time: write 30s, 15m, 2h or 3d"));
    let (num, unit) = if let Some(n) = s.strip_suffix('s') {
        (n, 1)
    } else if let Some(n) = s.strip_suffix('m') {
        (n, 60)
    } else if let Some(n) = s.strip_suffix('h') {
        (n, 3600)
    } else if let Some(n) = s.strip_suffix('d') {
        (n, DAY_S)
    } else {
        return Err(bad());
    };
    if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad());
    }
    num.parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(unit))
        .ok_or_else(bad)
}

/// The order in which the items of a kind go when the kind must give space (spec §5.3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Style {
    /// Lowest value first.
    #[default]
    Value,
    /// Least recently used first.
    Lru,
    /// Never by budget, age or value: only the stop floor and the owner's quota take it.
    Never,
}

/// How the free-space check for writers outside drgnx runs (spec §6.3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Check {
    /// One to 30 minutes, by the fill rate.
    #[default]
    Auto,
    /// Never: passes start on events only.
    Events,
    /// Every this many seconds.
    Every(u64),
}

/// One kind's rules, resolved (spec §5.3). Bytes and seconds; a share is a fraction of `total`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct KindPolicy {
    /// The kind's soft share of `total` (0 to 1). Only the kind that stands for its budget class holds one
    /// ([`class_of`]).
    pub share: f64,
    /// A hard cap that binds always.
    pub max: Option<u64>,
    pub style: Style,
    /// Goes once unused this long, at any free space.
    pub max_age_s: Option<u64>,
    /// The newest this many per name never go by budget or value.
    pub keep_newest: Option<u32>,
    /// Goes this long after its owner ends it, at any free space.
    pub keep_s: Option<u64>,
    /// Never goes within this long of its last use, except at the stop floor.
    pub min_age_s: u64,
    pub half_life_s: u64,
    /// CPU-seconds per gigabyte, until a cost is measured.
    pub cost_prior: f64,
    /// A report reads an item of this kind as evictable once it was unused this long ([`super::state_of`]). It removes
    /// nothing: `max_age_s` does that. None: the kind never ages and reads as pinned.
    #[serde(default)]
    pub idle_s: Option<u64>,
}

/// The built-in rules of kind K (spec §5.2, §5.3, §11 answer 1).
pub fn defaults_kind(k: ItemKind) -> KindPolicy {
    let share = match k {
        ItemKind::Output => 0.45,
        ItemKind::Artifact => 0.20,
        ItemKind::Cache | ItemKind::Image => 0.15,
        ItemKind::JobFolder => 0.05,
        _ => 0.0,
    };
    // a version goes by `versions_to_drop` (the running one, newer ones and held ones stay), never by value
    // a shadow repository and a vector cache are reported only: their owners remove inside them; the blob store goes
    // by the removal event of the artifact copies that hold its files, never by value
    let style = match k {
        ItemKind::StreamLog
        | ItemKind::RecordsBackup
        | ItemKind::StoreBackup
        | ItemKind::ShadowRepo
        | ItemKind::VectorCache
        | ItemKind::Blobs
        | ItemKind::Version => Style::Never,
        _ => Style::Value,
    };
    let max_age_s = match k {
        ItemKind::Recording => Some(30 * DAY_S),
        ItemKind::Telemetry => Some(14 * DAY_S),
        // a mirror is touched at each job that uses it (`mirror::used`): one no job used for 14 days is no current
        // pack's or fixture's, and goes (an old fixture mirror, the `git/` fold of the reconcile)
        ItemKind::Mirror => Some(14 * DAY_S),
        _ => None,
    };
    let keep_newest = match k {
        ItemKind::Image => Some(2),
        ItemKind::Version | ItemKind::Model => Some(1),
        _ => None,
    };
    // what a report calls evictable (§4.8): build output after 24 h, a recording after 30 days, every other kind after
    // 3 days; a kind that is reported only or never goes by age has none (it reads as pinned)
    let idle_s = match k {
        ItemKind::BuildDir | ItemKind::Output => Some(DAY_S),
        ItemKind::Recording => Some(30 * DAY_S),
        ItemKind::StreamLog
        | ItemKind::Version
        | ItemKind::ShadowRepo
        | ItemKind::VectorCache
        | ItemKind::Blobs => None,
        _ => Some(3 * DAY_S),
    };
    KindPolicy {
        share,
        max: None,
        style,
        max_age_s,
        keep_newest,
        keep_s: (k == ItemKind::JobFolder).then_some(DAY_S),
        min_age_s: 15 * 60,
        half_life_s: 3 * DAY_S,
        cost_prior: 600.0,
        idle_s,
    }
}

/// The built-in policy of a disk of TOTAL bytes and a ROLE: no setting and no owner cap.
pub fn builtin(total: u64, role: MachineRole) -> DiskPolicy {
    resolve(total, role, &RawPolicy::default(), OwnerCaps::default()).0
}

/// The kind that stands for K's budget class: a job folder, a slot and a build dir share the `work` budget, held
/// under `JobFolder`; the blob store shares the `artifact` budget (its bytes are the artifacts' files that two copies or
/// more hold, so the class budget binds and the plan evicts the copies); every other kind is its own class.
pub fn class_of(k: ItemKind) -> ItemKind {
    match k {
        ItemKind::Slot | ItemKind::BuildDir => ItemKind::JobFolder,
        ItemKind::Blobs => ItemKind::Artifact,
        other => other,
    }
}

/// One kind's settings as read: each field is set or not.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RawKind {
    pub share: Option<f64>,
    pub max: Option<Size>,
    pub style: Option<Style>,
    pub max_age_s: Option<u64>,
    pub keep_newest: Option<u32>,
    pub keep_s: Option<u64>,
    pub min_age_s: Option<u64>,
    pub half_life_s: Option<u64>,
    pub cost_prior: Option<f64>,
}

/// The parent policy as the settings give it (`disk.*`, read with no project scope): each field is set or not, and
/// `from` names where each set key came from (`disk.stop-floor` to `user settings.toml:12`) for the notices.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RawPolicy {
    pub stop_floor: Option<Size>,
    pub clean_below: Option<Size>,
    pub clean_to: Option<Size>,
    /// None: `auto`.
    pub total: Option<Size>,
    /// None: `auto`.
    pub reserve: Option<Size>,
    /// The most bytes a plain copy of a build result may take where the file system neither clones nor overlays.
    pub share_copy_cap: Option<Size>,
    /// The most parts of a build's result ([`crate::share::STACK_MAX`]).
    pub stack_max: Option<u32>,
    pub max_removals: Option<u32>,
    pub max_pass_s: Option<u64>,
    pub pace_io_pct: Option<f64>,
    pub pace_max_s: Option<u64>,
    pub idle_delay_s: Option<u64>,
    pub check: Option<Check>,
    /// `disk.first-check`, `disk.measure-budget`, `disk.foreign-budget`: the runner's free-space timer (R4).
    pub first_check_s: Option<u64>,
    pub measure_budget_s: Option<u64>,
    pub foreign_budget_s: Option<u64>,
    pub keep_uncollected_s: Option<u64>,
    /// The part of a kind's budget kept for projects that set no share (0 to 1).
    pub unset_floor: Option<f64>,
    /// `disk.report-paths`.
    pub report_paths: Vec<String>,
    /// `disk.kinds.store-backup.keep-weekly`: the Sundays [`rotation`] keeps.
    pub keep_weekly: Option<u32>,
    /// `disk.kinds.store-backup.keep-sets`: the update's backup sets [`rotation`] keeps.
    pub keep_sets: Option<u32>,
    pub kinds: BTreeMap<ItemKind, RawKind>,
    pub from: BTreeMap<String, String>,
}

/// How many backups urdr's rotation keeps (spec §12): the newest `daily` copies and the `weekly` newest Sundays of the
/// nightly copies and the records backups, the update's newest `sets` backup sets, and what those sets may use together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rotation {
    pub daily: u32,
    pub weekly: u32,
    pub sets: u32,
    pub max_bytes: u64,
}

/// The one rotation of every backup that urdr removes, from the `disk.kinds.store-backup` keys in PARENT (`keep-newest`
/// is the daily count; `max`, a size in bytes). These are the only built-in numbers of the rotation.
pub fn rotation(parent: &RawPolicy) -> Rotation {
    let kind = parent.kinds.get(&ItemKind::StoreBackup);
    Rotation {
        daily: kind.and_then(|k| k.keep_newest).unwrap_or(7),
        weekly: parent.keep_weekly.unwrap_or(4),
        sets: parent.keep_sets.unwrap_or(3),
        max_bytes: match kind.and_then(|k| k.max) {
            Some(Size::Bytes(b)) => b,
            _ => 5 << 30,
        },
    }
}

/// The built-in values of the hub's own machine (its sources, spec §12): a finished job folder stays 14 days (a graph
/// row of a job points to its log) and none goes within an hour of its end, so its wake can still read the result; a
/// model revision that is not the newest and a debugger run go after 14 days unused; all debugger runs together keep at
/// most 4 GB.
pub fn hub_defaults() -> RawPolicy {
    let mut raw = RawPolicy::default();
    raw.kinds.insert(
        ItemKind::JobFolder,
        RawKind {
            keep_s: Some(14 * DAY_S),
            max_age_s: Some(14 * DAY_S),
            min_age_s: Some(3600),
            ..RawKind::default()
        },
    );
    raw.kinds.insert(
        ItemKind::Model,
        RawKind {
            max_age_s: Some(14 * DAY_S),
            ..RawKind::default()
        },
    );
    raw.kinds.insert(
        ItemKind::DebugRun,
        RawKind {
            max: Some(Size::Bytes(4 * GB)),
            max_age_s: Some(14 * DAY_S),
            ..RawKind::default()
        },
    );
    // the hub's install keeps its `previous` version and three more (a runner's bundles keep one)
    raw.kinds.insert(
        ItemKind::Version,
        RawKind {
            keep_newest: Some(4),
            ..RawKind::default()
        },
    );
    raw
}

/// The owner's caps (`runner.conf`), in bytes: they win over every setting, in the direction of more free space only.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OwnerCaps {
    /// Caps `total`.
    pub quota: Option<u64>,
    /// Raises the stop floor.
    pub floor: Option<u64>,
}

/// A project's child policy (spec §5.4.1), as the resolver of the hub built it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ChildPolicy {
    /// The project's child share of each class's budget (0 to 1).
    pub share: BTreeMap<ItemKind, f64>,
    /// The project's values for the keys that lower: `max`, `max_age_s`, `keep_newest`, `style`.
    pub kinds: BTreeMap<ItemKind, KindPolicy>,
}

/// The bytes of one slice of a tree removal: 256 MiB ([`DiskPolicy::slice_bytes`]).
pub const SLICE_BYTES: u64 = 256 << 20;

fn default_share_copy_cap() -> u64 {
    crate::share::COPY_CAP_BYTES
}

fn default_stack_max() -> u32 {
    crate::share::STACK_MAX
}

fn default_slice_bytes() -> u64 {
    SLICE_BYTES
}

/// `disk.first-check`: the first free-space check after the runner's start, seconds.
pub const FIRST_CHECK_S: u64 = 60;
/// `disk.measure-budget`: how long one look may spend sizing the register's new items, seconds (one item at least).
pub const MEASURE_BUDGET_S: u64 = 5;
/// `disk.foreign-budget`: how long a report may spend sizing the user's `disk.report-paths`, seconds.
pub const FOREIGN_BUDGET_S: u64 = 5;

fn default_first_check_s() -> u64 {
    FIRST_CHECK_S
}

fn default_measure_budget_s() -> u64 {
    MEASURE_BUDGET_S
}

fn default_foreign_budget_s() -> u64 {
    FOREIGN_BUDGET_S
}

/// A policy, resolved against the disk's size `T` (every size in bytes). The runner stores it, with its `hash`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DiskPolicy {
    /// Below this much free, running jobs stop and everything not active or user-pinned goes (`S`).
    pub stop_floor: u64,
    /// Below this much free, cleanup starts (`F_low`).
    pub clean_below: u64,
    /// Cleanup that started goes on until this much is free (`F_high`).
    pub clean_to: u64,
    /// What drgnx may keep on the machine, all kinds.
    pub total: u64,
    /// Steps 3 and 5 never take drgnx below this.
    pub reserve: u64,
    /// A plain copy of a build result is made only up to this many bytes, where the file system neither clones nor
    /// overlays ([`crate::share`]). A policy of an older hub has none: the default (audit C8).
    #[serde(default = "default_share_copy_cap")]
    pub share_copy_cap: u64,
    /// The most parts of a build's result: one of this many is joined into one flat folder ([`crate::results::Depth`]). A
    /// policy of an older hub has none: the default.
    #[serde(default = "default_stack_max")]
    pub stack_max: u32,
    /// The owner's quota, when one is set: step 2 takes what is over it.
    pub quota: Option<u64>,
    pub max_removals: u32,
    pub max_pass_s: u64,
    pub pace_io_pct: f64,
    pub pace_max_s: u64,
    /// A tree removal goes in slices of this many bytes (and one entry more; the bytes also set the most entries of a
    /// slice), the wait for IO pressure between them ([`SLICE_BYTES`]): one big tree never holds a pass for as long as it
    /// takes to remove. Not a setting: the resolver gives every policy the same.
    #[serde(default = "default_slice_bytes")]
    pub slice_bytes: u64,
    pub idle_delay_s: u64,
    pub check: Check,
    /// The first free-space check after the runner's start, seconds (`first-check`).
    #[serde(default = "default_first_check_s")]
    pub first_check_s: u64,
    /// How long one look may spend sizing the register's new items, seconds; it sizes one item at least
    /// (`measure-budget`).
    #[serde(default = "default_measure_budget_s")]
    pub measure_budget_s: u64,
    /// How long a report may spend sizing the user's report paths, seconds (`foreign-budget`).
    #[serde(default = "default_foreign_budget_s")]
    pub foreign_budget_s: u64,
    /// A job folder its hub has not collected stays this long; after it, only the stop floor may take it first
    /// (`keep-uncollected`).
    pub keep_uncollected_s: u64,
    pub kinds: BTreeMap<ItemKind, KindPolicy>,
    pub projects: BTreeMap<String, ChildPolicy>,
    /// The part of a kind's budget kept for projects that set no share (`disk.unset-floor`, 0 to 1).
    #[serde(default)]
    pub unset_floor: f64,
    /// Paths outside drgnx's folders that a report sizes and shows, never removes (`disk.report-paths`).
    #[serde(default)]
    pub report_paths: Vec<String>,
    /// What the resolver changed or ignored, with the provenance of each setting (`runner disk why` shows it).
    #[serde(default)]
    pub notices: Vec<Notice>,
    /// A hash of every other field: the runner keys its stored policy by it.
    pub hash: String,
}

impl DiskPolicy {
    /// The hash of every other field, set: call it after the last change of the policy.
    pub fn seal(&mut self) {
        self.hash = String::new();
        let digest = Sha256::digest(format!("{self:?}").as_bytes());
        self.hash = digest.iter().take(16).map(|b| format!("{b:02x}")).collect();
    }

    /// Kind K's rules (the built-in ones when the policy holds none).
    pub fn kind(&self, k: ItemKind) -> KindPolicy {
        self.kinds
            .get(&k)
            .cloned()
            .unwrap_or_else(|| defaults_kind(k))
    }

    /// The soft budget of K's class, bytes: its share of `total`.
    pub fn budget(&self, k: ItemKind) -> u64 {
        (self.kind(class_of(k)).share * self.total as f64) as u64
    }
}

/// A finding of the resolver: a setting the resolver changed, with where it came from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notice {
    /// The setting's key (`disk.stop-floor`).
    pub key: String,
    /// What was found and what stands now, with both provenances.
    pub text: String,
}

/// The policy for a disk of T bytes under PROFILE: the built-in values scaled to T, PARENT over them, CAPS over all.
///
/// - Floors: `S` 2 %, `F_low` 8 %, `F_high` = `F_low` + 4 %, each between a lower and an upper clamp (spec §5.2). The
///   lower clamps shrink on a disk under 56 GB, so a 14 GB hosted disk keeps the floors it has today.
/// - A floor chain out of order (`S < F_low < F_high < T`) falls back to the built-in three together; kind shares
///   over 100 % scale to 100 %. Each case returns a [`Notice`].
/// - The owner's quota only lowers `total`; the owner's floor only raises `S` (and the two floors above it with it).
pub fn resolve(
    t: u64,
    role: MachineRole,
    parent: &RawPolicy,
    caps: OwnerCaps,
) -> (DiskPolicy, Vec<Notice>) {
    let mut notices = Vec::new();
    let from = |key: &str| {
        parent
            .from
            .get(key)
            .cloned()
            .unwrap_or_else(|| "built-in".to_string())
    };

    // the floors: each between a lower and an upper clamp; the lower clamps shrink on a disk under 56 GB
    let pct = |p: f64| (t as f64 * p / 100.0) as u64;
    let sevenths = |n: u64| t / 7 * n;
    let (s_lo, f_lo, g_lo) = (
        (2 * GB).min(sevenths(1)),
        (8 * GB).min(sevenths(2)),
        (4 * GB).min(sevenths(1)),
    );
    let builtin = {
        let s = pct(2.0).clamp(s_lo, 20 * GB);
        let low = pct(8.0).clamp(f_lo, 80 * GB);
        (s, low, low + pct(4.0).clamp(g_lo, 40 * GB))
    };
    let stop = match parent.stop_floor {
        None => builtin.0,
        Some(Size::Bytes(b)) => b,
        Some(Size::Pct(p) | Size::PlusPct(p)) => pct(p).clamp(s_lo, 20 * GB),
    };
    let low = match parent.clean_below {
        None => builtin.1,
        Some(Size::Bytes(b)) => b,
        Some(Size::Pct(p) | Size::PlusPct(p)) => pct(p).clamp(f_lo, 80 * GB),
    };
    let high = match parent.clean_to {
        None => low + pct(4.0).clamp(g_lo, 40 * GB),
        Some(Size::PlusPct(p)) => low + pct(p).clamp(g_lo, 40 * GB),
        Some(Size::Pct(p)) => pct(p),
        Some(Size::Bytes(b)) => b,
    };
    let (mut stop, mut low, mut high) = (stop, low, high);
    if !(stop < low && low < high && high < t) {
        notices.push(Notice {
            key: "disk.floors".into(),
            text: format!(
                "the floors are out of order for a disk of {} bytes: stop-floor {stop} ({}), clean-below {low} ({}), \
                 clean-to {high} ({}); the built-in three stand",
                t,
                from("disk.stop-floor"),
                from("disk.clean-below"),
                from("disk.clean-to"),
            ),
        });
        (stop, low, high) = builtin;
    }
    // the owner's floor only raises: the three move up together
    if let Some(floor) = caps.floor
        && floor > stop
    {
        let up = floor - stop;
        (stop, low, high) = (stop + up, low + up, high + up);
    }

    let auto_total = match role {
        MachineRole::Dedicated => pct(50.0),
        MachineRole::Shared => pct(25.0),
    };
    let mut total = match parent.total {
        Some(Size::Pct(p)) => pct(p),
        Some(Size::Bytes(b)) => b,
        Some(Size::PlusPct(_)) | None => auto_total,
    }
    .min(t);
    if let Some(quota) = caps.quota {
        total = total.min(quota);
    }
    let reserve = match parent.reserve {
        Some(Size::Pct(p)) => pct(p),
        Some(Size::Bytes(b)) => b,
        Some(Size::PlusPct(_)) | None => pct(5.0).min(total / 4),
    }
    .min(total);
    let share_copy_cap = match parent.share_copy_cap {
        Some(Size::Pct(p)) => (total as f64 * p / 100.0) as u64,
        Some(Size::Bytes(b)) => b,
        Some(Size::PlusPct(_)) | None => crate::share::COPY_CAP_BYTES,
    };

    let mut kinds = BTreeMap::new();
    for k in ItemKind::ALL {
        let mut kp = defaults_kind(k);
        if let Some(raw) = parent.kinds.get(&k) {
            kp.max = match raw.max {
                Some(Size::Bytes(b)) => Some(b),
                Some(Size::Pct(p)) => Some((total as f64 * p / 100.0) as u64),
                Some(Size::PlusPct(_)) | None => kp.max,
            };
            kp.style = raw.style.unwrap_or(kp.style);
            kp.max_age_s = raw.max_age_s.or(kp.max_age_s);
            kp.keep_newest = raw.keep_newest.or(kp.keep_newest);
            kp.keep_s = raw.keep_s.or(kp.keep_s);
            kp.min_age_s = raw.min_age_s.unwrap_or(kp.min_age_s);
            kp.half_life_s = raw.half_life_s.unwrap_or(kp.half_life_s);
            kp.cost_prior = raw.cost_prior.unwrap_or(kp.cost_prior);
            // a share belongs to the kind that stands for its class
            if class_of(k) == k {
                kp.share = raw.share.unwrap_or(kp.share);
            }
        }
        kinds.insert(k, kp);
    }
    let sum: f64 = ItemKind::ALL
        .iter()
        .filter(|k| class_of(**k) == **k)
        .map(|k| kinds[k].share)
        .sum();
    if sum > 1.0 + 1e-9 {
        let set: Vec<String> = ItemKind::ALL
            .iter()
            .filter(|k| parent.kinds.get(k).is_some_and(|r| r.share.is_some()))
            .map(|k| {
                let key = format!("disk.kinds.{}.share", k.name());
                format!("{key} ({})", from(&key))
            })
            .collect();
        notices.push(Notice {
            key: "disk.kinds.*.share".into(),
            text: format!(
                "the kind shares add up to {:.0} %, over 100 %; each scales down to fit (set: {})",
                sum * 100.0,
                set.join(", ")
            ),
        });
        for k in ItemKind::ALL {
            if class_of(k) == k
                && let Some(kp) = kinds.get_mut(&k)
            {
                kp.share /= sum;
            }
        }
    }

    let mut policy = DiskPolicy {
        stop_floor: stop,
        clean_below: low,
        clean_to: high,
        total,
        reserve,
        share_copy_cap,
        stack_max: parent.stack_max.unwrap_or(crate::share::STACK_MAX),
        quota: caps.quota,
        max_removals: parent.max_removals.unwrap_or(64),
        max_pass_s: parent.max_pass_s.unwrap_or(60),
        pace_io_pct: parent.pace_io_pct.unwrap_or(20.0),
        pace_max_s: parent.pace_max_s.unwrap_or(60),
        slice_bytes: SLICE_BYTES,
        idle_delay_s: parent.idle_delay_s.unwrap_or(120),
        check: parent.check.unwrap_or_default(),
        first_check_s: parent.first_check_s.unwrap_or(FIRST_CHECK_S),
        measure_budget_s: parent.measure_budget_s.unwrap_or(MEASURE_BUDGET_S),
        foreign_budget_s: parent.foreign_budget_s.unwrap_or(FOREIGN_BUDGET_S),
        keep_uncollected_s: parent.keep_uncollected_s.unwrap_or(3 * DAY_S),
        kinds,
        projects: BTreeMap::new(),
        unset_floor: parent.unset_floor.unwrap_or(0.2),
        report_paths: parent.report_paths.clone(),
        notices: Vec::new(),
        hash: String::new(),
    };
    policy.seal();
    (policy, notices)
}

/// A clamp of a child's value to its parent's (spec §5.4.1): the key, what the child asked, what stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Clamped {
    pub key: &'static str,
    pub asked: String,
    pub used: String,
}

/// The child budgets of one kind's budget B_K (spec §5.4.1 steps 2 and 3): CLAIMS are the projects' shares (fractions);
/// UNSET_EXIST: a project with no share has items of the kind; UNSET_FLOOR the part kept for such projects.
///
/// Returns each claiming project's budget, and what is left for the projects with no share to compete for. The claims
/// scale by `min(1, (1 − u) / Σ)` while a project with no share exists (by `min(1, 1 / Σ)` when none does), and the
/// remainder is `B_K × max(u, 1 − Σ)` while one exists.
pub fn child_budgets(
    b_k: u64,
    claims: &BTreeMap<String, f64>,
    unset_exist: bool,
    unset_floor: f64,
) -> (BTreeMap<String, u64>, u64) {
    let sum: f64 = claims.values().sum();
    let room = if unset_exist { 1.0 - unset_floor } else { 1.0 };
    let scale = if sum > 0.0 {
        (room / sum).min(1.0)
    } else {
        1.0
    };
    let each = claims
        .iter()
        .map(|(project, share)| (project.clone(), (b_k as f64 * share * scale) as u64))
        .collect();
    let rest = if unset_exist {
        unset_floor.max(1.0 - sum)
    } else {
        1.0 - sum.min(1.0)
    };
    (each, (b_k as f64 * rest) as u64)
}

/// CHILD's values inside PARENT's: a `max-age` or a `keep-newest` above the parent's takes the parent's (a `keep-newest`
/// under a parent with none is dropped), a `max` above the parent's `max` too, and the style `never` becomes the
/// parent's. Each change is named.
pub fn clamp_child(parent: &KindPolicy, child: &KindPolicy) -> (KindPolicy, Vec<Clamped>) {
    let mut out = child.clone();
    let mut clamped = Vec::new();
    let mut note = |key: &'static str, asked: String, used: String| {
        clamped.push(Clamped { key, asked, used });
    };
    if let (Some(asked), Some(cap)) = (child.max_age_s, parent.max_age_s)
        && asked > cap
    {
        out.max_age_s = Some(cap);
        note("max-age", format!("{asked}s"), format!("{cap}s"));
    }
    if let (Some(asked), Some(cap)) = (child.max, parent.max)
        && asked > cap
    {
        out.max = Some(cap);
        note("max", format!("{asked}"), format!("{cap}"));
    }
    if let Some(asked) = child.keep_newest {
        match parent.keep_newest {
            Some(cap) if asked > cap => {
                out.keep_newest = Some(cap);
                note("keep-newest", asked.to_string(), cap.to_string());
            }
            None => {
                out.keep_newest = None;
                note("keep-newest", asked.to_string(), "none".into());
            }
            Some(_) => {}
        }
    }
    if child.style == Style::Never && parent.style != Style::Never {
        out.style = parent.style;
        note("style", "never".into(), format!("{:?}", parent.style));
    }
    (out, clamped)
}
