//! The output pool's settle scheduler (docs/develop/sleipnir.md, "The settle scheduler"): which folder's merge runs
//! next, how many run at once, and when a merge with no waiting job runs or yields.
//!
//! The first loop of the control-loops standard (docs/develop/standards/control-loops.md, [`styri`]): [`step`] is one
//! pure function of the budget, the facts of one look, the event, the targets and the settings, and returns the new
//! budget and the [`Decision`]s, each with its [`Reason`]. It holds no folder state: the folder records (the register)
//! and the merges in flight (the executor's calls) are the facts' owners, and `sleipnir serve` builds [`Facts`] from
//! them at each event.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use styri::Band;
/// The trait that says a [`Reason`] (its code and its words), for the executor's log.
pub use styri::Reason as Words;

use crate::model::Priority;

#[cfg(test)]
mod tests;

/// What a pool folder is to the scheduler, read from its record and the executor's calls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// No layer, or nothing for a merge to do.
    Idle,
    /// Layers are open on it: no merge may run (no lower may change under a mounted overlay).
    Busy,
    /// No layer is open and a good layer is closed: its merge may run.
    Waiting,
    /// No layer is open and every closed layer is not good: its layers are dropped, with no renames.
    BadOnly,
    /// Its merge began and no call runs it (it yielded, or a restart found it): it keeps every borrower off the folder.
    Paused,
    /// A merge call runs it; DEMANDED: a waiting job needed it when it started.
    Running { demanded: bool },
}

/// One pool folder as the scheduler sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct FolderFact {
    pub id: String,
    pub kind: Kind,
    /// The depth of the chain of its newest good closed layer (that layer and, through `over`, the layers below it).
    pub depth: u32,
    /// The entries of that chain's uppers, as the releases counted them.
    pub entries: u64,
    /// What its earlier merges cost (its record's).
    pub rates: Option<MergeRates>,
}

/// The jobs that wait for a folder's merge (the hub's holds, and the runner's own starts that met the merge).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Demand {
    pub folder: String,
    /// The highest effective priority of the jobs that wait for it.
    pub priority: Priority,
    /// The most jobs of one check that wait for one of those jobs (the critical path).
    pub dependents: u32,
    /// How many jobs wait for it.
    pub waiting: u32,
}

/// The facts of one look.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Facts {
    pub folders: Vec<FolderFact>,
    pub demand: Vec<Demand>,
    /// The IO full share of the controller's last look, percent. None: the machine has no pressure file; then the budget
    /// holds where it is (it neither grows nor falls on the pressure) and a merge no job waits for may run (nothing says
    /// the disk is busy, and a folder's layers must end).
    pub io_pct: Option<f64>,
    /// The deepest stack the pool's file system mounts (the probe's `ShareFacts::stack_max`; 0: no stacking). None: the
    /// probe failed, so nothing is known; then the settings' `stack_max` alone bounds a stack, and no folder drains
    /// because of the file system.
    pub stack_probe: Option<u32>,
    /// How many pool folders that no job holds keep what no sync covered (`Folder::known_durable` is false).
    pub undurable: u32,
    /// The folder that has waited longest for its sync, when that is over the bound ([`SYNC_WITHIN`]) and no merge of it
    /// runs: its sync waits for no quiet disk any more.
    pub overdue: Option<Overdue>,
}

/// A folder that has waited longer than [`SYNC_WITHIN`] for the sync that covers its files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Overdue {
    pub folder: String,
    /// How long it has waited, seconds.
    pub secs: u64,
}

/// How long a folder's files may stay uncovered by a sync before its sync runs on a busy disk and beside a merge too. Until
/// then a power loss costs the folder's files (a cold build). It is twice the age at which the kernel writes a dirty page by
/// itself (`vm.dirty_expire_centisecs`, 30 s by default), so by then most of the folder's pages are on the disk and the
/// sync waits for little; a shorter time would write pages that a build still replaces.
// fixed: invariant — tied to the kernel's writeback age, not to the machine's size or load
pub const SYNC_WITHIN: std::time::Duration = std::time::Duration::from_secs(60);

