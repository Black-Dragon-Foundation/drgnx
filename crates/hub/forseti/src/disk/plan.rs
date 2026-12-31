//! The plan of one disk pass (spec §5.3): which items go, in which order, and why. Pure: free space, the trash not yet
//! emptied, the items, the pins and the time are arguments; the runner's host carries the plan out.
//!
//! Six steps, each only while it is needed, and none ever names an active item or a `Unknown` one:
//!
//! 1. below the stop floor `S`: everything not active or user-pinned, lowest value first, no `min-age`; a queued job's
//!    pin goes after every unpinned item, and `never` items last of all;
//! 2. over the owner's quota: the free items, the cheap to make again first (a running job's item, a queued job's pin,
//!    a user's pin and an item within its `min-age` stay: placement spec §7.2); in a
//!    class the role most over its budget first ([`super::roles`]);
//! 3. below `F_low`: the classes over their share first, then every kind in its style's order, until `F_high`, never
//!    under the reserve; `never` items are skipped;
//! 4. a kind over its hard `max`: that kind, in its style's order, until under;
//! 5. `total` over: the classes over their share first, until under, never under the reserve;
//! 6. `max-age` and `keep` items that are due, at any free space.
//!
//! In every step the dead items ([`PlanPins::dead`]: nothing can use them again) come before the others, whatever
//! their value; the others keep the value order.
//!
//! Steps 2, 4 and 5 are budgets, not free space: a budget that every item that may go for it together cannot meet is
//! reported ([`Shortfall`], with the biggest item and the biggest pool folder that stay), and then only its dead items
//! go for it. A live item removed for a budget that stays unmet is lost for nothing, and what the next job needs is
//! among such items (the disk plan review of 2026-12-20). Steps 1 and 3 protect the disk itself and take what they need.
//!
//! An item the hub names a measured cost for ([`PlanPins::costs`]) is valued by it, in place of its kind's prior.
//!
//! Steps 4 to 6 wait for an idle machine; the job folders of step 6 go also at a job's end ([`aged`]). Steps 2 to 6 skip an
//! item used within its `min-age`. The newest `keep-newest`
//! items per name wait last in step 3 and are never taken by steps 4 to 6. Names the old plan of `sleipnir`'s guard
//! also has (`Df`, `Ratios`, `Evict`, `Why`) are separate types here; the old ones go when the guard moves onto this.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};

use super::freed::Freeing;
use super::policy::{DiskPolicy, KindPolicy, Style, child_budgets, class_of};
use super::value::{Entry, value};
use super::{ItemKind, names};
use crate::model::Role;

/// What `statvfs` says of the runner folder's filesystem, in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Df {
    pub total: u64,
    pub avail: u64,
}

/// What holds items: the ids a running job uses (never planned), what a queued job will need (yields only to the
/// stop floor, after every unpinned item) and what the user pinned (never planned). A `slot:F` id names its instances
/// (`slot:F-0`), as [`super::names`] reads it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlanPins {
    pub active: BTreeSet<String>,
    pub queued: BTreeSet<String>,
    pub user: BTreeSet<String>,
    /// Items that nothing needs again (a part of a build of a toolchain that was superseded, a part whose files a flat folder
    /// has): every step takes them before any other item, whatever their value, the oldest first. A pin still holds them.
    pub dead: BTreeSet<String>,
    /// The parts of the newest result of each stage: with them its next build is not cold. No protection, an order: in each
    /// step they go after every other output, job folder, build dir and slot (a cold build costs far more than an old folder).
    pub latest: BTreeSet<String>,
    /// The sizes are an estimate ([`super::real::Rates::estimate`]): while drgnx is under `total` and the quota, a kind's `max`
    /// takes no part of [`PlanPins::latest`].
    pub estimate: bool,
    /// The bytes of the items that are not at rest (a running job writes in them): they count for `total` and the quota, and
    /// the plan does not name them.
    pub held_bytes: u64,
    /// The role of each part of a build (by id): the runner reads it from the partition of its result. It orders
    /// step 2 (the role that is most over its budget gives first, [`super::roles`]) and names the role of a [`Holder`].
    pub roles: BTreeMap<String, Role>,
    /// The role of each cache (by id) whose id names one (`cache:cache/<project>/<trust>/<role>/<name>`): step 2 never takes
    /// a cache with a declared budget while a running or queued job of its role holds a part.
    pub cache_roles: BTreeMap<String, Role>,
    /// The measured cost (whole seconds) of each artifact copy by its id, from the hub ([`super::Pins::costs`]): the plan
    /// values such an item by it in place of its kind's prior.
    pub costs: BTreeMap<String, u64>,
}

/// Why an item stays when the quota can't be met: what holds it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HeldBy {
    /// A running job uses it.
    #[default]
    Running,
    /// A queued job will need it.
    QueuedJob,
    /// The user pinned it.
    UserPin,
    /// It was used within its kind's `min-age`.
    Young,
    /// It is the blob store, which goes by its sweep only.
    BlobStore,
}

impl HeldBy {
    /// The reason in words.
    pub fn words(self) -> &'static str {
        match self {
            HeldBy::Running => "a running job uses it",
            HeldBy::QueuedJob => "a queued job needs it",
            HeldBy::UserPin => "you pinned it",
            HeldBy::Young => "it was used within its min-age",
            HeldBy::BlobStore => "the blob store goes by its sweep only",
        }
    }
}

