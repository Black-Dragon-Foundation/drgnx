//! test-pattern: property (P) over the pure plan and state: random event sequences with crashes and restarts, every
//! time an argument, nothing sleeps. The model plays the host: it carries a plan out one micro-step at a time through
//! the one `transition`, so a crash can cut it anywhere.

use std::collections::BTreeSet;

use proptest::prelude::*;

use super::plan::Pass;
use super::plan::{Budget, Df, Evict, PlanPins, Shortfall, Why, plan_noted};
use super::policy::{DiskPolicy, Style, defaults_kind};
use super::state::{Event, ItemState, KeptWhy, RestartStep, on_restart, transition};
use super::value::{Entry, used};
use super::{DAY_S, DiskItem, GB, ItemKind};
use crate::model::JobTrust;

const DISK: u64 = 100 * GB;
const MB: u64 = 1_000_000;
const KINDS: [ItemKind; 8] = [
    ItemKind::Cache,
    ItemKind::Output,
    ItemKind::Artifact,
    ItemKind::Slot,
    ItemKind::BuildDir,
    ItemKind::JobFolder,
    ItemKind::Unknown,
    ItemKind::Recording,
];

fn policy(n: u8) -> DiskPolicy {
    let mut p = DiskPolicy {
        stop_floor: 2 * GB,
        clean_below: 8 * GB,
        clean_to: 12 * GB,
        total: 50 * GB,
        reserve: 5 * GB,
        share_copy_cap: crate::share::COPY_CAP_BYTES,
        max_removals: 64,
        max_pass_s: 60,
        ..DiskPolicy::default()
    };
    match n % 3 {
        0 => {}
        1 => {
            p.clean_below = 30 * GB;
            p.clean_to = 40 * GB;
            p.total = 20 * GB;
            p.reserve = 2 * GB;
            p.max_removals = 2;
        }
        _ => {
            p.quota = Some(8 * GB);
            p.reserve = 3 * GB;
            p.max_removals = 3;
        }
    }
    for k in ItemKind::ALL {
        p.kinds.insert(k, defaults_kind(k));
    }
    p.kinds.get_mut(&ItemKind::Recording).unwrap().style = Style::Never;
    p
}

struct Slot {
    entry: Entry,
    state: ItemState,
}

struct World {
    slots: Vec<Slot>,
    pol: DiskPolicy,
    avail: u64,
    now: u64,
    seq: u32,
    active: BTreeSet<String>,
    /// The items whose maker is another serve's process that lives (its claim is held): a restart leaves them `Making`.
    makers: BTreeSet<String>,
    queued: BTreeSet<String>,
    user: BTreeSet<String>,
}

#[derive(Clone, Debug)]
enum Op {
    Begin(u8, u16, bool),
    Finish(u8),
    Fail(u8),
    Start(u8),
    End(u8),
    Pin(u8, u8),
    Policy(u8),
    Outside(i8),
    Tick(u16),
    Pass,
    Crash(u8),
    Restart,
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        3 => (any::<u8>(), 100u16..8000, any::<bool>()).prop_map(|(k, mb, m)| Op::Begin(k, mb, m)),
        3 => any::<u8>().prop_map(Op::Finish),
        1 => any::<u8>().prop_map(Op::Fail),
        3 => any::<u8>().prop_map(Op::Start),
        3 => any::<u8>().prop_map(Op::End),
        2 => (any::<u8>(), any::<u8>()).prop_map(|(i, w)| Op::Pin(i, w)),
        1 => any::<u8>().prop_map(Op::Policy),
        2 => any::<i8>().prop_map(Op::Outside),
        3 => any::<u16>().prop_map(Op::Tick),
        4 => Just(Op::Pass),
        2 => any::<u8>().prop_map(Op::Crash),
        2 => Just(Op::Restart),
    ]
}

fn lifecycle(id: &str) -> Evict {
    Evict {
        id: id.into(),
        step: 0,
        why: Why::Age,
        score: None,
        rule: "lifecycle".into(),
    }
}