/// One kind of file system call of a merge: how many ran and their seconds in all.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CallTally {
    pub n: u64,
    pub s: f64,
}

/// The calls of one merge by kind (`readdir`, `stat`, `xattr`, `chmod`, `rename`, `set_times`, `sync`).
pub type Tally = BTreeMap<String, CallTally>;

/// What one kind of call costs a folder's merge: calls per entry and seconds per call, each an average of its merges.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct KindRate {
    pub per_entry: f64,
    pub secs: f64,
}

/// What a folder's merges cost, by kind of call: kept in the folder's record, written only at its `MergeEnd`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MergeRates {
    pub kinds: BTreeMap<String, KindRate>,
}

// fixed: invariant — the newest merge and the average before it weigh the same (a mean of two), so one odd merge moves
// a rate by half and two in a row move it most of the way
const LEARN: f64 = 0.5;

/// The kind of call that is one for each layer of a merge's chain, whatever its entries: the commit that makes the
/// layer's renames durable. Its time follows what the other jobs left to write, not the merge's entries (desktop,
/// 2026-12-21: 90 s for 76 entries, 4 s for 5,276), so it is never a cost per entry.
pub const SYNC: &str = "sync";

impl MergeRates {
    /// The seconds one entry costs: every kind of call but [`SYNC`].
    pub fn secs_per_entry(&self) -> f64 {
        self.kinds
            .iter()
            .filter(|(kind, _)| kind.as_str() != SYNC)
            .map(|(_, k)| k.per_entry * k.secs)
            .sum()
    }

    /// The seconds one layer's commit costs ([`SYNC`]); 0 before a merge measured one.
    pub fn sync_s(&self) -> f64 {
        self.kinds.get(SYNC).map_or(0.0, |k| k.secs)
    }

    /// These rates with the merge of ENTRIES entries and its TALLY learned.
    pub fn learned(&self, tally: &Tally, entries: u64) -> MergeRates {
        let mut out = self.clone();
        for (kind, t) in tally {
            if t.n == 0 {
                continue;
            }
            let now = KindRate {
                per_entry: t.n as f64 / entries.max(1) as f64,
                secs: t.s / t.n as f64,
            };
            out.kinds
                .entry(kind.clone())
                .and_modify(|k| {
                    k.per_entry = k.per_entry * (1.0 - LEARN) + now.per_entry * LEARN;
                    k.secs = k.secs * (1.0 - LEARN) + now.secs * LEARN;
                })
                .or_insert(now);
        }
        out
    }

    /// The kind of call whose seconds per call in TALLY are more than RISE_PCT over these rates; none: no rise.
    pub fn rose(&self, tally: &Tally, rise_pct: f64) -> Option<String> {
        tally
            .iter()
            .filter(|(_, t)| t.n > 0)
            .find(|(kind, t)| {
                self.kinds.get(*kind).is_some_and(|k| {
                    k.secs > 0.0 && t.s / t.n as f64 > k.secs * (1.0 + rise_pct / 100.0)
                })
            })
            .map(|(kind, _)| kind.clone())
    }
}

/// The default quiet band: a merge no job waits for starts under 10 % of IO full and yields at 20 %.
const QUIET: Band = Band::of(10.0, 20.0);

/// The settle's targets: shares of the IO full pressure, percent (`jobs.sizing.merge.io-target` and `quiet`, a table of
/// `enter` and `leave`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Targets {
    /// The budget may grow at a merge's end while the pressure is under it, and falls when the pressure reaches it.
    pub io_target: f64,
    /// A merge no job waits for starts while the pressure is under the band's `enter` and yields when it reaches its
    /// `leave` (two levels: a housekeeping merge does not flap at one level).
    pub quiet: Band,
}

impl Default for Targets {
    fn default() -> Targets {
        Targets {
            io_target: 30.0,
            quiet: QUIET,
        }
    }
}