/// The biggest item that stays over an unmet quota: its id, its size and what holds it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Holder {
    /// The item that is held: for a family, the member that a pin or a job holds.
    pub id: String,
    /// What the item, or its whole family, would free ([`super::freed`]).
    pub bytes: u64,
    pub by: HeldBy,
    /// The family of clones it belongs to, when it has one: the quota takes a family whole or not at all, so one held
    /// member keeps all of it.
    #[serde(default)]
    pub family: Option<String>,
    /// The role of the held pool folder (none: the item is no pool folder).
    #[serde(default)]
    pub role: Option<Role>,
}

/// Why an item goes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Why {
    /// Free space is below the stop floor (step 1) or `F_low` (step 3).
    Step(u8),
    /// What drgnx keeps is over the owner's quota.
    Quota,
    /// The kind's class is over its share (step 3) or the kind is over its hard `max` (step 4).
    Budget(ItemKind),
    /// What drgnx keeps is over `total`.
    Total,
    /// Unused longer than the kind's `max-age`.
    Age,
    /// Past the kind's `keep` after its owner ended it.
    Keep,
    /// Named outside the six steps: the user's `reclaim`, an older version ([`versions_to_drop`]), a build dir from
    /// before the output pool. The words say which.
    Ordered(String),
}

impl Why {
    /// The reason in words, as a record keeps it.
    pub fn text(&self) -> String {
        match self {
            Why::Step(n) => format!("free space, step {n}"),
            Why::Quota => "over the quota".into(),
            Why::Budget(k) => format!("{} over its budget", k.name()),
            Why::Total => "over total".into(),
            Why::Age => "past max-age".into(),
            Why::Keep => "past keep".into(),
            Why::Ordered(why) => why.clone(),
        }
    }
}

/// One planned removal: the item, the step of §5.3 that took it, the reason, the value it had (none at step 6) and the
/// name of the setting behind the rule (`disk.clean-below`, `disk.kinds.cache.max-age`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Evict {
    pub id: String,
    pub step: u8,
    pub why: Why,
    pub score: Option<f64>,
    pub rule: String,
}

/// What a pass reads of the machine: the free space now, the bytes in trash not yet emptied (they count as free), whether
/// the machine is idle (no job started within `idle-delay`, so steps 4 and 6 may run) and the time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pass {
    pub df: Df,
    pub trash_pending: u64,
    pub idle: bool,
    pub now: u64,
}

/// Which budget a [`Shortfall`] is of.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Budget {
    /// The owner's quota (step 2).
    #[default]
    Quota,
    /// A kind's hard `max`, or a project's `max` of the kind (step 4).
    Max(ItemKind),
    /// `total` (step 5).
    Total,
}

impl Budget {
    /// The budget in words.
    pub fn words(self) -> String {
        match self {
            Budget::Quota => "the quota".into(),
            Budget::Max(k) => format!("the max of {}", k.name()),
            Budget::Total => "total".into(),
        }
    }
}

/// The biggest pool folder that stays after a pass: what the user may remove to meet a budget.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolFolder {
    pub id: String,
    pub bytes: u64,
    #[serde(default)]
    pub role: Option<Role>,
}

/// A budget (the quota, a kind's `max`, `total`) that the plan cannot meet: what it counts stays OVER it by this many bytes
/// although every item that may go has gone into the plan's count. The plan then takes only the dead items
/// ([`PlanPins::dead`]) for that budget, and no live one: items removed for a budget that stays unmet are lost for nothing,
/// and what a job will need next is among them (the disk plan review of 2026-12-20; the free-space steps 1 and 3 are no
/// budget and still take what they need). HOLDER is the biggest item that stays (active, pinned or used within its
/// `min-age`), POOL the biggest pool folder that stays: the ones the user may act on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shortfall {
    pub budget: Budget,
    pub over: u64,
    pub holder: Option<Holder>,
    pub pool: Option<PoolFolder>,
}

/// The plan of one pass over ITEMS: the removals in order, at most `max_removals` of them.
pub fn plan(pass: &Pass, items: &[Entry], pins: &PlanPins, p: &DiskPolicy) -> Vec<Evict> {
    plan_noted(pass, items, pins, p).0
}

/// [`plan`], and the [`Shortfall`] of each budget the plan could not meet, in the order of the steps.
///
/// A size that is not read does not hide a budget. An item that was read before counts with its last size, one that was
/// never read counts nothing: the total is then too low, never too high, so a budget step takes no more than it must.
/// Only the steps for the free space (1 and 3) may take an item of no known size: an output, which they stop by the
/// disk's own free space.
pub fn plan_noted(
    pass: &Pass,
    items: &[Entry],
    pins: &PlanPins,
    p: &DiskPolicy,
) -> (Vec<Evict>, Vec<Shortfall>) {
    // an item the hub measured is valued by its cost, not by its kind's prior
    let costed = super::value::with_costs(items, &pins.costs);
    let items = &costed[..];
    let held = newest_held(items, p);
    let cands: Vec<Cand> = items
        .iter()
        // the blob store goes by its sweep only (the removal event of the copies that hold its files), never by a plan
        .filter(|e| {
            !matches!(e.item.kind, ItemKind::Unknown | ItemKind::Blobs)
                && !names(&pins.active, &e.item.id)
                // a size that was never read: only an output, which makes its files again, may go without one
                && (e.item.sizing.settled() || e.item.bytes > 0 || e.item.kind == ItemKind::Output)
        })
        .map(|e| Cand::new(e, pins, p, &held, pass.now))
        .collect();
    let mut run = Run::new(pass, items, pins, p);
    let starts_below_f_low = run.free < p.clean_below;
    if run.free < p.stop_floor {
        run.step1(&cands);
    }
    if let Some(quota) = p.quota {
        run.step2(&cands, quota, items, pins);
    }
    if starts_below_f_low {
        run.step3(&cands);
    }
    if pass.idle {
        run.step4(&cands, items, pins);
    }
    // the limit the user set holds also while jobs run: the disk fills as long as they write
    run.step5(&cands, items, pins);
    if pass.idle {
        run.step6(&cands);
    }
    (run.out, run.short)
}

