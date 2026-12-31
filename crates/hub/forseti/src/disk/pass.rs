//! The disk pass as one entity (runners repair batch 4, F5): `Idle -> Planning{why} -> Freeing{step, bytes} -> Idle`.
//!
//! One writer, [`step`]: pure, the runner's guard class calls it as the pass moves. Every state but `Idle` carries the
//! reason the pass runs, so a report and a log say why and never guess. Admission reads the measured free space only
//! ([`super::hold::disk_hold`]) and takes no [`PassState`] as an argument. A pass for the free space ([`Why::cleans`])
//! goes before new jobs: the runner admits its offers when the pass is done.
//!
//! A restart keeps no pass: the state is `Idle`, and the next trigger ([`why_due`]) plans again from the register.

use serde::{Deserialize, Serialize};

use super::plan::Df;
use super::policy::{DiskPolicy, class_of};
use super::{DiskItem, ItemKind, ItemState};
use std::collections::BTreeSet;

/// Why a pass runs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Why {
    /// Free space is under the stop floor.
    Floor { free: u64, stop: u64 },
    /// Free space (and the need of an admission) is under `clean-below`.
    Clean { free: u64, clean: u64 },
    /// What drgnx holds is over the owner's quota, or over `total`.
    Quota { counted: u64, quota: u64 },
    /// A class is over its budget.
    Budget { class: ItemKind },
    /// Job folders are past their `keep` ([`super::plan::aged`]).
    Aged,
    /// The hub ordered removals (its order number).
    Order { number: u64 },
    /// What no job's event takes: at `serve`'s start, and at a new telemetry day.
    Upkeep,
}

/// The pass.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PassState {
    /// No pass runs.
    #[default]
    Idle,
    /// The plan is being made.
    Planning { why: Why },
    /// The plan removes items: the step of the first removal and the bytes the plan frees.
    Freeing {
        why: Why,
        step: u8,
        planned_bytes: u64,
    },
}

impl Why {
    /// The disk is under its clean limit, and this pass makes it free again.
    pub fn cleans(&self) -> bool {
        matches!(self, Why::Floor { .. } | Why::Clean { .. })
    }
}

/// What happens to the pass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// A trigger started a pass.
    Start(Why),
    /// The plan has removals: the step of the first and the bytes it frees.
    Planned { step: u8, bytes: u64 },
    /// The plan has no removal.
    Nothing,
    /// The pass ended (its removals are done, or it failed).
    Ended,
}

impl PassState {
    /// A pass runs.
    pub fn running(&self) -> bool {
        !matches!(self, PassState::Idle)
    }

    /// Why the pass runs; none when idle.
    pub fn why(&self) -> Option<&Why> {
        match self {
            PassState::Idle => None,
            PassState::Planning { why } | PassState::Freeing { why, .. } => Some(why),
        }
    }
}

/// The state after event E in state S. An event that the table has not for S is refused.
pub fn step(s: &PassState, e: &Event) -> villa::Result<PassState> {
    Ok(match (s, e) {
        (PassState::Idle, Event::Start(why)) => PassState::Planning { why: why.clone() },
        (PassState::Planning { why }, Event::Planned { step, bytes }) => PassState::Freeing {
            why: why.clone(),
            step: *step,
            planned_bytes: *bytes,
        },
        (PassState::Planning { .. }, Event::Nothing) => PassState::Idle,
        // a pass may end from any running state: its work is done, it failed, or stop was asked
        (PassState::Planning { .. } | PassState::Freeing { .. }, Event::Ended) => PassState::Idle,
        _ => {
            return Err(villa::Error::refused(format!(
                "a disk pass in state {s:?} cannot take {e:?}"
            )));
        }
    })
}

/// Whether a pass can take I for its class's share at NOW: I is not in use (ACTIVE) or kept (PINNED), and it is idle,
/// past its kind's `keep` or `max-age`, or of a kind with a hard `max`.
pub fn may_go(
    i: &DiskItem,
    now: u64,
    active: &BTreeSet<String>,
    pinned: &BTreeSet<String>,
    p: &DiskPolicy,
) -> bool {
    let age = now.saturating_sub(i.last_used);
    let k = p.kind(i.kind);
    match super::state_of(i, now, active, pinned, p) {
        ItemState::Active => false,
        _ if super::names(pinned, &i.id) || i.kind == ItemKind::Unknown => false,
        state => {
            state == ItemState::Evictable
                || k.max.is_some()
                || [k.keep_s, k.max_age_s]
                    .into_iter()
                    .flatten()
                    .any(|limit| age >= limit)
        }
    }
}

/// Why a pass is due over ITEMS under POLICY with DF, for an admission that needs NEED more bytes: free space under the
/// stop floor, or under `clean-below` (plus NEED); drgnx over `total` or the owner's quota; a class over its budget.
/// A size that is not read does not hide a budget: the sum of what is known is too low, never too high.
/// None: nothing asks for one. Events call it (a job's end, a commit, a pull, a new slot, a new policy).
pub fn why_due(
    items: &[DiskItem],
    policy: &DiskPolicy,
    df: Df,
    need: u64,
    may_go: &dyn Fn(&DiskItem) -> bool,
) -> Option<Why> {
    if df.avail < policy.stop_floor {
        return Some(Why::Floor {
            free: df.avail,
            stop: policy.stop_floor,
        });
    }
    if df.avail < policy.clean_below.saturating_add(need) {
        return Some(Why::Clean {
            free: df.avail,
            clean: policy.clean_below,
        });
    }
    let ours = super::freed::ours(items);
    // the owner's quota is drgnx's own bytes only, and they change by events (a job's end, a commit): a write that
    // pushes them over the quota starts the pass, no clock does
    if let Some(q) = policy.quota.filter(|q| ours > *q) {
        return Some(Why::Quota {
            counted: ours,
            quota: q,
        });
    }
    if ours > policy.total {
        return Some(Why::Quota {
            counted: ours,
            quota: policy.total,
        });
    }
    let mut per_class: std::collections::BTreeMap<ItemKind, u64> = Default::default();
    let freeing = super::freed::Freeing::new(items);
    for i in items {
        *per_class.entry(class_of(i.kind)).or_default() += freeing.weight(&i.id);
    }
    // a class with no share has no budget to be over
    per_class.into_iter().find_map(|(class, bytes)| {
        let budget = policy.budget(class);
        // a class over its share of which no pass can take anything starts none: it would run again at each event
        let takes = || items.iter().any(|i| class_of(i.kind) == class && may_go(i));
        (budget > 0 && bytes > budget && takes()).then_some(Why::Budget { class })
    })
}