/// The settle's settings (`jobs.sizing.merge.rise-pct`, `step`, `max`, `stack-max`, `drain-at`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Settings {
    /// A seconds per call this much (percent) over the folder's rate is a rise.
    pub rise_pct: f64,
    /// How much the budget grows at once.
    pub step: u32,
    /// The most merges at once.
    pub max: u32,
    /// The deepest stack a job takes, whatever the file system mounts (a deep overlay slows each lookup).
    pub stack_max: u32,
    /// The chain depth at which a folder takes no new stacked layer; none: half the stack bound, at least 2.
    pub drain_at: Option<u32>,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            rise_pct: 50.0,
            step: 1,
            max: 4,
            stack_max: 8,
            drain_at: None,
        }
    }
}

impl Settings {
    /// The stack bound: the lower of what the file system mounts (PROBE) and `stack_max`.
    pub fn stack_bound(&self, probe: u32) -> u32 {
        probe.min(self.stack_max)
    }

    /// The chain depth at which a folder drains, for the file system's PROBE: `drain_at`, or half the stack bound and at
    /// least 2; never so deep that a stacked layer (the chain and one more) would pass the bound. 0: no stack stands.
    pub fn drain_mark(&self, probe: u32) -> u32 {
        let bound = self.stack_bound(probe);
        self.drain_at
            .unwrap_or((bound / 2).max(2))
            .min(bound.saturating_sub(1))
    }

    /// Whether a chain at DEPTH takes one more stacked layer on a file system that mounts PROBE lowers: its stack (the
    /// chain's uppers and the data) and the new layer stay within the stack bound. The drain mark stops no stack: it only
    /// makes the folder's merge run as soon as no job holds it (the approved rule "demand first, stack not wait").
    pub fn stacks(&self, depth: u32, probe: u32) -> bool {
        depth < self.stack_bound(probe)
    }
}

/// The settle's table as the user writes it (`jobs.sizing.merge`, a machine's own too): its targets and its settings, one
/// level of keys (`io-target`, `quiet`, `rise-pct`, `step`, `max`, `stack-max`, `drain-at`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Table {
    #[serde(flatten)]
    pub targets: Targets,
    #[serde(flatten)]
    pub settings: Settings,
}

/// What happened.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The facts changed: a demand frame, a layer closed, a start that waits, a look of the controller.
    Look,
    /// FOLDER's merge ended with TALLY; PRIOR: its rates before this merge.
    MergeEnded {
        folder: String,
        tally: Tally,
        prior: Option<MergeRates>,
    },
    /// FOLDER's merge yielded between two entries: it is paused.
    MergeYielded { folder: String },
    /// FOLDER's merge failed (its folder is trashed).
    MergeFailed { folder: String },
    /// The runner started.
    Restart,
}

/// Why the scheduler did something.
#[derive(Clone, Debug, PartialEq)]
pub enum Reason {
    /// Jobs wait for the folder: the highest priority, the critical path and the count.
    Demand {
        priority: Priority,
        dependents: u32,
        waiting: u32,
    },
    /// The folder's merge is half done and keeps every borrower off it.
    Paused,
    /// No job waits, the disk is quiet: the cheapest merge first, its estimated seconds.
    Quiet { cost_s: f64 },
    /// The disk is no longer quiet (the IO full share, percent).
    NotQuiet { io_pct: f64 },
    /// A demanded merge needs the slot.
    SlotNeeded { folder: String },
    /// Every closed layer is not good.
    NoGoodLayer,
    /// The chain reached its drain mark: the folder merges as soon as no job holds it.
    DrainMark { depth: u32, mark: u32 },
    /// The chain reached the stack bound: no new layer stacks on it.
    StackBound { depth: u32, bound: u32 },
    /// The budget grew: the pressure is under its target and no call rose.
    Under { io_pct: f64 },
    /// The budget fell: the pressure reached its target.
    Pressure { io_pct: f64 },
    /// The budget fell: this kind of call rose over its rate.
    CallRose { kind: String },
    /// RUNNING merges run, the most at once (`max`): the one bound of a merge that jobs wait for.
    AtMax { running: u32 },
    /// The budget's first value.
    Start,
    /// The disk is quiet, no merge runs, and N folders hold what no sync covered.
    Undurable { folders: u32 },
    /// A folder has waited SECS for its sync, over the bound: it waits for no quiet disk any more.
    Overdue { secs: u64 },
}