/// The items of KIND that are past their `max-age` or their `keep`, as step 6 of [`plan`] takes them, all of them: what a
/// job's end takes also while other jobs run, so that no pass has hundreds of them to remove at once.
pub fn aged(
    pass: &Pass,
    items: &[Entry],
    pins: &PlanPins,
    p: &DiskPolicy,
    kind: ItemKind,
) -> Vec<Evict> {
    let p = &DiskPolicy {
        max_removals: u32::MAX,
        ..p.clone()
    };
    let held = newest_held(items, p);
    let cands: Vec<Cand> = items
        .iter()
        .filter(|e| {
            e.item.kind == kind && !names(&pins.active, &e.item.id) && e.item.sizing.settled()
        })
        .map(|e| Cand::new(e, pins, p, &held, pass.now))
        .collect();
    let mut run = Run::new(pass, items, pins, p);
    run.step6(&cands);
    run.out
}

/// What `keep-newest` counts together: the items of one name, of one project when it sets its own number.
type Group<'a> = (Option<&'a str>, &'a str);

/// The ids that the `keep-newest` rule holds: the newest N of each name within a kind, active items counted. A project
/// that sets its own `keep-newest` for the kind holds the newest of its own items of a name by its N, in place of the
/// kind's (the resolver clamped it to the kind's).
fn newest_held<'a>(items: &'a [Entry], p: &DiskPolicy) -> BTreeSet<&'a str> {
    let mut held = BTreeSet::new();
    for kind in ItemKind::ALL {
        let own_n = |owner: &str| {
            p.projects
                .get(owner)
                .and_then(|c| c.kinds.get(&kind))
                .and_then(|k| k.keep_newest)
        };
        // by (the project when it has its own N, the name): the rule's N and the items it counts
        let mut by_name: BTreeMap<Group, (u32, Vec<&Entry>)> = BTreeMap::new();
        for e in items.iter().filter(|e| e.item.kind == kind) {
            let name = e.item.name.as_deref().unwrap_or(&e.item.id);
            let (owner, n) = match own_n(&e.item.owner) {
                Some(n) => (Some(e.item.owner.as_str()), n),
                None => match p.kind(kind).keep_newest {
                    Some(n) => (None, n),
                    None => continue,
                },
            };
            by_name
                .entry((owner, name))
                .or_insert((n, vec![]))
                .1
                .push(e);
        }
        for (n, list) in by_name.values_mut() {
            list.sort_by(|a, b| {
                b.item
                    .created
                    .cmp(&a.item.created)
                    .then_with(|| a.item.id.cmp(&b.item.id))
            });
            held.extend(list.iter().take(*n as usize).map(|e| e.item.id.as_str()));
        }
    }
    held
}

/// An item the plan may name, with what the steps ask of it.
struct Cand<'a> {
    e: &'a Entry,
    k: KindPolicy,
    per_gb: f64,
    user: bool,
    queued: bool,
    /// Nothing can use it again ([`PlanPins::dead`]): taken before any other item.
    dead: bool,
    /// Of the newest result of its stage ([`PlanPins::latest`]): the last of its class.
    latest: bool,
    /// Used within its `min-age`.
    young: bool,
    /// Held by `keep-newest`.
    newest: bool,
    /// No size of it was ever read: only a step that goes by the disk's free space may take it.
    unread: bool,
    /// Seconds since its last use (a last use in the future is now).
    age: u64,
}

impl<'a> Cand<'a> {
    fn new(
        e: &'a Entry,
        pins: &PlanPins,
        p: &DiskPolicy,
        newest: &BTreeSet<&str>,
        now: u64,
    ) -> Cand<'a> {
        let mut k = p.kind(e.item.kind);
        // a project's child values of its kind (they lower the parent's: clamped when the policy was made)
        if let Some(child) = p
            .projects
            .get(&e.item.owner)
            .and_then(|c| c.kinds.get(&e.item.kind))
        {
            k.style = child.style;
            k.max_age_s = child.max_age_s;
        }
        let age = now.saturating_sub(e.item.last_used);
        Cand {
            per_gb: value(e, now, &k).per_gb,
            user: names(&pins.user, &e.item.id),
            queued: names(&pins.queued, &e.item.id),
            dead: names(&pins.dead, &e.item.id),
            latest: names(&pins.latest, &e.item.id),
            young: age < k.min_age_s,
            newest: newest.contains(e.item.id.as_str()),
            unread: !e.item.sizing.settled() && e.item.bytes == 0,
            age,
            k,
            e,
        }
    }

    fn id(&self) -> &str {
        &self.e.item.id
    }

    fn kind(&self) -> ItemKind {
        self.e.item.kind
    }

    fn never(&self) -> bool {
        self.k.style == Style::Never
    }

    /// May go by steps 3 to 6: no pin, not `never`, not used within its `min-age`.
    fn steady(&self) -> bool {
        !self.user && !self.queued && !self.never() && !self.young
    }
}