impl World {
    fn new() -> World {
        World {
            slots: Vec::new(),
            pol: policy(0),
            avail: 60 * GB,
            now: 20 * DAY_S,
            seq: 0,
            active: BTreeSet::new(),
            makers: BTreeSet::new(),
            queued: BTreeSet::new(),
            user: BTreeSet::new(),
        }
    }

    fn ix(&self, i: u8) -> Option<usize> {
        (!self.slots.is_empty()).then(|| usize::from(i) % self.slots.len())
    }

    fn set(&mut self, ix: usize, e: &Event) {
        let s = &self.slots[ix];
        match transition(&s.state, e) {
            Ok(next) => self.slots[ix].state = next,
            Err(err) => panic!("{} {:?} on {e:?}: {err}", s.entry.item.id, s.state),
        }
    }

    fn free_bytes(&mut self, ix: usize) {
        self.avail = (self.avail + self.slots[ix].entry.item.bytes).min(DISK);
    }

    fn apply(&mut self, op: &Op) {
        match op {
            Op::Begin(k, mb, measured) => {
                let kind = KINDS[usize::from(*k) % KINDS.len()];
                let id = format!("i{}", self.seq);
                self.seq += 1;
                let bytes = u64::from(*mb) * MB;
                let entry = Entry {
                    item: DiskItem {
                        id: id.clone(),
                        kind,
                        owner: "alpha".into(),
                        machine: "m".into(),
                        bytes,
                        last_used: self.now,
                        created: self.now,
                        name: None,
                        budget_bytes: None,
                        shared: 0,
                        family: None,
                        sizing: Default::default(),
                        trust: JobTrust::Private,
                    },
                    cost_s: measured.then_some(f64::from(*mb) / 10.0),
                    uses: 1.0,
                    decayed_at: self.now,
                };
                self.avail = self.avail.saturating_sub(bytes);
                self.slots.push(Slot {
                    entry,
                    state: ItemState::Making,
                });
                // a third of the makers are processes of another serve, alive at a restart of this one
                if k % 3 == 0 {
                    self.makers.insert(id);
                }
            }
            Op::Finish(i) => {
                if let Some(ix) = self.ix(*i) {
                    if self.slots[ix].state == ItemState::Making {
                        let id = self.slots[ix].entry.item.id.clone();
                        self.makers.remove(&id);
                        self.set(ix, &Event::Made);
                    } else {
                        assert!(transition(&self.slots[ix].state, &Event::Made).is_err());
                    }
                }
            }
            Op::Fail(i) => {
                if let Some(ix) = self.ix(*i)
                    && self.slots[ix].state == ItemState::Making
                {
                    let id = self.slots[ix].entry.item.id.clone();
                    self.makers.remove(&id);
                    let e = Event::MakeFailed {
                        evict: lifecycle(&id),
                        trash: format!("trash/{id}"),
                    };
                    self.set(ix, &e);
                }
            }
            Op::Start(i) => {
                if let Some(ix) = self.ix(*i) {
                    let id = self.slots[ix].entry.item.id.clone();
                    if matches!(self.slots[ix].state, ItemState::Kept { .. }) {
                        self.set(ix, &Event::Hold(format!("job-{id}")));
                        let half = self.pol.kind(self.slots[ix].entry.item.kind).half_life_s;
                        used(&mut self.slots[ix].entry, self.now, half);
                        self.slots[ix].entry.item.last_used = self.now;
                        self.active.insert(id);
                    } else {
                        assert!(
                            transition(&self.slots[ix].state, &Event::Hold("job".into())).is_err(),
                            "only a Kept item can be taken"
                        );
                    }
                }
            }
            Op::End(i) => {
                if let Some(ix) = self.ix(*i)
                    && matches!(self.slots[ix].state, ItemState::Held { .. })
                {
                    let id = self.slots[ix].entry.item.id.clone();
                    self.set(ix, &Event::Release);
                    self.slots[ix].entry.item.last_used = self.now;
                    self.active.remove(&id);
                }
            }
            Op::Pin(i, which) => {
                if let Some(ix) = self.ix(*i) {
                    let id = self.slots[ix].entry.item.id.clone();
                    let set = if which % 2 == 0 {
                        &mut self.user
                    } else {
                        &mut self.queued
                    };
                    if !set.remove(&id) {
                        set.insert(id);
                    }
                }
            }
            Op::Policy(n) => self.pol = policy(*n),
            Op::Outside(d) => {
                let delta = i128::from(*d) * i128::from(GB);
                let now = i128::from(self.avail) + delta;
                self.avail = now.clamp(0, i128::from(DISK)) as u64;
            }
            Op::Tick(m) => self.now += u64::from(*m) * 60,
            Op::Pass => self.pass(None),
            Op::Crash(n) => {
                self.pass(Some(*n));
                self.restart();
            }
            Op::Restart => self.restart(),
        }
    }