impl styri::Reason for Reason {
    fn code(&self) -> &'static str {
        match self {
            Reason::Demand { .. } => "demand",
            Reason::Paused => "paused",
            Reason::Quiet { .. } => "quiet",
            Reason::NotQuiet { .. } => "not-quiet",
            Reason::SlotNeeded { .. } => "slot-needed",
            Reason::NoGoodLayer => "no-good-layer",
            Reason::DrainMark { .. } => "drain-mark",
            Reason::StackBound { .. } => "stack-bound",
            Reason::Under { .. } => "under",
            Reason::Pressure { .. } => "pressure",
            Reason::CallRose { .. } => "call-rose",
            Reason::AtMax { .. } => "at-max",
            Reason::Start => "start",
            Reason::Undurable { .. } => "undurable",
            Reason::Overdue { .. } => "overdue",
        }
    }

    fn words(&self) -> String {
        match self {
            Reason::Demand {
                priority,
                dependents,
                waiting,
            } => format!(
                "{waiting} job(s) wait for it, the highest at P{}, {dependents} job(s) after one of them",
                priority.number()
            ),
            Reason::Paused => "its merge is half done and keeps every job off the folder".into(),
            Reason::Quiet { cost_s } => {
                format!(
                    "no job waits and the disk is quiet: the cheapest merge (about {cost_s:.1} s)"
                )
            }
            Reason::NotQuiet { io_pct } => {
                format!("the disk is no longer quiet (IO full {io_pct:.1} %)")
            }
            Reason::SlotNeeded { folder } => {
                format!("the merge of {folder}, which jobs wait for, needs its slot")
            }
            Reason::NoGoodLayer => "no closed layer is good: the layers are dropped".into(),
            Reason::DrainMark { depth, mark } => {
                format!(
                    "its chain of {depth} layer(s) reached the drain mark {mark}: it merges as soon as no job holds it"
                )
            }
            Reason::StackBound { depth, bound } => {
                format!(
                    "its chain of {depth} layer(s) is at the stack bound {bound}: no new layer stacks on it until its merge"
                )
            }
            Reason::Under { io_pct } => {
                format!(
                    "IO full {io_pct:.1} % is under its target and no call rose: one more merge at once"
                )
            }
            Reason::Pressure { io_pct } => {
                format!("IO full {io_pct:.1} % reached its target: one merge less at once")
            }
            Reason::CallRose { kind } => {
                format!("the {kind} calls took longer than their rate: one merge less at once")
            }
            Reason::AtMax { running } => {
                format!("{running} merge(s) run, the most at once (`max`)")
            }
            Reason::Start => "one merge at a time at the start".into(),
            Reason::Undurable { folders } => format!(
                "the disk is quiet and no merge runs: one sync makes {folders} folder(s) known durable"
            ),
            Reason::Overdue { secs } => format!(
                "its files wait for a sync since {secs} s: one sync of this folder, on a busy disk too"
            ),
        }
    }
}

/// What the executor does.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// Start (or resume) FOLDER's merge; DEMANDED: a job waits for it.
    Merge { folder: String, demanded: bool },
    /// End FOLDER's running merge between two entries.
    Yield { folder: String },
    /// Drop FOLDER's layers (none is good), outside the budget.
    Drop { folder: String },
    /// FOLDER takes no new stacked layer until its chain is merged: its chain is at the stack bound.
    Drain { folder: String },
    /// The budget is N merges at once.
    Limit { n: u32 },
    /// The files of the folders that no sync covered are written to the disk and become known durable (the reboot rule,
    /// docs/develop/sleipnir.md "Known durable"). FOLDER: only that one, which waited too long; none: all of them, on a
    /// quiet disk with no merge.
    Sync { folder: Option<String> },
}

/// One action with its reason.
pub type Decision = styri::Decision<Action, Reason>;

/// What the scheduler last decided for one folder, as the runner tells the hub (`settle` frame) and `jobs why` says it:
/// the action's code (`merge`, `yield`, `drop`, `drain`, `wait`), the reason's code and its words with their numbers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Why {
    pub folder: String,
    pub action: String,
    pub reason: String,
    pub words: String,
}