/// What holds item E out of step 2, from the pins and the candidates: the order is the plan's own (a running job's use
/// first, then the user's pin, a queued job's pin, the blob store, its `min-age`). An item
/// that none of these holds is not in the plan's way: it never reaches here.
fn held_by(e: &Entry, pins: &PlanPins, cands: &[Cand]) -> HeldBy {
    real_hold(e, pins, cands).unwrap_or(HeldBy::Running)
}

/// [`held_by`], or none when no pin, job, kind rule or `min-age` names the item itself (a family member that only its
/// family holds).
fn real_hold(e: &Entry, pins: &PlanPins, cands: &[Cand]) -> Option<HeldBy> {
    let id = &e.item.id;
    if names(&pins.active, id) {
        Some(HeldBy::Running)
    } else if names(&pins.user, id) {
        Some(HeldBy::UserPin)
    } else if names(&pins.queued, id) {
        Some(HeldBy::QueuedJob)
    } else if e.item.kind == ItemKind::Blobs {
        Some(HeldBy::BlobStore)
    } else if cands.iter().any(|c| c.id() == id && c.young) {
        Some(HeldBy::Young)
    } else {
        None
    }
}

/// What an item costs to make again, the cheapest class first: 0 outputs, job folders, build dirs and slots (a job
/// makes them again), 1 any other kind, 2 caches, 3 images and artifacts (a pinned or queued job names them), 4 a cache
/// with a declared budget: its owner sized it (a compiler's object store, the image build's package cache), and it is
/// what costs the most to fill again. The plan names no cache: the budget is the declaration.
fn rebuild_class(c: &Cand) -> u8 {
    match c.kind() {
        ItemKind::Output | ItemKind::JobFolder | ItemKind::BuildDir | ItemKind::Slot => 0,
        ItemKind::Cache if c.e.item.budget_bytes.is_some() => 4,
        ItemKind::Cache => 2,
        ItemKind::Image | ItemKind::Artifact => 3,
        _ => 1,
    }
}

/// The order of lists of candidates: `never` items last, the dead before the rest whatever their value and the oldest of them
/// first (a flat folder is newer than the parts that hold its files too), by value (lowest first), then by id.
fn by_value(a: &Cand, b: &Cand) -> Ordering {
    let made = |c: &Cand| c.dead.then_some(c.e.item.created);
    a.never()
        .cmp(&b.never())
        .then_with(|| b.dead.cmp(&a.dead))
        .then_with(|| made(a).cmp(&made(b)))
        .then_with(|| a.per_gb.total_cmp(&b.per_gb))
        .then_with(|| a.id().cmp(b.id()))
}

/// LIST in each kind's style's order, the kinds merged by the value of their next item. The items that
/// `keep-newest` holds come after the others.
fn ordered<'c, 'a>(list: Vec<&'c Cand<'a>>) -> Vec<&'c Cand<'a>> {
    // the dead first, held or not: nothing can use them again
    let (dead, list): (Vec<_>, Vec<_>) = list.into_iter().partition(|c| c.dead);
    let (held, rest): (Vec<_>, Vec<_>) = list.into_iter().partition(|c| c.newest);
    let mut out = merge(dead);
    out.extend(merge(rest));
    out.extend(merge(held));
    out
}

fn merge<'c, 'a>(list: Vec<&'c Cand<'a>>) -> Vec<&'c Cand<'a>> {
    let mut queues: BTreeMap<ItemKind, VecDeque<&'c Cand<'a>>> = BTreeMap::new();
    for kind in ItemKind::ALL {
        let mut of: Vec<&Cand> = list.iter().copied().filter(|c| c.kind() == kind).collect();
        if of.is_empty() {
            continue;
        }
        if of[0].k.style == Style::Lru {
            of.sort_by(|a, b| (a.e.item.last_used, a.id()).cmp(&(b.e.item.last_used, b.id())));
        } else {
            of.sort_by(|a, b| by_value(a, b));
        }
        queues.insert(kind, of.into_iter().collect());
    }
    let mut out = Vec::with_capacity(list.len());
    loop {
        let next = queues
            .iter()
            .filter_map(|(k, q)| q.front().map(|c| (*k, *c)))
            .min_by(|a, b| by_value(a.1, b.1))
            .map(|(k, _)| k);
        let Some(kind) = next else {
            break;
        };
        if let Some(c) = queues.get_mut(&kind).and_then(VecDeque::pop_front) {
            out.push(c);
        }
    }
    // what is cheap to make again goes first, the newest results last in their class, the value inside that (the sort is
    // stable)
    out.sort_by_key(|c| (c.never(), rebuild_class(c), c.latest));
    out
}

/// How far over its budget the role of a pool folder is, in bytes (0 for an item that is no pool folder, negative when the
/// role is under its budget): the QUOTA is split by what the queued jobs of each role hold ([`super::roles::role_budgets`]),
/// and the bytes of each role are those of its pool folders.
fn role_overage<'a>(
    cands: &'a [Cand],
    quota: u64,
    pins: &'a PlanPins,
) -> impl Fn(&Cand) -> i128 + 'a {
    let mut demand: BTreeMap<Role, u64> = BTreeMap::new();
    let mut used: BTreeMap<Role, u64> = BTreeMap::new();
    for c in cands {
        let Some(role) = pins.roles.get(c.id()) else {
            continue;
        };
        *used.entry(*role).or_default() += c.e.item.bytes;
        let held = demand.entry(*role).or_default();
        if c.queued {
            *held += c.e.item.bytes;
        }
    }
    let budget = super::roles::role_budgets(quota, &demand);
    move |c| {
        pins.roles.get(c.id()).map_or(0, |r| {
            i128::from(used.get(r).copied().unwrap_or(0))
                - i128::from(budget.get(r).copied().unwrap_or(0))
        })
    }
}