    fn pins(&self) -> PlanPins {
        PlanPins {
            active: self.active.clone(),
            queued: self.queued.clone(),
            user: self.user.clone(),
            ..Default::default()
        }
    }

    /// The items a plan reads: what is kept or held.
    fn planned_items(&self) -> Vec<Entry> {
        self.slots
            .iter()
            .filter(|s| matches!(s.state, ItemState::Kept { .. } | ItemState::Held { .. }))
            .map(|s| s.entry.clone())
            .collect()
    }

    fn make_plan(&self) -> Vec<Evict> {
        self.make_plan_noted().0
    }

    /// The plan and the quota it could not meet.
    fn make_plan_noted(&self) -> (Vec<Evict>, Vec<Shortfall>) {
        let pass = Pass {
            df: Df {
                total: DISK,
                avail: self.avail,
            },
            trash_pending: 0,
            idle: true,
            now: self.now,
        };
        plan_noted(&pass, &self.planned_items(), &self.pins(), &self.pol)
    }

    /// What the host does first in every pass: empty the trash of what an earlier pass or a failed making left.
    fn empty_trash(&mut self) {
        for ix in 0..self.slots.len() {
            if matches!(self.slots[ix].state, ItemState::Trashed { .. }) {
                let at = self.now;
                self.set(ix, &Event::Emptied(at));
                self.free_bytes(ix);
            }
        }
    }

