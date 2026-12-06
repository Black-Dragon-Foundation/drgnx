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

use super::{DAY_S, ItemKind};
use crate::model::Profile;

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
pub fn parse_size(_s: &str) -> villa::Result<Size> {
    Ok(Size::Bytes(0))
}

/// A time setting in seconds: `Ns`, `Nm`, `Nh` or `Nd`, `N` a whole number.
pub fn parse_duration(_s: &str) -> villa::Result<u64> {
    Ok(0)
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
    let style = match k {
        ItemKind::StreamLog | ItemKind::RecordsBackup | ItemKind::StoreBackup => Style::Never,
        _ => Style::Value,
    };
    KindPolicy {
        share,
        max: None,
        style,
        max_age_s: (k == ItemKind::Recording).then_some(30 * DAY_S),
        keep_newest: (k == ItemKind::Image).then_some(2),
        keep_s: (k == ItemKind::JobFolder).then_some(DAY_S),
        min_age_s: 15 * 60,
        half_life_s: 3 * DAY_S,
        cost_prior: 600.0,
    }
}

/// The kind that stands for K's budget class: a job folder, a slot and a build dir share the `work` budget, held
/// under `JobFolder`; every other kind is its own class.
pub fn class_of(k: ItemKind) -> ItemKind {
    match k {
        ItemKind::Slot | ItemKind::BuildDir => ItemKind::JobFolder,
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
    pub folder_cap: Option<Size>,
    pub max_removals: Option<u32>,
    pub max_pass_s: Option<u64>,
    pub pace_io_pct: Option<f64>,
    pub pace_max_s: Option<u64>,
    pub idle_delay_s: Option<u64>,
    pub check: Option<Check>,
    pub kinds: BTreeMap<ItemKind, RawKind>,
    pub from: BTreeMap<String, String>,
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
    /// One pool folder over this is trimmed before any folder goes.
    pub folder_cap: u64,
    /// The owner's quota, when one is set: step 2 takes what is over it.
    pub quota: Option<u64>,
    pub max_removals: u32,
    pub max_pass_s: u64,
    pub pace_io_pct: f64,
    pub pace_max_s: u64,
    pub idle_delay_s: u64,
    pub check: Check,
    pub kinds: BTreeMap<ItemKind, KindPolicy>,
    pub projects: BTreeMap<String, ChildPolicy>,
    /// A hash of every other field: the runner keys its stored policy by it.
    pub hash: String,
}

impl DiskPolicy {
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
#[derive(Clone, Debug, PartialEq, Eq)]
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
    _t: u64,
    _profile: Profile,
    _parent: &RawPolicy,
    _caps: OwnerCaps,
) -> (DiskPolicy, Vec<Notice>) {
    (DiskPolicy::default(), Vec::new())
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
    _b_k: u64,
    _claims: &BTreeMap<String, f64>,
    _unset_exist: bool,
    _unset_floor: f64,
) -> (BTreeMap<String, u64>, u64) {
    (BTreeMap::new(), 0)
}

/// CHILD's values inside PARENT's: a `max-age` or a `keep-newest` above the parent's takes the parent's (a `keep-newest`
/// under a parent with none is dropped), a `max` above the parent's `max` too, and the style `never` becomes the
/// parent's. Each change is named.
pub fn clamp_child(_parent: &KindPolicy, child: &KindPolicy) -> (KindPolicy, Vec<Clamped>) {
    (child.clone(), Vec::new())
}