/// One pass's state while the steps run.
struct Run<'p> {
    p: &'p DiskPolicy,
    out: Vec<Evict>,
    gone: BTreeSet<String>,
    free: u64,
    ours: u64,
    /// What each removal frees, family by family ([`Freeing`]): the one bytes rule.
    freeing: Freeing,
    class_use: BTreeMap<ItemKind, u64>,
    kind_use: BTreeMap<ItemKind, u64>,
    /// What each project (owner) uses of each class, by (class, owner).
    owner_use: BTreeMap<(ItemKind, String), u64>,
    /// What each project (owner) uses of each kind, by (kind, owner).
    owner_kind_use: BTreeMap<(ItemKind, String), u64>,
    /// Each project's child budget of each class, by (class, owner): the projects that claim a share of it.
    child: BTreeMap<(ItemKind, String), u64>,
    /// Whether step 4 leaves the newest results ([`PlanPins::estimate`]).
    estimate: bool,
    /// The budgets the steps could not meet.
    short: Vec<Shortfall>,
}

impl<'p> Run<'p> {
    fn new(pass: &Pass, items: &[Entry], pins: &PlanPins, p: &'p DiskPolicy) -> Run<'p> {
        let mut run = Run {
            p,
            out: Vec::new(),
            gone: BTreeSet::new(),
            free: pass.df.avail.saturating_add(pass.trash_pending),
            ours: 0,
            freeing: Freeing::new(
                items
                    .iter()
                    .filter(|e| e.item.kind != ItemKind::Unknown)
                    .map(|e| &e.item),
            ),
            class_use: BTreeMap::new(),
            kind_use: BTreeMap::new(),
            owner_use: BTreeMap::new(),
            owner_kind_use: BTreeMap::new(),
            child: BTreeMap::new(),
            estimate: pins.estimate,
            short: Vec::new(),
        };
        run.ours = run.freeing.total().saturating_add(pins.held_bytes);
        for e in items.iter().filter(|e| e.item.kind != ItemKind::Unknown) {
            let (kind, owner) = (e.item.kind, &e.item.owner);
            // a family's shared bytes count once, with its first member (a family is one kind of one owner)
            let weight = run.freeing.weight(&e.item.id);
            *run.class_use.entry(class_of(kind)).or_default() += weight;
            *run.kind_use.entry(kind).or_default() += weight;
            *run.owner_use
                .entry((class_of(kind), owner.clone()))
                .or_default() += weight;
            *run.owner_kind_use.entry((kind, owner.clone())).or_default() += weight;
        }
        for class in ItemKind::ALL {
            if class_of(class) != class || p.kind(class).share <= 0.0 {
                continue;
            }
            let claims: BTreeMap<String, f64> = p
                .projects
                .iter()
                .filter_map(|(name, c)| c.share.get(&class).map(|s| (name.clone(), *s)))
                .collect();
            if claims.is_empty() {
                continue;
            }
            let unset_exist = run
                .owner_use
                .keys()
                .any(|(k, owner)| *k == class && !claims.contains_key(owner));
            let (each, _rest) = child_budgets(p.budget(class), &claims, unset_exist, p.unset_floor);
            run.child
                .extend(each.into_iter().map(|(owner, b)| ((class, owner), b)));
        }
        run
    }

    /// C's project uses more of C's class than its child budget (a project with no share of it has none).
    fn over_child(&self, c: &Cand) -> bool {
        let key = (class_of(c.kind()), c.e.item.owner.clone());
        self.child
            .get(&key)
            .is_some_and(|b| self.owner_use.get(&key).copied().unwrap_or(0) > *b)
    }

    /// The items of the projects that are over their child budget, in the order of their kinds' styles. The newest results
    /// are not among them: a share is no reason to take one before an old folder of another class.
    fn over_children<'c, 'a>(&self, cands: &'c [Cand<'a>]) -> Vec<&'c Cand<'a>> {
        ordered(
            cands
                .iter()
                .filter(|c| c.steady() && !c.latest && self.open(c) && self.over_child(c))
                .collect(),
        )
    }

    /// C may go for its kind's `max`. The newest result of a stage may not while the sizes are an estimate and drgnx is under
    /// `total` and the quota: a cold build costs too much for a guess.
    fn for_max(&self, c: &Cand) -> bool {
        let fits = self.ours <= self.p.total && self.p.quota.is_none_or(|q| self.ours <= q);
        c.steady() && !c.newest && !c.unread && self.open(c) && !(c.latest && self.estimate && fits)
    }

    fn full(&self) -> bool {
        self.out.len() >= self.p.max_removals as usize
    }

    fn open(&self, c: &Cand) -> bool {
        !self.gone.contains(c.id())
    }

    /// Taking C would leave drgnx under its reserve.
    fn under_reserve(&self, c: &Cand) -> bool {
        self.ours.saturating_sub(self.freeing.would_free(c.id())) < self.p.reserve
    }