    /// One pass: finish what is in trash, plan, carry the plan out step by step. LIMIT cuts it after that many
    /// micro-steps (a crash).
    fn pass(&mut self, limit: Option<u8>) {
        self.empty_trash();
        let evicts = self.make_plan();
        assert!(
            evicts.len() <= self.pol.max_removals as usize,
            "{} removals",
            evicts.len()
        );
        let mut seen = BTreeSet::new();
        for ev in &evicts {
            assert!(seen.insert(ev.id.clone()), "{} is planned twice", ev.id);
            let ix = self
                .slots
                .iter()
                .position(|s| s.entry.item.id == ev.id)
                .expect("a planned item exists");
            assert!(
                !self.active.contains(&ev.id),
                "{} is active and planned",
                ev.id
            );
            assert_ne!(
                self.slots[ix].entry.item.kind,
                ItemKind::Unknown,
                "a foreign entry is planned"
            );
        }
        let mut budget = limit.map_or(usize::MAX, |n| usize::from(n) % 7);
        'plan: for ev in evicts {
            let ix = self
                .slots
                .iter()
                .position(|s| s.entry.item.id == ev.id)
                .expect("a planned item exists");
            let trash = format!("trash/{}", ev.id);
            let at = self.now;
            for e in [Event::Plan(ev), Event::Renamed(trash), Event::Emptied(at)] {
                if budget == 0 {
                    break 'plan;
                }
                budget -= 1;
                let last = matches!(e, Event::Emptied(_));
                self.set(ix, &e);
                if last {
                    self.free_bytes(ix);
                }
            }
        }
        if limit.is_none() {
            for s in &self.slots {
                assert!(
                    !matches!(
                        s.state,
                        ItemState::Doomed { .. } | ItemState::Trashed { .. }
                    ),
                    "{} is not at an end after a pass: {:?}",
                    s.entry.item.id,
                    s.state
                );
            }
        }
    }

    /// What the host does at start, per `on_restart`.
    fn restart(&mut self) {
        for ix in 0..self.slots.len() {
            let step = on_restart(&self.slots[ix].state);
            self.set(ix, &Event::Restart);
            let id = self.slots[ix].entry.item.id.clone();
            let at = self.now;
            match step {
                RestartStep::Stay | RestartStep::Replan => {}
                RestartStep::CheckMaker => {
                    // the maker's claim decides: a live maker (another serve's) keeps its item `Making`
                    if self.makers.contains(&id) {
                        continue;
                    }
                    let e = Event::MakeFailed {
                        evict: lifecycle(&id),
                        trash: format!("trash/{id}"),
                    };
                    self.set(ix, &e);
                    self.set(ix, &Event::Emptied(at));
                    self.free_bytes(ix);
                }
                RestartStep::CheckHolder => {
                    if !self.active.contains(&id) {
                        self.set(ix, &Event::Release);
                    }
                }
                RestartStep::FinishRemoval(_) => {
                    self.set(ix, &Event::Emptied(at));
                    self.free_bytes(ix);
                }
            }
        }
        // a live maker's item is still `Making` (it survived the restart of another serve)
        for id in &self.makers {
            let state = self
                .slots
                .iter()
                .find(|s| s.entry.item.id == *id)
                .map(|s| &s.state);
            assert_eq!(
                state,
                Some(&ItemState::Making),
                "{id}: a live maker's item did not survive the restart"
            );
        }
        for s in &self.slots {
            let ok = match &s.state {
                ItemState::Kept { .. } | ItemState::Gone { .. } => true,
                ItemState::Held { .. } => self.active.contains(&s.entry.item.id),
                ItemState::Making => self.makers.contains(&s.entry.item.id),
                ItemState::Doomed { .. } | ItemState::Trashed { .. } => false,
            };
            assert!(
                ok,
                "{} is not at rest after a restart: {:?}",
                s.entry.item.id, s.state
            );
        }
    }

    fn snapshot(&self) -> (Vec<ItemState>, u64) {
        (
            self.slots.iter().map(|s| s.state.clone()).collect(),
            self.avail,
        )
    }

    /// What holds after every event.
    fn check(&self) {
        let mut ids = BTreeSet::new();
        for s in &self.slots {
            let id = &s.entry.item.id;
            assert!(ids.insert(id.clone()), "{id} twice");
            assert!(
                !s.state.reason().is_empty(),
                "{id} has no reason: {:?}",
                s.state
            );
            let held = matches!(s.state, ItemState::Held { .. });
            assert_eq!(
                held,
                self.active.contains(id),
                "{id}: {:?} against the active set",
                s.state
            );
        }
    }

    /// With no more events the passes end: every job ends, every making finishes, and passes run until one plans
    /// nothing, within `ceil(items / max-removals) + 1` of them. Then each item still kept is held back by a named
    /// reason, or the disk and the budgets are met.
    fn settle(&mut self) {
        for ix in 0..self.slots.len() {
            let id = self.slots[ix].entry.item.id.clone();
            match self.slots[ix].state {
                ItemState::Held { .. } => {
                    self.set(ix, &Event::Release);
                    self.active.remove(&id);
                }
                ItemState::Making => {
                    self.makers.remove(&id);
                    self.set(ix, &Event::Made);
                }
                _ => {}
            }
        }
        self.check();
        self.now += DAY_S;
        let max = self.pol.max_removals as usize;
        let rounds = self.slots.len().div_ceil(max) + 1;
        self.empty_trash();
        for _ in 0..rounds {
            if self.make_plan().is_empty() {
                break;
            }
            self.pass(None);
        }
        assert!(
            self.make_plan().is_empty(),
            "the passes did not end within {rounds} rounds"
        );
        for s in &self.slots {
            assert!(
                matches!(s.state, ItemState::Kept { .. } | ItemState::Gone { .. }),
                "{} is not at rest: {:?}",
                s.entry.item.id,
                s.state
            );
        }
        self.explain_the_rest();
    }

    fn explain_the_rest(&self) {
        let p = &self.pol;
        let items = self.planned_items();
        let ours: u64 = items
            .iter()
            .filter(|e| e.item.kind != ItemKind::Unknown)
            .map(|e| e.item.bytes)
            .sum();
        let kept: Vec<&Entry> = items
            .iter()
            .filter(|e| e.item.kind != ItemKind::Unknown)
            .collect();
        let user = |e: &Entry| self.user.contains(&e.item.id);
        let queued = |e: &Entry| self.queued.contains(&e.item.id);
        let never = |e: &Entry| p.kind(e.item.kind).style == Style::Never;
        let young =
            |e: &Entry| self.now.saturating_sub(e.item.last_used) < p.kind(e.item.kind).min_age_s;
        let reserve = |e: &Entry| ours.saturating_sub(e.item.bytes) < p.reserve;
        let name = |e: &Entry| format!("{} ({:?}, {} B)", e.item.id, e.item.kind, e.item.bytes);
        if self.avail < p.stop_floor {
            for e in &kept {
                assert!(
                    user(e),
                    "below the stop floor and {} is not held back by a user pin",
                    name(e)
                );
            }
        } else if self.avail < p.clean_below {
            for e in &kept {
                assert!(
                    user(e) || queued(e) || never(e) || young(e) || reserve(e),
                    "below clean-below ({} of {}) and {} has no reason to stay",
                    self.avail,
                    p.clean_below,
                    name(e)
                );
            }
        }
        // over total every kept item has a reason to stay, or the plan said that the items that may go cannot meet it (it
        // then removed no live item for it: the disk plan review of 2026-12-20)
        let short = self.make_plan_noted().1;
        let unmet = |b: Budget| short.iter().any(|s| s.budget == b);
        if ours > p.total && !unmet(Budget::Total) {
            for e in &kept {
                assert!(
                    user(e) || queued(e) || never(e) || young(e) || reserve(e),
                    "over total ({ours} of {}) and {} has no reason to stay",
                    p.total,
                    name(e)
                );
            }
        }
        // over the quota every kept item has a reason to stay, or the plan said that the items that may go cannot meet it
        // (it then removed no live item for the quota, and names the biggest holder)
        if let Some(q) = p.quota
            && ours > q
            && !unmet(Budget::Quota)
        {
            for e in &kept {
                assert!(
                    user(e) || queued(e) || young(e),
                    "over the quota and {} has no reason to stay",
                    name(e)
                );
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(160))]

    /// [P] property (spec §6.5): over random events with crashes and restarts, every state has a reason, an active
    /// item is never planned and no foreign entry is, a pass leaves nothing half removed, a restart (or a stop) leaves
    /// only rest states and twice is once, and with no more events the passes end with every kept item explained.
    #[test]
    fn random_events_with_restarts_keep_the_invariants(ops in prop::collection::vec(op(), 1..70)) {
        let mut w = World::new();
        for o in &ops {
            w.apply(o);
            w.check();
            if matches!(o, Op::Crash(_) | Op::Restart) {
                let once = w.snapshot();
                w.restart();
                prop_assert_eq!(w.snapshot(), once, "a second restart changed the register");
            }
        }
        w.settle();
    }
}

/// [D] pure (spec §6.5): a `Kept` reason is a typed value for every kept item the model can reach.
#[test]
fn a_kept_item_names_why_it_is_kept() {
    for why in [
        KeptWhy::InBudget,
        KeptWhy::Pinned("user".into()),
        KeptWhy::MinAge,
        KeptWhy::Never,
        KeptWhy::Refused("in use".into()),
    ] {
        assert!(!ItemState::Kept { why }.reason().is_empty());
    }
}