/// The scheduler's view after a step: the last decision for each folder that has layers or jobs that wait for it, and
/// for no other (bounded by the folders, never by the history). A folder the step decided takes that decision; a running
/// merge keeps the decision that started it (from PREV); any other says that it waits: a folder that jobs wait for and
/// whose merge may run waits only because `max` merges run (the budget never holds it), every other with the budget's
/// reason. Sorted by folder.
pub fn view(prev: &[Why], decisions: &[Decision], facts: &Facts, state: &State) -> Vec<Why> {
    use styri::Reason as _;
    let merges = facts
        .folders
        .iter()
        .filter(|x| matches!(x.kind, Kind::Running { .. }))
        .count()
        + decisions
            .iter()
            .filter(|d| matches!(d.action(), Action::Merge { .. }))
            .count();
    let at_max = Reason::AtMax {
        running: u32::try_from(merges).unwrap_or(u32::MAX),
    };
    let said = |folder: &str, action: &str, reason: &Reason| Why {
        folder: folder.to_string(),
        action: action.to_string(),
        reason: reason.code().to_string(),
        words: reason.words(),
    };
    let mut ids: Vec<&str> = facts
        .folders
        .iter()
        .filter(|x| x.kind != Kind::Idle)
        .map(|x| x.id.as_str())
        .chain(facts.demand.iter().map(|d| d.folder.as_str()))
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids.into_iter()
        .map(|id| {
            let decided = decisions.iter().rev().find_map(|d| {
                let (code, folder) = match d.action() {
                    Action::Merge { folder, .. } => ("merge", folder),
                    Action::Yield { folder } => ("yield", folder),
                    Action::Drop { folder } => ("drop", folder),
                    Action::Drain { folder } => ("drain", folder),
                    Action::Limit { .. } | Action::Sync { .. } => return None,
                };
                (folder == id).then(|| said(id, code, d.reason()))
            });
            let running = facts
                .folders
                .iter()
                .any(|x| x.id == id && matches!(x.kind, Kind::Running { .. }));
            decided
                .or_else(|| {
                    running
                        .then(|| prev.iter().find(|w| w.folder == id).cloned())
                        .flatten()
                })
                .unwrap_or_else(|| {
                    let owed = facts.demand.iter().any(|d| d.folder == id)
                        && facts
                            .folders
                            .iter()
                            .any(|x| x.id == id && matches!(x.kind, Kind::Waiting | Kind::Paused));
                    said(id, "wait", if owed { &at_max } else { &state.reason })
                })
        })
        .collect()
}

/// The scheduler's own state: the budget only.
#[derive(Clone, Debug, PartialEq)]
pub struct State {
    pub limit: u32,
    pub reason: Reason,
}

impl State {
    /// The budget a runner starts with: one merge at a time.
    pub fn start() -> State {
        State {
            limit: 1,
            reason: Reason::Start,
        }
    }
}

/// What FOLDER's merge would cost, seconds: its entries at the per-entry rates, plus one commit for each layer of its
/// chain ([`MergeRates::sync_s`]); its entries where it has no rates.
pub fn cost(f: &FolderFact) -> f64 {
    let entries = f.entries as f64;
    f.rates.as_ref().map_or(entries, |r| {
        entries * r.secs_per_entry() + f64::from(f.depth) * r.sync_s()
    })
}

/// The budget after event E (rule 3): it grows by `step` at a merge's end while the pressure is under its target and no
/// call rose, and falls by one when the pressure reached the target (also at a look) or a call rose; 1 to `max`.
fn budget(st: &State, f: &Facts, e: &Event, t: &Targets, s: &Settings) -> State {
    let fall = |reason| State {
        limit: st.limit.saturating_sub(1).max(1),
        reason,
    };
    let over = f.io_pct.filter(|p| *p >= t.io_target);
    match e {
        Event::Restart => State::start(),
        Event::MergeEnded { tally, prior, .. } => {
            if let Some(io_pct) = over {
                fall(Reason::Pressure { io_pct })
            } else if let Some(kind) = prior.as_ref().and_then(|p| p.rose(tally, s.rise_pct)) {
                fall(Reason::CallRose { kind })
            } else if let Some(io_pct) = f.io_pct {
                State {
                    limit: st.limit.saturating_add(s.step).min(s.max.max(1)),
                    reason: Reason::Under { io_pct },
                }
            } else {
                st.clone()
            }
        }
        Event::Look => match over {
            Some(io_pct) if st.limit > 1 => fall(Reason::Pressure { io_pct }),
            _ => st.clone(),
        },
        Event::MergeYielded { .. } | Event::MergeFailed { .. } => st.clone(),
    }
}