    fn take(&mut self, c: &Cand, step: u8, why: Why, rule: String) {
        // what its removal frees now, after the removals before it: its exclusive bytes, and its family's shared bytes
        // when it is the last of the family
        let bytes = self.freeing.take(c.id());
        self.out.push(Evict {
            id: c.id().to_string(),
            step,
            why,
            score: Some(c.per_gb),
            rule,
        });
        self.gone.insert(c.id().to_string());
        self.free = self.free.saturating_add(bytes);
        self.ours = self.ours.saturating_sub(bytes);
        let class = self.class_use.entry(class_of(c.kind())).or_default();
        *class = class.saturating_sub(bytes);
        let kind = self.kind_use.entry(c.kind()).or_default();
        *kind = kind.saturating_sub(bytes);
        let owner = c.e.item.owner.clone();
        let own_class = self
            .owner_use
            .entry((class_of(c.kind()), owner.clone()))
            .or_default();
        *own_class = own_class.saturating_sub(bytes);
        let own_kind = self.owner_kind_use.entry((c.kind(), owner)).or_default();
        *own_kind = own_kind.saturating_sub(bytes);
    }

    /// The classes over their share, the one with the most over first.
    fn over_share(&self) -> Vec<ItemKind> {
        let mut over: Vec<(u64, ItemKind)> = ItemKind::ALL
            .iter()
            .filter(|k| class_of(**k) == **k && self.p.kind(**k).share > 0.0)
            .filter_map(|k| {
                let used = self.class_use.get(k).copied().unwrap_or(0);
                let excess = used.saturating_sub(self.p.budget(*k));
                (excess > 0).then_some((excess, *k))
            })
            .collect();
        over.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        over.into_iter().map(|(_, k)| k).collect()
    }

    /// Step 1: below the stop floor: everything not active or user-pinned goes, no `min-age`; the queued jobs' pins
    /// after every unpinned item, `never` items last of all.
    fn step1(&mut self, cands: &[Cand]) {
        let mut list: Vec<&Cand> = cands.iter().filter(|c| !c.user && self.open(c)).collect();
        list.sort_by(|a, b| {
            a.never()
                .cmp(&b.never())
                .then_with(|| a.queued.cmp(&b.queued))
                .then_with(|| rebuild_class(a).cmp(&rebuild_class(b)))
                .then_with(|| a.latest.cmp(&b.latest))
                .then_with(|| by_value(a, b))
        });
        for c in list {
            if self.free >= self.p.stop_floor || self.full() {
                return;
            }
            self.take(c, 1, Why::Step(1), "disk.stop-floor".into());
        }
    }

    /// Step 2: over the owner's quota: the free items go, `never` last: not active, not pinned, not queued, not used within the
    /// `min-age`; the ones that are cheap to make again first, the newest result of each stage last among them, and then the role
    /// that is most over its budget first ([`super::roles`]). What holds an item stays, and a quota that the free
    /// items cannot meet is told ([`Shortfall`]): the working set is bigger than the quota. Then only the dead items go
    /// for it: a live item removed for a quota that stays unmet is lost for nothing.
    ///
    /// The quota counts what a removal frees ([`super::freed`]): a clone family frees its shared bytes only when its last
    /// member goes. So the step takes a family whole or not at all: a family with one member that may not go (a pin, a
    /// running job, a size not read yet) stays whole, and the [`Shortfall`] names that member and its family.
    fn step2(&mut self, cands: &[Cand], quota: u64, items: &[Entry], pins: &PlanPins) {
        // a cache its owner sized (class 4) is never taken while a running or queued job of its role holds a pool folder
        let in_use: Vec<Role> = pins
            .active
            .iter()
            .chain(&pins.queued)
            .filter_map(|id| pins.roles.get(id).copied())
            .collect();
        let in_use_cache = |c: &Cand| {
            rebuild_class(c) == 4
                && pins
                    .cache_roles
                    .get(c.id())
                    .is_some_and(|r| in_use.contains(r))
        };
        let free_to_go = |c: &&Cand| {
            !c.young && !c.user && !c.queued && !c.unread && self.open(c) && !in_use_cache(c)
        };
        let may: BTreeSet<&str> = cands.iter().filter(free_to_go).map(|c| c.id()).collect();
        // a family stays whole when one of its members may not go
        let whole = |id: &str| {
            self.freeing
                .family_of(id)
                .iter()
                .all(|m| may.contains(m.as_str()))
        };
        let mut list: Vec<&Cand> = cands
            .iter()
            .filter(free_to_go)
            .filter(|c| whole(c.id()))
            .collect();
        let over = self.ours.saturating_sub(quota);
        self.unmet(Budget::Quota, over, &mut list, items, pins, cands);
        // what is cheap to make again goes first: an image artifact and the build caches only when nothing cheaper is left;
        // in a class, the role that is most over its budget gives first
        let over_budget = role_overage(cands, quota, pins);
        list.sort_by(|a, b| {
            a.never()
                .cmp(&b.never())
                .then_with(|| b.dead.cmp(&a.dead))
                .then_with(|| rebuild_class(a).cmp(&rebuild_class(b)))
                .then_with(|| a.latest.cmp(&b.latest))
                .then_with(|| over_budget(b).cmp(&over_budget(a)))
                .then_with(|| by_value(a, b))
        });
        let by_id: BTreeMap<&str, &Cand> = list.iter().map(|c| (c.id(), *c)).collect();
        for c in list {
            if self.ours <= quota || self.full() {
                return;
            }
            self.take_family(c, &by_id, 2, &Why::Quota, "disk.quota");
        }
    }

    /// BUDGET stays OVER by this many bytes although every item that may go (GO) would go: the [`Shortfall`], with the
    /// biggest item that stays besides GO and what holds it, and the biggest pool folder that stays.
    fn told(
        &mut self,
        budget: Budget,
        over: u64,
        go: &BTreeSet<&str>,
        items: &[Entry],
        pins: &PlanPins,
        cands: &[Cand],
    ) {
        let stays = |e: &&Entry| {
            e.item.kind != ItemKind::Unknown
                && !go.contains(e.item.id.as_str())
                && !self.gone.contains(&e.item.id)
        };
        let biggest = |a: &&Entry, b: &&Entry| {
            (a.item.bytes + a.item.shared)
                .cmp(&(b.item.bytes + b.item.shared))
                .then_with(|| b.item.id.cmp(&a.item.id))
        };
        let holder = items.iter().filter(stays).max_by(biggest).map(|e| {
            // the member of its family that a pin or a job holds is the holder, and its family is named
            let held = self
                .freeing
                .family_of(&e.item.id)
                .iter()
                .filter_map(|m| items.iter().find(|x| x.item.id == *m))
                .find_map(|x| real_hold(x, pins, cands).map(|by| (x, by)));
            let (at, by) = held.unwrap_or((e, held_by(e, pins, cands)));
            Holder {
                id: at.item.id.clone(),
                bytes: self
                    .freeing
                    .freed_of(self.freeing.family_of(&e.item.id).iter()),
                by,
                family: e.item.family.clone(),
                role: pins.roles.get(&at.item.id).copied(),
            }
        });
        let pool = items
            .iter()
            .filter(|e| e.item.kind == ItemKind::Output && !self.gone.contains(&e.item.id))
            .max_by(biggest)
            .map(|e| PoolFolder {
                id: e.item.id.clone(),
                bytes: e.item.bytes + e.item.shared,
                role: pins.roles.get(&e.item.id).copied(),
            });
        self.short.push(Shortfall {
            budget,
            over,
            holder,
            pool,
        });
    }

    /// C goes with its whole family (the members that stay; BY_ID: the candidates that may go): all of them or, when the
    /// removal count would run out half way, none. A removal of part of a family frees none of its shared bytes.
    fn take_family(
        &mut self,
        c: &Cand,
        by_id: &BTreeMap<&str, &Cand>,
        step: u8,
        why: &Why,
        rule: &str,
    ) {
        if !self.open(c) {
            return;
        }
        let members: Vec<&Cand> = self
            .freeing
            .family_of(c.id())
            .iter()
            .filter_map(|m| by_id.get(m.as_str()).copied())
            .collect();
        if self.out.len() + members.len() > self.p.max_removals as usize {
            return;
        }
        for m in members {
            self.take(m, step, why.clone(), rule.into());
        }
    }

    /// Step 3: below `F_low`: cleans up to `F_high`.
    fn step3(&mut self, cands: &[Cand]) {
        let target = self.p.clean_to;
        // the projects over their child budget of a class lose items first (spec §5.4.1), then the classes over theirs
        for c in self.over_children(cands) {
            if self.free >= target || self.full() {
                return;
            }
            if self.over_child(c) && !self.under_reserve(c) {
                let class = class_of(c.kind());
                let rule = format!("disk.kinds.{}.share", class.name());
                self.take(c, 3, Why::Budget(class), rule);
            }
        }
        for class in self.over_share() {
            let list: Vec<&Cand> = cands
                .iter()
                .filter(|c| c.steady() && !c.latest && self.open(c) && class_of(c.kind()) == class)
                .collect();
            for c in ordered(list) {
                if self.free >= target
                    || self.full()
                    || self.class_use.get(&class).copied().unwrap_or(0) <= self.p.budget(class)
                {
                    break;
                }
                if !self.under_reserve(c) {
                    let rule = format!("disk.kinds.{}.share", class.name());
                    self.take(c, 3, Why::Budget(class), rule);
                }
            }
        }
        let list: Vec<&Cand> = cands
            .iter()
            .filter(|c| c.steady() && self.open(c))
            .collect();
        for c in ordered(list) {
            if self.free >= target || self.full() {
                return;
            }
            if !self.under_reserve(c) {
                self.take(c, 3, Why::Step(3), "disk.clean-below".into());
            }
        }
    }

    /// A budget step's LIST (what may go for BUDGET, which is OVER by this many bytes) when the whole list cannot free OVER:
    /// the [`Shortfall`] is told, only the dead items stay in the list, and the answer is true.
    fn unmet<'c, 'a>(
        &mut self,
        budget: Budget,
        over: u64,
        list: &mut Vec<&'c Cand<'a>>,
        items: &[Entry],
        pins: &PlanPins,
        cands: &[Cand],
    ) -> bool {
        let removable = self.freeing.freed_of(list.iter().map(|c| c.id()));
        if over <= removable {
            return false;
        }
        let go: BTreeSet<&str> = list.iter().map(|c| c.id()).collect();
        self.told(budget, over - removable, &go, items, pins, cands);
        list.retain(|c| c.dead);
        true
    }