/// The scheduler as a [`styri::Loop`].
pub struct Settle;

impl styri::Loop for Settle {
    type State = State;
    type Facts = Facts;
    type Event = Event;
    type Action = Action;
    type Reason = Reason;
    type Targets = Targets;
    type Settings = Settings;

    fn step(st: &State, f: &Facts, e: &Event, t: &Targets, s: &Settings) -> (State, Vec<Decision>) {
        step(st, f, e, t, s)
    }
}

/// The budget, the actions and their reasons for event E on facts F.
pub fn step(st: &State, f: &Facts, e: &Event, t: &Targets, s: &Settings) -> (State, Vec<Decision>) {
    let next = budget(st, f, e, t, s);
    let mut out = vec![];
    if next.limit != st.limit {
        out.push(Decision::new(
            Action::Limit { n: next.limit },
            next.reason.clone(),
        ));
    }
    let probe = f.stack_probe.unwrap_or(s.stack_max);
    let (mark, bound) = (s.drain_mark(probe), s.stack_bound(probe));
    let demand_of = |id: &str| f.demand.iter().find(|d| d.folder == id);
    // outside the budget: the drops (no renames) and the drains: a busy folder at the stack bound takes no new layer (a
    // fact of the record, said with its reason); one past its drain mark still stacks
    for x in &f.folders {
        let folder = x.id.clone();
        match x.kind {
            Kind::BadOnly => out.push(Decision::new(Action::Drop { folder }, Reason::NoGoodLayer)),
            Kind::Busy if !s.stacks(x.depth, probe) => out.push(Decision::new(
                Action::Drain { folder },
                Reason::StackBound {
                    depth: x.depth,
                    bound,
                },
            )),
            _ => {}
        }
    }
    let running = f
        .folders
        .iter()
        .filter(|x| matches!(x.kind, Kind::Running { .. }))
        .count();
    // the budget's free slots: of every merge no job waits for
    let mut slots = (next.limit as usize).saturating_sub(running);
    // the free slots of the merges a job waits for: such a job is demand, so the IO budget never holds it (desktop,
    // 2026-12-22: a build waited on "IO full 32.7 %" with 40 % of the CPU idle); only the user's `max` bounds them
    let mut demand_slots = (s.max.max(1) as usize).saturating_sub(running);
    let mergeable = |x: &&FolderFact| matches!(x.kind, Kind::Waiting | Kind::Paused);
    // rule 1 and 5: the demanded first (a paused one ahead of others of its priority), then the most dependents, the
    // most waiting jobs and the cheapest
    let mut demanded: Vec<(&FolderFact, &Demand)> = f
        .folders
        .iter()
        .filter(mergeable)
        .filter_map(|x| demand_of(&x.id).map(|d| (x, d)))
        .collect();
    // the drain mark: a folder whose chain reached it merges as soon as no job holds it, as demanded work (on a busy disk
    // too), after the folders jobs wait for; the deepest chain first
    let mut marked: Vec<&FolderFact> = f
        .folders
        .iter()
        .filter(mergeable)
        .filter(|x| demand_of(&x.id).is_none() && x.depth >= mark)
        .collect();
    marked.sort_by(|a, b| b.depth.cmp(&a.depth).then(a.id.cmp(&b.id)));
    demanded.sort_by(|(xa, da), (xb, db)| {
        let not_paused = |x: &FolderFact| x.kind != Kind::Paused;
        (da.priority.number(), not_paused(xa))
            .cmp(&(db.priority.number(), not_paused(xb)))
            .then(db.dependents.cmp(&da.dependents))
            .then(db.waiting.cmp(&da.waiting))
            .then(cost(xa).total_cmp(&cost(xb)))
            .then(xa.id.cmp(&xb.id))
    });
    let mut housekeeping: Vec<&FolderFact> = f
        .folders
        .iter()
        .filter(|x| x.kind == Kind::Running { demanded: false })
        .collect();
    let was_quiet = !housekeeping.is_empty();
    let mut yielded: Vec<String> = vec![];
    for (x, d) in demanded {
        let within = slots > 0;
        if demand_slots > 0 {
            demand_slots -= 1;
            slots = slots.saturating_sub(1);
            let reason = if x.kind == Kind::Paused {
                Reason::Paused
            } else {
                Reason::Demand {
                    priority: d.priority,
                    dependents: d.dependents,
                    waiting: d.waiting,
                }
            };
            out.push(Decision::new(
                Action::Merge {
                    folder: x.id.clone(),
                    demanded: true,
                },
                reason,
            ));
        }
        // over the budget (or at `max`) a merge no job waits for gives its place back: the merges come back to the budget,
        // and at `max` the next step starts the demanded merge
        if !within && let Some(h) = housekeeping.pop() {
            yielded.push(h.id.clone());
            out.push(Decision::new(
                Action::Yield {
                    folder: h.id.clone(),
                },
                Reason::SlotNeeded {
                    folder: x.id.clone(),
                },
            ));
        }
    }
    let mut marked_ids: Vec<&str> = vec![];
    for x in marked {
        if slots == 0 {
            break;
        }
        slots -= 1;
        marked_ids.push(&x.id);
        out.push(Decision::new(
            Action::Merge {
                folder: x.id.clone(),
                demanded: true,
            },
            Reason::DrainMark {
                depth: x.depth,
                mark,
            },
        ));
    }
    // rule 5: the quiet band, with two levels; no pressure file: quiet (nothing says the disk is busy)
    let quiet = f.io_pct.is_none_or(|p| t.quiet.holds(was_quiet, p));
    if quiet {
        // rule 4: a merge no job waits for, the cheapest first
        let mut rest: Vec<&FolderFact> = f
            .folders
            .iter()
            .filter(mergeable)
            .filter(|x| demand_of(&x.id).is_none() && !marked_ids.contains(&x.id.as_str()))
            .collect();
        rest.sort_by(|a, b| cost(a).total_cmp(&cost(b)).then(a.id.cmp(&b.id)));
        for x in rest.into_iter().take(slots) {
            out.push(Decision::new(
                Action::Merge {
                    folder: x.id.clone(),
                    demanded: false,
                },
                Reason::Quiet { cost_s: cost(x) },
            ));
        }
        // rule 6: what no sync covered becomes known durable while the disk is quiet and no merge runs or starts (a
        // merge changes the folders again; a sync never stands on its path)
        let merging = running > 0
            || out
                .iter()
                .any(|d| matches!(d.action(), Action::Merge { .. }));
        if f.undurable > 0 && !merging {
            out.push(Decision::new(
                Action::Sync { folder: None },
                Reason::Undurable {
                    folders: f.undurable,
                },
            ));
        }
    } else if let Some(io_pct) = f.io_pct {
        for h in housekeeping {
            if !yielded.contains(&h.id) {
                out.push(Decision::new(
                    Action::Yield {
                        folder: h.id.clone(),
                    },
                    Reason::NotQuiet { io_pct },
                ));
            }
        }
    }
    // rule 6, its bound: a folder that waited too long is synced alone, on a busy disk and beside a merge of another folder
    if let Some(o) = &f.overdue
        && !out.iter().any(|d| match d.action() {
            // this sync holds the folder already, and a merge that starts changes it again
            Action::Sync { folder: None } => true,
            Action::Merge { folder, .. } => *folder == o.folder,
            _ => false,
        })
    {
        out.push(Decision::new(
            Action::Sync {
                folder: Some(o.folder.clone()),
            },
            Reason::Overdue { secs: o.secs },
        ));
    }
    (next, out)
}