    /// Step 4: a kind over its hard `max` loses items in its style's order; a `max` the kind's items that may go cannot
    /// meet takes only its dead items ([`Shortfall`]).
    fn step4(&mut self, cands: &[Cand], items: &[Entry], pins: &PlanPins) {
        for kind in ItemKind::ALL {
            let Some(max) = self.p.kind(kind).max else {
                continue;
            };
            let mut list: Vec<&Cand> = cands
                .iter()
                .filter(|c| self.for_max(c) && c.kind() == kind)
                .collect();
            let over = self
                .kind_use
                .get(&kind)
                .copied()
                .unwrap_or(0)
                .saturating_sub(max);
            self.unmet(Budget::Max(kind), over, &mut list, items, pins, cands);
            for c in ordered(list) {
                if self.kind_use.get(&kind).copied().unwrap_or(0) <= max || self.full() {
                    break;
                }
                let rule = format!("disk.kinds.{}.max", kind.name());
                self.take(c, 4, Why::Budget(kind), rule);
            }
        }
        // a project's own `max` of a kind binds the same way, for its items only (spec §5.4.1)
        let p = self.p;
        for (owner, child) in &p.projects {
            for (kind, kp) in &child.kinds {
                let Some(max) = kp.max else {
                    continue;
                };
                let mut list: Vec<&Cand> = cands
                    .iter()
                    .filter(|c| self.for_max(c) && c.kind() == *kind && c.e.item.owner == *owner)
                    .collect();
                let over = self
                    .owner_kind_use
                    .get(&(*kind, owner.clone()))
                    .copied()
                    .unwrap_or(0)
                    .saturating_sub(max);
                self.unmet(Budget::Max(*kind), over, &mut list, items, pins, cands);
                for c in ordered(list) {
                    let used = self
                        .owner_kind_use
                        .get(&(*kind, owner.clone()))
                        .copied()
                        .unwrap_or(0);
                    if used <= max || self.full() {
                        break;
                    }
                    let rule = format!("disk.kinds.{}.max", kind.name());
                    self.take(c, 4, Why::Budget(*kind), rule);
                }
            }
        }
    }

    /// Step 5: `total` over: the classes over their share first, never under the reserve; a `total` the items that may go
    /// cannot meet takes only the dead items ([`Shortfall`]).
    fn step5(&mut self, cands: &[Cand], items: &[Entry], pins: &PlanPins) {
        let total = self.p.total;
        if self.ours <= total {
            return;
        }
        let may = |run: &Run, c: &Cand| c.steady() && !c.newest && !c.unread && run.open(c);
        let mut all: Vec<&Cand> = cands.iter().filter(|c| may(self, c)).collect();
        let over = self.ours - total;
        if self.unmet(Budget::Total, over, &mut all, items, pins, cands) {
            for c in ordered(all) {
                if self.ours <= total || self.full() {
                    return;
                }
                if !self.under_reserve(c) {
                    self.take(c, 5, Why::Total, "disk.total".into());
                }
            }
            return;
        }
        for c in self.over_children(cands) {
            if self.ours <= total || self.full() {
                return;
            }
            if !c.newest && !c.unread && self.over_child(c) && !self.under_reserve(c) {
                self.take(c, 5, Why::Total, "disk.total".into());
            }
        }
        for class in self.over_share() {
            let list: Vec<&Cand> = cands
                .iter()
                .filter(|c| may(self, c) && !c.latest && class_of(c.kind()) == class)
                .collect();
            for c in ordered(list) {
                if self.ours <= total || self.full() {
                    return;
                }
                if !self.under_reserve(c) {
                    self.take(c, 5, Why::Total, "disk.total".into());
                }
            }
        }
        let list: Vec<&Cand> = cands.iter().filter(|c| may(self, c)).collect();
        for c in ordered(list) {
            if self.ours <= total || self.full() {
                return;
            }
            if !self.under_reserve(c) {
                self.take(c, 5, Why::Total, "disk.total".into());
            }
        }
    }

    /// Step 6: what is due by `max-age` or `keep`, at any free space.
    fn step6(&mut self, cands: &[Cand]) {
        let mut list: Vec<&Cand> = cands
            .iter()
            .filter(|c| c.steady() && !c.newest && !c.unread && self.open(c))
            .collect();
        list.sort_by(|a, b| by_value(a, b));
        for c in list {
            if self.full() {
                return;
            }
            let name = c.kind().name();
            if c.k.max_age_s.is_some_and(|max| c.age >= max) {
                self.take(c, 6, Why::Age, format!("disk.kinds.{name}.max-age"));
            } else if c.k.keep_s.is_some_and(|keep| c.age >= keep) {
                self.take(c, 6, Why::Keep, format!("disk.kinds.{name}.keep"));
            }
        }
    }
}

/// One installed version of a bundle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    pub name: String,
    /// When it was installed, epoch seconds.
    pub mtime: u64,
    /// A process runs from it, or a running attempt of any hub started from it.
    pub held: bool,
}

/// The versions in LIST to remove, oldest first: the RUNNING one, every newer one and every held one stay; of the
/// older ones the newest KEEP_NEWEST stay (spec §12). A RUNNING name not in LIST removes nothing.
pub fn versions_to_drop(list: &[Version], running: &str, keep_newest: u32) -> Vec<String> {
    let Some(current) = list.iter().find(|v| v.name == running) else {
        return Vec::new();
    };
    let mut older: Vec<&Version> = list
        .iter()
        .filter(|v| v.mtime < current.mtime && !v.held && v.name != running)
        .collect();
    older.sort_by(|a, b| b.mtime.cmp(&a.mtime).then_with(|| a.name.cmp(&b.name)));
    let mut drop: Vec<String> = older
        .into_iter()
        .skip(keep_newest as usize)
        .map(|v| v.name.clone())
        .collect();
    drop.reverse();
    drop
}
