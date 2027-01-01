//! The hub's disk register (editing-model design §4.8; docs/develop/hub.md, "Runners: the disk"): what drgnx keeps on
//! each machine's disk, as the runners report it (`Frame::Disk`), the pins the hub sends them (`Frame::Pins`), the
//! user's `runner reclaim` orders (`Frame::Evict`) and every eviction recorded with its reason (`Frame::Evicted`), in
//! `runtime.db`'s `disk_items` and `disk_evictions` (migration 12). A runner plans its own disk; the hub plans no
//! eviction after a report (artifact placement spec §7.1).
//!
//! The hub's own producers (B1's streams, urdr's backups and recordings) report the bytes they own through
//! [`DiskSource`] (2026-11-23-parallel-lines.md §2.1): their items are planned with the rest, the register asks `live`
//! before it removes one, and removes it only through the source's `remove`, never through a path of its own.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use forseti::disk::{
    ClassUse, DiskItem, DiskSource, Evicted, FsReading, HUB_MACHINE, ItemKind, ItemState,
    NoticeMemory, NoticeStep, Pins, classes, state_of, state_word,
};
use sleipnir::sync::guard::{self, Df};

pub use forseti::disk::DiskReport;

/// How long `disk_fs` keeps a machine's btrfs readings, seconds.
const FS_HISTORY_S: u64 = 30 * 24 * 3600;

/// A write to `jobs.db`, as the queue's owner runs it on the job store's connection.
pub type DiskOp = super::job::RowOp;

/// What the register knows of one machine.
#[derive(Clone, Debug, Default)]
pub struct MachineDisk {
    /// Its last report (none: never reported).
    pub report: Option<DiskReport>,
    /// When it came, epoch seconds.
    pub at: u64,
    pub items: BTreeMap<String, DiskItem>,
    /// The user's pins there.
    pub user_pins: BTreeSet<String>,
    /// The pins last sent to it.
    pub pins: Pins,
    /// The ids of its merged or retired worktrees' items ([`DiskRegister::set_merged`]).
    pub merged: BTreeSet<String>,
    /// The balance notice's memory (once a day while it holds, one "cleared").
    pub notices: NoticeMemory,
    /// How long the btrfs reclaim count has stood still at its last report, seconds.
    pub reclaim_still_s: Option<u64>,
    /// The items the runner refused to remove, with its reason, until the runner reports the item changed or gone
    /// ([`DiskRegister::report`]); the same refusal again adds no `disk_evictions` row.
    pub refused: BTreeMap<String, String>,
    /// The hub's sources that did not answer the last pass: what they hold is not known, which is not 0.
    pub unknown: Vec<String>,
}

/// One machine's disk as `runners/disk` and `runner disk` show it.
#[derive(Clone, Debug, PartialEq)]
pub struct DiskView {
    pub machine: String,
    pub free: u64,
    pub total: u64,
    pub ours: u64,
    /// The runner's count before compression, where its disk holds less ([`DiskReport::counted`]).
    pub counted: Option<u64>,
    pub quota: Option<u64>,
    pub btrfs_unallocated: Option<u64>,
    /// The quota its last pass could not meet (nothing was removed for it), with the biggest item that stays.
    pub quota_short: Option<forseti::disk::QuotaShort>,
    /// Each filesystem the runner's roots live on, as its adapters read them (the runner folder's first).
    pub fs: Vec<FsReading>,
    /// The storage may vanish: nothing is pinned there.
    pub ephemeral: bool,
    /// How long the btrfs reclaim counters have stood still, seconds (the trend `runner disk` shows).
    pub reclaim_still_s: Option<u64>,
    pub classes: Vec<ClassUse>,
    /// Each item with its state now.
    pub items: Vec<(DiskItem, ItemState)>,
    /// The items the runner refused to remove, with its reason ([`MachineDisk::refused`]).
    pub refused: BTreeMap<String, String>,
    /// The hub's own sources that did not answer at the last pass: what they hold is not known, and not 0.
    pub unknown: Vec<String>,
    /// How many items that count for `ours` have a size that the runner did not read yet: `ours` is no total then.
    pub measuring: u32,
    /// Why a build there starts from an older result than the last one ([`DiskReport::stuck`]).
    pub stuck: Vec<String>,
    /// The policy the hub resolves for this machine's disk (the floors, the total and each kind's rules); none when the
    /// hub has no source of policies.
    pub policy: Option<forseti::disk::policy::DiskPolicy>,
    /// The value of each item as the runner reported it (spec §5.5).
    pub values: BTreeMap<String, forseti::disk::value::ItemValue>,
    /// The reason of each item's state, in the runner's words.
    pub reasons: BTreeMap<String, String>,
}

/// Where a disk notice goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeRoute {
    /// The user's notices (the editor shows it, with the command).
    User,
    /// A hosted runner has no user to ask: a line in the log of the jobs running there and in the run's summary.
    JobLog,
}

/// One disk notice the register has decided to send (Task 28): the balance notice, and its "cleared" line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiskNotice {
    pub machine: String,
    pub text: String,
    /// The command for the user to run; never run by the hub.
    pub command: Option<String>,
    /// The condition ended: the notice is taken away.
    pub clear: bool,
    pub route: NoticeRoute,
}

impl DiskNotice {
    /// The line a hosted runner's jobs log and the run's summary carry.
    pub fn log_line(&self) -> String {
        self.text.clone()
    }
}

/// The register of every machine's disk.
pub struct DiskRegister {
    machines: BTreeMap<String, MachineDisk>,
    sources: Vec<Arc<dyn DiskSource>>,
    /// The machines whose items came or went and were not taken yet ([`DiskRegister::take_changed`]).
    changed: BTreeSet<String>,
    next_order: u64,
    /// Orders sent and not answered yet: order → machine and the ids it would evict.
    open: BTreeMap<u64, (String, Vec<String>)>,
    persist: Option<Box<dyn Fn(DiskOp) + Send + Sync>>,
    /// The writes [`DiskRegister::queued`] collects, until [`DiskRegister::take_rows`].
    queued: Arc<std::sync::Mutex<Vec<DiskOp>>>,
    /// Notices decided and not taken yet ([`DiskRegister::take_notices`]).
    notices: Vec<DiskNotice>,
    /// The policy of a machine of this total and profile, from the hub's settings (none: no policy is sent).
    policy: Option<PolicyFn>,
    /// The `reclaim` orders sent and not answered: the user's call waits for the runner's plan.
    reclaims: BTreeMap<u64, PendingReclaim>,
}

/// A `reclaim` order sent and not answered: its machine, whether it is a dry one, and where its plan goes.
type PendingReclaim = (
    String,
    bool,
    tokio::sync::oneshot::Sender<Vec<forseti::disk::plan::Evict>>,
);

/// The policy the hub resolves for MACHINE: its disk's total bytes and its profile in, the resolved policy out.
pub type PolicyFn =
    Arc<dyn Fn(&str, u64, forseti::MachineRole) -> forseti::disk::policy::DiskPolicy + Send + Sync>;

impl Default for DiskRegister {
    fn default() -> DiskRegister {
        DiskRegister::new()
    }
}

/// One `disk_items` row as a report writes it.
struct ItemRow {
    id: String,
    kind: String,
    owner: String,
    bytes: i64,
    last_used: i64,
    state: String,
    pinned_by: Option<String>,
}

impl DiskRegister {
    pub fn new() -> DiskRegister {
        DiskRegister {
            changed: BTreeSet::new(),
            machines: BTreeMap::new(),
            sources: Vec::new(),
            next_order: 1,
            open: BTreeMap::new(),
            persist: None,
            queued: Arc::default(),
            notices: Vec::new(),
            policy: None,
            reclaims: BTreeMap::new(),
        }
    }

    /// The policy source: each report that names another policy hash than the source's gets the source's policy.
    pub fn set_policy_source(&mut self, f: PolicyFn) {
        self.policy = Some(f);
    }

    /// The policy MACHINE is owed after its report REP: the source's policy for its disk, when the runner keeps another.
    pub fn policy_owed(
        &self,
        machine: &str,
        rep: &DiskReport,
    ) -> Option<forseti::disk::policy::DiskPolicy> {
        let f = self.policy.as_ref()?;
        let policy = f(
            machine,
            rep.total,
            rep.role.unwrap_or(forseti::MachineRole::Dedicated),
        );
        (policy.hash != rep.policy_hash).then_some(policy)
    }

    /// The user's `reclaim` on MACHINE (DRY_RUN: only the plan): the order's number, and the receiver of the runner's
    /// plan. Nothing is planned here.
    pub fn ask_reclaim(
        &mut self,
        machine: &str,
        dry_run: bool,
    ) -> (
        u64,
        tokio::sync::oneshot::Receiver<Vec<forseti::disk::plan::Evict>>,
    ) {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let n = self.next_order;
        self.next_order += 1;
        self.reclaims.insert(n, (machine.to_string(), dry_run, tx));
        (n, rx)
    }

    /// What `runner disk why ID` says of item ID on MACHINE at NOW: its size and owner, its state with the reason the
    /// runner gave, for a planned item the step, the rule and the setting behind it, and what the resolver changed for
    /// its kind (a clamped child value).
    pub fn why(&self, machine: &str, id: &str, now: u64) -> villa::Result<Vec<String>> {
        use forseti::disk::state::ItemState as S;
        let m = self
            .machines
            .get(machine)
            .ok_or_else(|| villa::Error::not_found(format!("no disk report from {machine}")))?;
        let item = m
            .items
            .get(id)
            .ok_or_else(|| villa::Error::not_found(format!("{id} is not on {machine}'s disk")))?;
        let mut lines = vec![format!(
            "{id}: a {} of {}, {} bytes, last used {} s ago",
            item.kind.name(),
            item.owner,
            item.bytes,
            now.saturating_sub(item.last_used)
        )];
        let rep = m.report.as_ref();
        let state = rep.and_then(|r| r.states.get(id));
        let mut rule = None;
        match state {
            Some(s) => {
                lines.push(format!("state: {}: {}", s.name(), s.reason()));
                if let S::Doomed { evict } | S::Trashed { evict, .. } | S::Gone { evict, .. } = s {
                    lines.push(format!("planned at step {}: {}", evict.step, evict.rule));
                    rule = Some(evict.rule.clone());
                }
            }
            None => lines.push("state: the runner has not said".to_string()),
        }
        if let Some(refused) = m.refused.get(id) {
            lines.push(format!("refused: {refused}"));
        }
        if let (Some(f), Some(r)) = (&self.policy, rep) {
            let policy = f(
                machine,
                r.total,
                r.role.unwrap_or(forseti::MachineRole::Dedicated),
            );
            let kind_key = format!("disk.kinds.{}.", item.kind.name());
            let class_key = format!(
                "disk.kinds.{}.",
                forseti::disk::policy::class_of(item.kind).name()
            );
            for n in &policy.notices {
                let about = n.key.starts_with(&kind_key)
                    || n.key.starts_with(&class_key)
                    || n.key == "disk.share"
                    || rule.as_deref() == Some(n.key.as_str());
                if about {
                    lines.push(format!("setting {}: {}", n.key, n.text));
                }
            }
        }
        Ok(lines)
    }

    /// The runner's plan PLAN of the `reclaim` ORDER reaches the call that waits for it. A real order (not a dry one)
    /// stays open, naming the items it removes, until the runner's `evicted` answers it.
    pub fn reclaimed(&mut self, order: u64, plan: Vec<forseti::disk::plan::Evict>) {
        let Some((machine, dry_run, tx)) = self.reclaims.remove(&order) else {
            return;
        };
        if !dry_run && !plan.is_empty() {
            self.open.insert(
                order,
                (machine, plan.iter().map(|e| e.id.clone()).collect()),
            );
        }
        drop(tx.send(plan));
    }

    /// The register collecting its writes, for its owner to run on the job store's connection ([`DiskRegister::take_rows`]).
    pub fn queued(mut self) -> DiskRegister {
        let to = self.queued.clone();
        self.persist = Some(Box::new(move |op| saman::lock(&to).push(op)));
        self
    }

    /// The writes decided since the last call, in order: the owner runs them in a transaction each.
    pub fn take_rows(&self) -> Vec<DiskOp> {
        std::mem::take(&mut *saman::lock(&self.queued))
    }

    /// FROM's hub-side producers become this register's (a rebuilt state keeps what the hub's start gave it).
    pub fn carry_sources(&mut self, from: &mut DiskRegister) {
        self.sources = std::mem::take(&mut from.sources);
    }

    /// How many hub-side producers feed the register ([`DiskRegister::add_source`]).
    pub fn source_count(&self) -> usize {
        self.sources.len()
    }

    /// The notices decided since the last call (the queue hands them to the user's connections, or to the job logs).
    pub fn take_notices(&mut self) -> Vec<DiskNotice> {
        std::mem::take(&mut self.notices)
    }

    /// MACHINE's merged or retired worktrees' item ids, as the queue knows them (never an integration worktree's:
    /// [`forseti::disk::merged_ids`]); they go in the next pins.
    pub fn set_merged(&mut self, machine: &str, ids: BTreeSet<String>) {
        self.machines.entry(machine.to_string()).or_default().merged = ids;
    }

    /// The register writing its rows through PERSIST (a test's own connection; the queue uses [`DiskRegister::queued`]).
    pub fn with_persist(
        mut self,
        persist: impl Fn(DiskOp) + Send + Sync + 'static,
    ) -> DiskRegister {
        self.persist = Some(Box::new(persist));
        self
    }

    fn write(&self, op: DiskOp) {
        if let Some(p) = &self.persist {
            p(op);
        }
    }

    /// A hub-side producer's items join the register (one line per source at the hub's start).
    pub fn add_source(&mut self, s: Arc<dyn DiskSource>) {
        self.sources.push(s);
    }

    /// The eviction orders sent and not answered yet, as `(order, item)` pairs: `order:N` and each item the order
    /// would remove (the resource graph's `evicts` edges, Task 39).
    pub fn open_orders(&self) -> Vec<(String, String)> {
        self.open
            .iter()
            .flat_map(|(n, (_, ids))| ids.iter().map(move |id| (format!("order:{n}"), id.clone())))
            .collect()
    }

    /// MACHINE as the register knows it.
    pub fn machine(&self, machine: &str) -> Option<&MachineDisk> {
        self.machines.get(machine)
    }

    /// The ids MACHINE had in its last report that report F no longer lists: what its own guard removed since.
    pub fn vanished(&self, machine: &str, f: &DiskReport) -> Vec<String> {
        self.machines.get(machine).map_or_else(Vec::new, |m| {
            m.items
                .keys()
                .filter(|id| !f.items.iter().any(|i| &i.id == *id))
                .cloned()
                .collect()
        })
    }

    /// MACHINE's report F at NOW: its items replace the machine's whole (a row the runner no longer lists is gone: the
    /// register keeps no delta, so no row can outlive the runner's own list), and the set reaches `disk_items` ([`ItemRow`] each).
    pub fn report(&mut self, machine: &str, f: &DiskReport, now: u64) {
        let m = self.machines.entry(machine.to_string()).or_default();
        // a report older than the last one kept came late: it never overwrites the newer view (round 0: no number)
        if f.round != 0 && m.report.as_ref().is_some_and(|last| f.round < last.round) {
            return;
        }
        let old = std::mem::take(&mut m.items);
        for i in &f.items {
            let mut i = i.clone();
            i.machine = machine.to_string();
            // the runner says it changed: it may be removable now. The same item sent again (its size apart: a tree
            // that can't be removed shrinks as far as it can) is no change, so it is not ordered again
            if old.get(&i.id).is_none_or(|old| {
                old.kind != i.kind || old.last_used != i.last_used || old.owner != i.owner
            }) {
                m.refused.remove(&i.id);
            }
            m.items.insert(i.id.clone(), i);
        }
        let kept: BTreeSet<&String> = m.items.keys().collect();
        let dropped: Vec<String> = m
            .refused
            .keys()
            .filter(|id| !kept.contains(id))
            .cloned()
            .collect();
        for id in dropped {
            m.refused.remove(&id);
        }
        if !old.keys().eq(m.items.keys()) {
            self.changed.insert(machine.to_string());
        }
        m.report = Some(f.clone());
        m.at = now;
        // btrfs: the reclaim counters' stillness, and the balance notice (at most one a day, one "cleared")
        let btrfs =
            f.fs.iter()
                .find_map(|r| r.btrfs.as_ref().map(|b| (r.mount.clone(), b.clone())));
        m.reclaim_still_s = None;
        let mut history = None;
        if let Some((mount, b)) = btrfs {
            let still = m.notices.still_s(&b, now);
            m.reclaim_still_s = b.reclaim_count.map(|_| still);
            let note = forseti::disk::btrfs_notice(&b, &mount, still);
            let route = if f.hosted {
                NoticeRoute::JobLog
            } else {
                NoticeRoute::User
            };
            match m.notices.step(now, note.is_some()) {
                NoticeStep::Send => {
                    if let Some(n) = note {
                        self.notices.push(DiskNotice {
                            machine: machine.to_string(),
                            text: n.text,
                            command: n.command,
                            clear: false,
                            route,
                        });
                    }
                }
                NoticeStep::Cleared => self.notices.push(DiskNotice {
                    machine: machine.to_string(),
                    text: format!("btrfs on {mount}: unallocated space is back to normal"),
                    command: None,
                    clear: true,
                    route,
                }),
                NoticeStep::None => {}
            }
            history = Some(b);
        }
        let policy = policy_of(self.policy.as_ref(), machine, f.total, f.role);
        let m = self.machines.entry(machine.to_string()).or_default();
        let rows: Vec<ItemRow> = f
            .items
            .iter()
            .map(|i| {
                let state = state_of(i, now, &m.pins.active, &m.pins.pinned, &policy);
                let pinned_by = m
                    .user_pins
                    .contains(&i.id)
                    .then(|| "user".to_string())
                    .or_else(|| m.pins.pinned.contains(&i.id).then(|| "queue".to_string()));
                ItemRow {
                    id: i.id.clone(),
                    kind: i.kind.name().to_string(),
                    owner: i.owner.clone(),
                    bytes: i.bytes as i64,
                    last_used: i.last_used as i64,
                    state: state_word(state).to_string(),
                    pinned_by,
                }
            })
            .collect();
        let machine = machine.to_string();
        if let Some(b) = history {
            let m2 = machine.clone();
            self.write(Box::new(move |c| {
                c.execute(
                    "insert or replace into disk_fs(machine, at, unallocated, data_used, data_total, meta_used, \
                     meta_total, reclaim_count, reclaim_bytes, dynamic_reclaim) \
                     values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                    (
                        &m2,
                        now as i64,
                        b.unallocated as i64,
                        b.data_used as i64,
                        b.data_total as i64,
                        b.meta_used as i64,
                        b.meta_total as i64,
                        b.reclaim_count.map(|n| n as i64),
                        b.reclaim_bytes.map(|n| n as i64),
                        b.dynamic_reclaim.map(i64::from),
                    ),
                )?;
                // thirty days of history is the trend a user reads
                c.execute(
                    "delete from disk_fs where machine = ?1 and at < ?2",
                    (&m2, now.saturating_sub(FS_HISTORY_S) as i64),
                )?;
                Ok(())
            }));
        }
        self.write(Box::new(move |c| {
            // the report is the whole set: the machine's rows are replaced, so none of an older report stays
            c.execute("delete from disk_items where machine = ?1", (&machine,))?;
            for r in rows {
                c.execute(
                    "insert or replace into disk_items(machine, id, kind, owner, bytes, last_used, state, pinned_by) \
                     values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    (
                        &machine,
                        r.id,
                        r.kind,
                        r.owner,
                        r.bytes,
                        r.last_used,
                        r.state,
                        r.pinned_by,
                    ),
                )?;
            }
            Ok(())
        }));
    }

    /// The pins for MACHINE: active what RUNNING jobs there use, pinned what NEEDED (queued jobs) name and the
    /// user's pins, with COSTS (the measured cost of each artifact copy there, from the artifact table). They are kept
    /// as the machine's last pins (what `reclaim` is planned with).
    pub fn pins_for(
        &mut self,
        machine: &str,
        needed: &BTreeSet<String>,
        running: &BTreeSet<String>,
        costs: BTreeMap<String, u64>,
    ) -> Pins {
        let m = self.machines.entry(machine.to_string()).or_default();
        // storage that may vanish keeps nothing for later: only what runs is kept, while it runs
        let ephemeral = m.report.as_ref().is_some_and(|r| r.ephemeral);
        let pins = Pins {
            active: running.clone(),
            pinned: if ephemeral {
                BTreeSet::new()
            } else {
                needed.union(&m.user_pins).cloned().collect()
            },
            user: if ephemeral {
                BTreeSet::new()
            } else {
                m.user_pins.clone()
            },
            learned_at: None,
            merged: m.merged.clone(),
            costs,
        };
        m.pins = pins.clone();
        pins
    }

    /// MACHINE's answer DONE: every eviction, carried out or refused, recorded with its reason in `disk_evictions`;
    /// the items removed leave the register.
    pub fn evicted(&mut self, machine: &str, order: Option<u64>, done: &[Evicted]) {
        if let Some(n) = order {
            self.open.remove(&n);
        }
        let m = self.machines.entry(machine.to_string()).or_default();
        let mut rows = Vec::new();
        for e in done {
            let owner = m
                .items
                .get(&e.id)
                .map(|i| i.owner.clone())
                .unwrap_or_default();
            match &e.refused {
                None => {
                    if m.items.remove(&e.id).is_some() {
                        self.changed.insert(machine.to_string());
                    }
                    m.refused.remove(&e.id);
                }
                // the same refusal again is no new fact: the log holds the first
                Some(why) => {
                    if m.refused.insert(e.id.clone(), why.clone()).as_ref() == Some(why) {
                        continue;
                    }
                }
            }
            rows.push((
                e.id.clone(),
                e.kind.name().to_string(),
                owner,
                e.bytes as i64,
                e.why.text(),
                e.at as i64,
                e.refused.clone(),
                e.freed.map(|n| n as i64),
            ));
        }
        let machine = machine.to_string();
        self.write(Box::new(move |c| {
            for (id, kind, owner, bytes, why, at, refused, freed) in rows {
                c.execute(
                    "insert into disk_evictions(machine, id, kind, owner, bytes, why, at, refused, freed) \
                     values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    (&machine, &id, kind, owner, bytes, why, at, refused.clone(), freed),
                )?;
                if refused.is_none() {
                    c.execute(
                        "delete from disk_items where machine = ?1 and id = ?2",
                        (&machine, &id),
                    )?;
                }
            }
            Ok(())
        }));
    }

    /// The user pins item ID on MACHINE (ON) or lets it go: `NotFound` for an item the register doesn't hold there,
    /// `Refused` for one of a source's (the source keeps its own) or an unknown folder.
    pub fn user_pin(&mut self, machine: &str, id: &str, on: bool) -> villa::Result<()> {
        let m = self
            .machines
            .get_mut(machine)
            .ok_or_else(|| villa::Error::not_found(format!("no disk report from {machine}")))?;
        let item = m
            .items
            .get(id)
            .ok_or_else(|| villa::Error::not_found(format!("{id} is not on {machine}'s disk")))?;
        if matches!(
            item.kind,
            ItemKind::Unknown
                | ItemKind::StreamWorktree
                | ItemKind::StreamLog
                | ItemKind::RecordsBackup
                | ItemKind::StoreBackup
                | ItemKind::Recording
        ) {
            return Err(villa::Error::refused(format!(
                "{id} is a {}: not the user's to pin",
                item.kind.name()
            )));
        }
        if on {
            m.user_pins.insert(id.to_string());
            m.pins.pinned.insert(id.to_string());
        } else {
            m.user_pins.remove(id);
            m.pins.pinned.remove(id);
        }
        Ok(())
    }

    /// The policy of the hub's own machine for a disk of TOTAL bytes: the hub's source of policies when it has one (the
    /// settings, `disk.machine.hub` too), else the built-in values of the hub ([`forseti::disk::policy::hub_defaults`]);
    /// QUOTA_GB (the owner's cap) lowers `total` either way.
    pub fn hub_policy(
        &self,
        total: u64,
        quota_gb: Option<u64>,
    ) -> forseti::disk::policy::DiskPolicy {
        hub_policy_of(self.policy.as_ref(), total, quota_gb)
    }

    /// The hub's own sources at NOW under POLICY (the hub machine's, [`DiskRegister::hub_policy`]), with DF the hub's
    /// disk and ACTIVE the ids of what runs (a job folder of a live job): their items planned (below the floor, over the
    /// quota, past their age), each asked `live` again before it goes and removed only through its source. Every
    /// outcome is recorded as an eviction on [`HUB_MACHINE`]; the items, as the machine's items. The queue runs the
    /// same pass in two halves, off its owner ([`SourcesPass`], audit M1).
    pub fn run_sources(
        &mut self,
        b: &saman::Blocking,
        df: Df,
        policy: &forseti::disk::policy::DiskPolicy,
        active: &BTreeSet<String>,
        now: u64,
    ) -> Vec<Evicted> {
        let ran = self.sources_pass().run_with(b, df, policy, active, now);
        let done = ran.done.clone();
        self.sources_done(ran);
        done
    }

    /// The hub's own sources as a pass that runs on another thread (the queue's file thread): the sources and the
    /// policy reader, no state of the register.
    pub fn sources_pass(&self) -> SourcesPass {
        SourcesPass {
            sources: self.sources.clone(),
            policy: self.policy.clone(),
        }
    }

    /// What a [`SourcesPass`] did, into the register: the hub machine's items and disk as its report, and each eviction.
    pub fn sources_done(&mut self, ran: SourcesRan) {
        self.report_hub(&ran.owned, ran.df, ran.now, !ran.unknown.is_empty());
        if let Some(hub) = self.machines.get_mut(HUB_MACHINE) {
            hub.unknown = ran.unknown;
        }
        if !ran.done.is_empty() {
            self.evicted(HUB_MACHINE, None, &ran.done);
        }
    }
}

/// The policy of the hub's own machine for a disk of TOTAL bytes: POLICY (the hub's source of policies, the settings)
/// when there is one, else the built-in values of the hub; QUOTA_GB lowers `total` either way.
/// The policy MACHINE's items are judged by: the hub's source of policies when it has one, else the built-in one for
/// its disk's TOTAL bytes. ROLE is what the machine reported (none: the hub is shared, any other machine dedicated).
fn policy_of(
    src: Option<&PolicyFn>,
    machine: &str,
    total: u64,
    role: Option<forseti::MachineRole>,
) -> forseti::disk::policy::DiskPolicy {
    let role = role.unwrap_or(if machine == HUB_MACHINE {
        forseti::MachineRole::Shared
    } else {
        forseti::MachineRole::Dedicated
    });
    match src {
        Some(f) => f(machine, total, role),
        None => forseti::disk::policy::builtin(total, role),
    }
}

fn hub_policy_of(
    policy: Option<&PolicyFn>,
    total: u64,
    quota_gb: Option<u64>,
) -> forseti::disk::policy::DiskPolicy {
    let mut policy = match policy {
        Some(f) => f(HUB_MACHINE, total, forseti::MachineRole::Shared),
        None => {
            forseti::disk::policy::resolve(
                total,
                forseti::MachineRole::Shared,
                &forseti::disk::policy::hub_defaults(),
                Default::default(),
            )
            .0
        }
    };
    if let Some(q) = quota_gb {
        policy.quota = Some(q.saturating_mul(guard::GB));
        policy.seal();
    }
    policy
}

/// The hub's own sources' pass, for another thread (audit M1: the queue's owner does no file work): it lists, plans and
/// removes; [`DiskRegister::sources_done`] takes what it did.
pub struct SourcesPass {
    sources: Vec<Arc<dyn DiskSource>>,
    policy: Option<PolicyFn>,
}

/// What a [`SourcesPass`] did: the disk it read, every item of every source (with its source's index) and each eviction.
pub struct SourcesRan {
    pub df: Df,
    pub owned: Vec<(DiskItem, usize)>,
    pub done: Vec<Evicted>,
    /// The sources whose items are not known.
    pub unknown: Vec<String>,
    pub now: u64,
}

impl SourcesPass {
    /// The pass at NOW over the file system of ROOT (the hub's folder), with ACTIVE the ids of what runs. None: the file
    /// system could not be read.
    pub fn run(
        &self,
        b: &saman::Blocking,
        root: &std::path::Path,
        active: &BTreeSet<String>,
        now: u64,
    ) -> Option<SourcesRan> {
        let df = guard::df(b, root).ok()?;
        let policy = hub_policy_of(self.policy.as_ref(), df.total, None);
        Some(self.run_with(b, df, &policy, active, now))
    }

    /// The pass at NOW with DF the hub's disk and POLICY the hub machine's.
    fn run_with(
        &self,
        b: &saman::Blocking,
        df: Df,
        policy: &forseti::disk::policy::DiskPolicy,
        active: &BTreeSet<String>,
        now: u64,
    ) -> SourcesRan {
        let mut owned: Vec<(DiskItem, usize)> = Vec::new();
        let mut pins = forseti::disk::plan::PlanPins {
            active: active.clone(),
            ..Default::default()
        };
        let mut unknown = Vec::new();
        for (n, s) in self.sources.iter().enumerate() {
            match s.items(b, now) {
                Ok(items) => owned.extend(items.into_iter().map(|i| (i, n))),
                Err(e) => {
                    tracing::warn!("runners: the disk source {}: {e}", s.name());
                    unknown.push(s.name().to_string());
                }
            }
            pins.active.extend(s.active(b));
        }
        // every item of every source is the hub machine's: listed and sized, whoever removes it (the register takes
        // them in `sources_done`)
        // the engine's plan over the items that go through their source (the others only report)
        let entries: Vec<forseti::disk::value::Entry> = owned
            .iter()
            .filter(|(_, n)| !self.sources[*n].reports_only())
            .map(|(i, _)| forseti::disk::value::Entry {
                item: i.clone(),
                cost_s: None,
                uses: 1.0,
                decayed_at: i.last_used,
            })
            .collect();
        // the sources' pass runs on the hub's own timer, beside no job of its own: an idle pass, so `max-age` and `keep`
        // (steps 4 to 6) hold too (a recording goes after 30 days unused)
        let pass = forseti::disk::plan::Pass {
            df,
            trash_pending: 0,
            idle: true,
            now,
        };
        let plan = forseti::disk::plan::plan(&pass, &entries, &pins, policy);
        let mut done = Vec::new();
        for e in plan {
            let Some((item, n)) = owned.iter().find(|(i, _)| i.id == e.id) else {
                continue;
            };
            let s = &self.sources[*n];
            let (bytes, refused) = if s.live(b, &e.id) {
                (item.bytes, Some(format!("{} keeps it", s.name())))
            } else {
                match s.remove(b, &e.id) {
                    Ok(freed) => (freed, None),
                    Err(err) => (item.bytes, Some(err.to_string())),
                }
            };
            done.push(Evicted {
                id: e.id.clone(),
                kind: item.kind,
                bytes,
                why: guard::wire_why(&e.why),
                at: now,
                refused,
                freed: None,
            });
        }
        SourcesRan {
            df,
            owned,
            done,
            unknown,
            now,
        }
    }
}

impl DiskRegister {
    /// The hub's own items ITEMS and its disk DF as the hub machine's report at NOW (round 0: the hub is the one
    /// writer of it, a report is never dropped as late).
    fn report_hub(&mut self, items: &[(DiskItem, usize)], df: Df, now: u64, unknown: bool) {
        // a hub with nothing of its own to list, and nothing unknown, is not a machine of the register
        if items.is_empty() && !unknown && !self.machines.contains_key(HUB_MACHINE) {
            return;
        }
        let own: Vec<DiskItem> = items.iter().map(|(i, _)| i.clone()).collect();
        let report = DiskReport {
            free: df.avail,
            total: df.total,
            ours: forseti::disk::freed::ours(&own),
            items: own,
            ..Default::default()
        };
        self.report(HUB_MACHINE, &report, now);
    }

    /// The machines whose items came or went since the last call.
    pub fn take_changed(&mut self) -> BTreeSet<String> {
        std::mem::take(&mut self.changed)
    }

    /// [`DiskRegister::take_changed`] says MACHINE at its next call.
    pub fn mark_changed(&mut self, machine: &str) {
        self.changed.insert(machine.to_string());
    }

    /// The ids of MACHINE's items, sorted.
    pub fn item_ids(&self, machine: &str) -> Vec<String> {
        self.machines
            .get(machine)
            .map_or_else(Vec::new, |m| m.items.keys().cloned().collect())
    }

    /// MACHINE's disk (every machine with none named) as `runners/disk` shows it, at NOW.
    pub fn view(&self, machine: Option<&str>, now: u64) -> Vec<DiskView> {
        self.machines
            .iter()
            .filter(|(name, _)| machine.is_none_or(|m| m == name.as_str()))
            .filter_map(|(name, m)| {
                let rep = m.report.as_ref()?;
                let policy = policy_of(self.policy.as_ref(), name, rep.total, rep.role);
                let items: Vec<DiskItem> = m.items.values().cloned().collect();
                Some(DiskView {
                    unknown: m.unknown.clone(),
                    stuck: rep.stuck.clone(),
                    machine: name.clone(),
                    free: rep.free,
                    total: rep.total,
                    ours: rep.ours,
                    counted: rep.counted,
                    quota: rep.quota,
                    btrfs_unallocated: rep.btrfs_unallocated,
                    quota_short: rep.quota_short.clone(),
                    fs: rep.fs.clone(),
                    ephemeral: rep.ephemeral,
                    reclaim_still_s: m.reclaim_still_s,
                    classes: classes(&items, now, &m.pins, &policy),
                    measuring: items
                        .iter()
                        .filter(|i| !forseti::disk::freed::all_read([*i]))
                        .count() as u32,
                    items: items
                        .into_iter()
                        .map(|i| {
                            let s = state_of(&i, now, &m.pins.active, &m.pins.pinned, &policy);
                            (i, s)
                        })
                        .collect(),
                    refused: m.refused.clone(),
                    policy: self.policy.as_ref().map(|_| policy.clone()),
                    values: rep.values.clone(),
                    reasons: rep
                        .states
                        .iter()
                        .map(|(id, s)| (id.clone(), s.reason()))
                        .collect(),
                })
            })
            .collect()
    }
}

/// The line of a machine whose disk ROOM is under its stop floor, for `runner list` and `jobs`: the numbers, the largest
/// items of VIEW (its last report) and whether one of its items may go. None: the disk is over its floor.
pub fn low_line(room: forseti::attempt::DiskRoom, view: Option<&DiskView>) -> Option<String> {
    if room.free_mib >= room.stop_mib {
        return None;
    }
    let gb = |mib: u64| mib as f64 / 1024.0;
    let mut line = format!(
        "low disk: {:.1} GB free, under its stop floor of {:.1} GB: new builds wait",
        gb(room.free_mib),
        gb(room.stop_mib)
    );
    let mut items: Vec<&(DiskItem, ItemState)> =
        view.map_or_else(Vec::new, |v| v.items.iter().collect());
    items.sort_by_key(|(i, _)| std::cmp::Reverse(i.bytes));
    let largest: Vec<String> = items
        .iter()
        // a size that is not read yet is too low
        .filter(|(i, _)| i.sizing.settled())
        .take(3)
        .map(|(i, _)| format!("{} {:.1} GB", i.id, gb(i.bytes >> 20)))
        .collect();
    if !largest.is_empty() {
        line.push_str(&format!("; the largest there: {}", largest.join(", ")));
    }
    // the runner's floor pass takes what no job uses, of any age
    let may_go = |s: &ItemState| matches!(s, ItemState::Idle | ItemState::Evictable);
    if view.is_some() && !items.iter().any(|(_, s)| may_go(s)) {
        line.push_str("; nothing there may go now");
    }
    Some(line)
}

/// The lines of the parts of build results under a machine in `jobs --once` (Task 33's view): one per output item
/// of VIEW, its id, size and how long it has been idle at NOW.
pub fn pool_lines(view: &DiskView, now: u64) -> Vec<String> {
    view.items
        .iter()
        .filter(|(i, _)| i.kind == ItemKind::Output)
        .map(|(i, _)| {
            let idle = now.saturating_sub(i.last_used);
            let idle = match idle {
                s if s >= 24 * 3600 => format!("{}d", s / (24 * 3600)),
                s if s >= 3600 => format!("{}h", s / 3600),
                s => format!("{}m", s / 60),
            };
            let size = match i.sizing.settled() {
                true => format!("{} MiB", i.bytes >> 20),
                false => "is measured".into(),
            };
            format!("output {}: {size}, idle {idle}", i.id)
        })
        .collect()
}

#[cfg(test)]
mod source_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use forseti::JobTrust;
    use forseti::disk::Why;
    use std::sync::Mutex;

    const NOW: u64 = 10_000_000;
    const DAY: u64 = 24 * 3600;
    const GB: u64 = guard::GB;

    fn item(id: &str, kind: ItemKind, age: u64) -> DiskItem {
        DiskItem {
            id: id.into(),
            kind,
            owner: "p".into(),
            machine: String::new(),
            bytes: GB,
            last_used: NOW - age,
            created: NOW - age,
            name: None,
            budget_bytes: None,
            shared: 0,
            family: None,
            sizing: Default::default(),
            trust: JobTrust::Private,
        }
    }

    fn report(free_gb: u64, items: Vec<DiskItem>) -> DiskReport {
        DiskReport {
            free: free_gb * GB,
            total: 1000 * GB,
            ours: items.iter().map(|i| i.bytes).sum(),
            quota: None,
            btrfs_unallocated: None,
            classes: vec![],
            items,
            fs: vec![],
            ephemeral: false,
            hosted: false,
            ..Default::default()
        }
    }

    /// [D] pure: a disk under its stop floor is never silent: the numbers, the largest items first, and that none may go
    #[test]
    fn a_disk_under_its_floor_names_its_largest_items() {
        let room = |free_gib: u64| forseti::attempt::DiskRoom {
            free_mib: free_gib * 1024,
            stop_mib: 20 * 1024,
        };
        assert_eq!(low_line(room(20), None), None);
        let sized = |id: &str, gib: u64| DiskItem {
            bytes: gib << 30,
            ..item(id, ItemKind::Output, 0)
        };
        let items = vec![sized("a", 1), sized("b", 9), sized("c", 5), sized("d", 7)];
        let mut reg = DiskRegister::new();
        reg.report("r1", &report(15, items), NOW);
        let mut view = reg.view(Some("r1"), NOW).remove(0);
        for (_, s) in &mut view.items {
            *s = ItemState::Active;
        }
        let line = low_line(room(15), Some(&view)).unwrap();
        assert!(
            line.contains("15.0 GB free, under its stop floor of 20.0 GB"),
            "{line}"
        );
        assert!(
            line.contains("the largest there: b 9.0 GB, d 7.0 GB, c 5.0 GB;"),
            "{line}"
        );
        assert!(line.ends_with("nothing there may go now"), "{line}");
    }

    /// [D] pure (review of the flat folder, 2026-12-28) A size that the runner did not read yet is no number in any view: it is
    /// too low. The view counts what is not read, and it carries what the runner says of results that are stuck.
    #[test]
    fn a_size_that_is_not_read_is_no_number_in_a_view() {
        let mut late = item("late", ItemKind::Output, 0);
        late.sizing = forseti::disk::Sizing::Measuring;
        let mut strange = item("strange", ItemKind::Unknown, 0);
        strange.sizing = forseti::disk::Sizing::Measuring;
        let read = item("read", ItemKind::Output, 0);
        let mut reg = DiskRegister::new();
        let rep = DiskReport {
            stuck: vec!["b2/target: why".into()],
            ..report(15, vec![late, read, strange])
        };
        reg.report("r1", &rep, NOW);
        let view = reg.view(Some("r1"), NOW).remove(0);
        assert_eq!(view.measuring, 1, "an unknown folder does not count");
        assert_eq!(view.stuck, ["b2/target: why"]);
        let room = forseti::attempt::DiskRoom {
            free_mib: 15 * 1024,
            stop_mib: 20 * 1024,
        };
        let line = low_line(room, Some(&view)).unwrap();
        assert!(line.contains("the largest there: read 0.9 GB"), "{line}");
        assert!(!line.contains("late"), "{line}");
        let lines = pool_lines(&view, NOW);
        assert_eq!(
            lines,
            [
                "output late: is measured, idle 0m",
                "output read: 953 MiB, idle 0m"
            ]
        );
    }

    /// [D] pure (spec §6.2): a report with an older `round` than the last one kept is dropped, whole: a late report
    /// never overwrites the newer view
    #[test]
    fn an_older_round_is_dropped() {
        let mut reg = DiskRegister::new();
        let newer = DiskReport {
            round: 5,
            ..report(500, vec![item("build:new", ItemKind::BuildDir, 0)])
        };
        let older = DiskReport {
            round: 4,
            ..report(100, vec![item("build:old", ItemKind::BuildDir, 0)])
        };
        reg.report("r1", &newer, NOW);
        reg.report("r1", &older, NOW + 1);
        let m = reg.machine("r1").unwrap();
        assert_eq!(m.report.as_ref().map(|r| r.round), Some(5));
        assert_eq!(m.report.as_ref().map(|r| r.free), Some(500 * GB));
        assert!(m.items.contains_key("build:new") && !m.items.contains_key("build:old"));
        // the same round again is the runner's repeat: taken
        let again = DiskReport {
            round: 5,
            ..report(450, vec![])
        };
        reg.report("r1", &again, NOW + 2);
        assert_eq!(
            reg.machine("r1").unwrap().report.as_ref().map(|r| r.free),
            Some(450 * GB)
        );
    }

    /// One removal of the runner's plan: ID, ordered.
    fn ordered(id: &str) -> forseti::disk::plan::Evict {
        forseti::disk::plan::Evict {
            id: id.into(),
            step: 0,
            why: forseti::disk::plan::Why::Ordered("reclaim".into()),
            score: None,
            rule: "reclaim".into(),
        }
    }

    /// A report of MACHINE's item ID of KIND with its STATE, the runner's own words.
    fn with_state(id: &str, kind: ItemKind, state: forseti::disk::state::ItemState) -> DiskReport {
        DiskReport {
            states: [(id.to_string(), state)].into(),
            role: Some(forseti::MachineRole::Dedicated),
            ..report(500, vec![item(id, kind, 20 * DAY)])
        }
    }

    /// [D] pure (spec §5.5): `runner disk why ID` names the state with its reason, and for a planned item the step, the
    /// rule and the setting behind the rule.
    #[test]
    fn runner_disk_why_names_the_rule_and_its_setting() {
        let mut reg = DiskRegister::new();
        let evict = forseti::disk::plan::Evict {
            id: "cache:a".into(),
            step: 6,
            why: forseti::disk::plan::Why::Age,
            score: None,
            rule: "disk.kinds.cache.max-age".into(),
        };
        let doomed = forseti::disk::state::ItemState::Doomed { evict };
        reg.report("r1", &with_state("cache:a", ItemKind::Cache, doomed), NOW);
        let lines = reg.why("r1", "cache:a", NOW).unwrap();
        let text = lines.join("\n");
        assert!(text.contains("cache:a"), "{text}");
        assert!(text.contains("planned: past max-age"), "{text}");
        assert!(text.contains("step 6"), "{text}");
        assert!(text.contains("disk.kinds.cache.max-age"), "{text}");
        // an item the register does not hold is refused, as is a machine it never heard
        assert!(reg.why("r1", "cache:zz", NOW).is_err());
        assert!(reg.why("nobody", "cache:a", NOW).is_err());
    }

    /// [D] pure (spec §5.5): the view of a machine carries the policy the hub resolves for its disk (the floors, the
    /// total, each kind's budget and style), each item's value as the runner reported it and the reason of its state.
    #[test]
    fn the_disk_view_carries_the_policy_the_values_and_the_reasons() {
        use forseti::disk::value::ItemValue;
        let mut reg = DiskRegister::new();
        reg.set_policy_source(Arc::new(
            |_machine: &str, total: u64, role: forseti::MachineRole| {
                forseti::disk::policy::resolve(total, role, &Default::default(), Default::default())
                    .0
            },
        ));
        let kept = forseti::disk::state::ItemState::Kept {
            why: forseti::disk::state::KeptWhy::InBudget,
        };
        let rep = DiskReport {
            values: [(
                "cache:a".to_string(),
                ItemValue {
                    per_gb: 12.5,
                    prior: false,
                    cost_s: Some(100.0),
                    uses: 2.0,
                },
            )]
            .into(),
            ..with_state("cache:a", ItemKind::Cache, kept)
        };
        reg.report("r1", &rep, NOW);
        let v = &reg.view(Some("r1"), NOW)[0];
        let policy = v.policy.as_ref().expect("the hub's policy for the disk");
        assert_eq!(policy.total, 500 * GB, "50 % of a 1000 GB dedicated disk");
        assert_eq!(v.values["cache:a"].per_gb, 12.5);
        assert_eq!(v.reasons["cache:a"], "in budget");
    }

    /// [D] pure (spec §5.4.1): a value of a project that the resolver clamped to the user's is shown with the item of
    /// that kind, in the resolver's own words (which name the setting and where it is set)
    #[test]
    fn a_clamped_child_value_is_shown() {
        use forseti::disk::policy::{DiskPolicy, Notice};
        let mut reg = DiskRegister::new();
        reg.set_policy_source(Arc::new(
            |_machine: &str, _total: u64, _role: forseti::MachineRole| {
                let mut p = DiskPolicy {
                    notices: vec![
                        Notice {
                            key: "disk.kinds.output.max-age".into(),
                            text: "p asked 30d; clamped to the user's 14d (settings.toml:12)"
                                .into(),
                        },
                        Notice {
                            key: "disk.kinds.image.max-age".into(),
                            text: "not about an output".into(),
                        },
                    ],
                    ..DiskPolicy::default()
                };
                p.seal();
                p
            },
        ));
        let kept = forseti::disk::state::ItemState::Kept {
            why: forseti::disk::state::KeptWhy::InBudget,
        };
        reg.report("r1", &with_state("output:x", ItemKind::Output, kept), NOW);
        let text = reg.why("r1", "output:x", NOW).unwrap().join("\n");
        assert!(text.contains("kept: in budget"), "{text}");
        assert!(
            text.contains("clamped to the user's 14d (settings.toml:12)"),
            "{text}"
        );
        assert!(!text.contains("not about an output"), "{text}");
    }

    /// A report of a btrfs on `/srv` with UNALLOCATED_GIB unallocated, 300 GiB of data chunks (100 used) and the reclaim
    /// counter at COUNT.
    fn btrfs_report(unallocated_gib: u64, count: u64, dynamic: bool) -> DiskReport {
        let gib = forseti::disk::GIB;
        DiskReport {
            fs: vec![FsReading {
                mount: "/srv".into(),
                fstype: "btrfs".into(),
                free: 500 * GB,
                total: 1000 * GB,
                adapter: true,
                btrfs: Some(forseti::disk::Btrfs {
                    uuid: "u-1".into(),
                    unallocated: unallocated_gib * gib,
                    data_total: 300 * gib,
                    data_used: 100 * gib,
                    meta_total: 10 * gib,
                    meta_used: 5 * gib,
                    reclaim_count: Some(count),
                    reclaim_bytes: Some(4096),
                    dynamic_reclaim: Some(dynamic),
                }),
                ..FsReading::default()
            }],
            ..report(500, vec![])
        }
    }

    /// A register whose writes run on a fresh `jobs.db` in DIR.
    fn on_db(
        b: &saman::Blocking,
        dir: &std::path::Path,
    ) -> (DiskRegister, Arc<Mutex<urdr::Connection>>) {
        let (store, _h) = crate::jobs_db::open(b, dir).unwrap();
        store.shutdown();
        let c = Arc::new(Mutex::new(
            urdr::open_fixture(&dir.join("jobs.db")).unwrap(),
        ));
        let to = c.clone();
        let reg = DiskRegister::new().with_persist(move |op| op(&saman::lock(&to)).unwrap());
        (reg, c)
    }

    fn count(c: &Mutex<urdr::Connection>, sql: &str) -> i64 {
        saman::lock(c).query_row(sql, [], |r| r.get(0)).unwrap()
    }

    // [D] a fresh runtime.db (Task 33): `jobs --once` lists each part of a result with its size and idle time,
    // and nothing else of the machine's items
    #[test]
    fn the_parts_of_results_are_listed_with_their_idle_time() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (mut reg, _c) = on_db(b, d.path());
            let mut out = item("part:a3f.1.target", ItemKind::Output, 3 * DAY);
            out.bytes = 5120 << 20;
            let build = item("build:x", ItemKind::BuildDir, 3600);
            let mut second = item("part:b7c.2.build", ItemKind::Output, 7200);
            second.bytes = 1024 << 20;
            reg.report("desk", &report(500, vec![out, build, second]), NOW);
            let view = reg.view(Some("desk"), NOW).remove(0);
            assert_eq!(
                pool_lines(&view, NOW),
                [
                    "output part:a3f.1.target: 5120 MiB, idle 3d",
                    "output part:b7c.2.build: 1024 MiB, idle 2h",
                ]
            );
        })
        .unwrap();
    }

    // [D] a fresh runtime.db (Task 39): an order not yet answered names the items it would evict, and ends with its answer
    #[test]
    fn an_open_order_names_the_items_it_evicts_until_it_is_answered() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (mut reg, _c) = on_db(b, d.path());
            let old = item("build:old", ItemKind::BuildDir, 3 * DAY);
            reg.report("desk", &report(500, vec![old]), NOW);
            assert!(reg.open_orders().is_empty());
            let (n, _rx) = reg.ask_reclaim("desk", false);
            assert!(reg.open_orders().is_empty(), "asked, not yet planned");
            reg.reclaimed(n, vec![ordered("build:old")]);
            assert_eq!(
                reg.open_orders(),
                vec![(format!("order:{n}"), "build:old".to_string())]
            );
            reg.evicted("desk", Some(n), &[]);
            assert!(reg.open_orders().is_empty(), "answered: nothing is open");
        })
        .unwrap();
    }

    // [D] an item the runner refused to remove: the view says why it stays, until the runner reports it changed
    #[test]
    fn a_refused_item_shows_why_it_stays_until_it_changes() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (mut reg, _c) = on_db(b, d.path());
            let old = item("jobs/a.1", ItemKind::JobFolder, 9 * DAY);
            reg.report("desk", &report(50, vec![old.clone()]), NOW);
            let refused = Evicted {
                id: "jobs/a.1".into(),
                kind: ItemKind::JobFolder,
                bytes: GB,
                why: Why::Floor,
                at: NOW,
                refused: Some("Permission denied (os error 13)".into()),
                freed: None,
            };
            reg.evicted("desk", None, &[refused]);
            let view = reg.view(Some("desk"), NOW);
            assert_eq!(
                view[0].refused.get("jobs/a.1").map(String::as_str),
                Some("Permission denied (os error 13)")
            );
            // the same item sent again, its size alone moving: still refused
            let mut again = old.clone();
            again.bytes += 1;
            reg.report("desk", &report(50, vec![again]), NOW);
            assert!(
                reg.view(Some("desk"), NOW)[0]
                    .refused
                    .contains_key("jobs/a.1")
            );
            // the runner reports the item used again: no longer refused
            let mut changed = old;
            changed.last_used += 1;
            reg.report("desk", &report(50, vec![changed]), NOW);
            assert!(reg.view(Some("desk"), NOW)[0].refused.is_empty());
        })
        .unwrap();
    }

    // [D] a fresh runtime.db: a runner that reports the same refused job folder again and again (its size alone moving, as a
    // tree it cannot remove shrinks as far as it can) and refuses it at each of its own passes costs no new row: after
    // 1,000 rounds, one `disk_evictions` row, where it was one per round
    #[test]
    fn a_refused_item_sent_again_unchanged_costs_one_row() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (mut reg, c) = on_db(b, d.path());
            let old = item("jobs/a.1", ItemKind::JobFolder, 9 * DAY);
            reg.report("desk", &report(500, vec![old.clone()]), NOW);
            for round in 0..1_000u64 {
                let mut again = old.clone();
                again.bytes += round;
                reg.report("desk", &report(50, vec![again]), NOW);
                let done = [Evicted {
                    id: "jobs/a.1".into(),
                    kind: ItemKind::JobFolder,
                    bytes: GB,
                    why: Why::Floor,
                    at: NOW,
                    refused: Some("Permission denied (os error 13)".into()),
                    freed: None,
                }];
                reg.evicted("desk", None, &done);
            }
            assert_eq!(count(&c, "select count(*) from disk_evictions"), 1);
            // the same refusal again (an old order's late answer) is no new row either
            let again = Evicted {
                id: "jobs/a.1".into(),
                kind: ItemKind::JobFolder,
                bytes: GB,
                why: Why::Floor,
                at: NOW,
                refused: Some("Permission denied (os error 13)".into()),
                freed: None,
            };
            reg.evicted("desk", None, &[again]);
            assert_eq!(count(&c, "select count(*) from disk_evictions"), 1);
        })
        .unwrap();
    }

    // [D] a fresh runtime.db (placement spec §7.1: the runner plans, the hub keeps the view): a report's items
    // replace the register's and `disk_items`: what it no longer lists is gone from both
    #[test]
    fn a_report_updates_the_register() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (mut reg, c) = on_db(b, d.path());
            let items = vec![
                item("build:old", ItemKind::BuildDir, 3 * DAY),
                item("build:young", ItemKind::BuildDir, 3600),
                item("jobs/a.1", ItemKind::JobFolder, 9 * DAY),
            ];
            reg.report("desk", &report(500, items), NOW);
            assert_eq!(count(&c, "select count(*) from disk_items"), 3);
            // the next report lists what the runner keeps: the folder it dropped is no row of the hub's
            let kept = vec![
                item("build:old", ItemKind::BuildDir, 3 * DAY),
                item("build:young", ItemKind::BuildDir, 3600),
            ];
            reg.report("desk", &report(50, kept), NOW);
            assert_eq!(count(&c, "select count(*) from disk_items"), 2);
            let m = reg.machine("desk").unwrap();
            assert!(m.items.contains_key("build:old") && !m.items.contains_key("jobs/a.1"));
            assert_eq!(m.report.as_ref().map(|r| r.free), Some(50 * GB));
            assert!(reg.open_orders().is_empty(), "a report orders nothing");
        })
        .unwrap();
    }

    // [D] pure
    #[test]
    fn pins_come_from_queued_and_running_jobs_and_the_user() {
        let mut reg = DiskRegister::new();
        reg.report(
            "desk",
            &report(
                500,
                vec![
                    item("slot:s", ItemKind::Slot, 9 * DAY),
                    item("artifacts/a", ItemKind::Artifact, 9 * DAY),
                    item("build:b", ItemKind::BuildDir, 9 * DAY),
                    item("cache:c", ItemKind::Cache, 9 * DAY),
                ],
            ),
            NOW,
        );
        reg.user_pin("desk", "cache:c", true).unwrap();
        let needed: BTreeSet<String> = ["artifacts/a".to_string()].into();
        let running: BTreeSet<String> = ["slot:s".to_string(), "build:b".to_string()].into();
        let p = reg.pins_for("desk", &needed, &running, BTreeMap::new());
        assert_eq!(p.active, running);
        assert_eq!(
            p.pinned,
            ["artifacts/a".to_string(), "cache:c".to_string()].into()
        );
        // a pin the user takes back leaves the pins the runner plans with
        reg.user_pin("desk", "cache:c", false).unwrap();
        let p = reg.pins_for("desk", &needed, &running, BTreeMap::new());
        assert_eq!(p.pinned, ["artifacts/a".to_string()].into());
        assert!(reg.user_pin("desk", "nope", true).is_err());
        assert!(reg.user_pin("elsewhere", "cache:c", true).is_err());
    }

    // [D] pure (`runner pin` on a part of a result): the runner hears the user's pin as the user's, apart from what a queued job
    // needs, so the plan keeps it over the owner's quota; `off` takes it back out of both sets
    #[test]
    fn the_runner_hears_the_users_pin_apart_from_a_queued_one() {
        let mut reg = DiskRegister::new();
        reg.report(
            "desk",
            &report(
                500,
                vec![
                    item("output:o", ItemKind::Output, 9 * DAY),
                    item("artifacts/a", ItemKind::Artifact, 9 * DAY),
                ],
            ),
            NOW,
        );
        reg.user_pin("desk", "output:o", true).unwrap();
        let needed: BTreeSet<String> = ["artifacts/a".to_string()].into();
        let p = reg.pins_for("desk", &needed, &BTreeSet::new(), BTreeMap::new());
        assert_eq!(p.user, ["output:o".to_string()].into());
        assert_eq!(
            p.pinned,
            ["artifacts/a".to_string(), "output:o".to_string()].into()
        );
        reg.user_pin("desk", "output:o", false).unwrap();
        let p = reg.pins_for("desk", &needed, &BTreeSet::new(), BTreeMap::new());
        assert!(p.user.is_empty(), "{:?}", p.user);
        assert_eq!(p.pinned, ["artifacts/a".to_string()].into());
    }

    // [D] pure
    #[test]
    fn the_balance_notice_is_sent_once_a_day_and_cleared() {
        let mut reg = DiskRegister::new();
        // the reclaim counter moves with every report: only the unallocated bytes decide
        let at = |reg: &mut DiskRegister, gib: u64, t: u64| {
            reg.report("desk", &btrfs_report(gib, t, true), t);
            reg.take_notices()
        };
        let first = at(&mut reg, 12, NOW);
        assert_eq!(first.len(), 1, "{first:?}");
        assert_eq!(
            (first[0].machine.as_str(), first[0].route, first[0].clear),
            ("desk", NoticeRoute::User, false)
        );
        let cmd = first[0].command.as_deref().unwrap_or_default();
        assert!(
            cmd.contains("sudo btrfs balance start -dusage=50 /srv"),
            "{cmd}"
        );
        assert!(
            at(&mut reg, 12, NOW + 3600).is_empty(),
            "not again within the day"
        );
        assert!(at(&mut reg, 12, NOW + DAY - 1).is_empty());
        assert_eq!(at(&mut reg, 12, NOW + DAY).len(), 1, "a day on, once more");
        let cleared = at(&mut reg, 40, NOW + DAY + 10);
        assert_eq!(cleared.len(), 1, "{cleared:?}");
        assert!(cleared[0].clear && cleared[0].command.is_none());
        assert!(at(&mut reg, 40, NOW + DAY + 20).is_empty());
        // another machine has its own memory
        reg.report("other", &btrfs_report(12, 7, true), NOW + DAY + 30);
        assert_eq!(reg.take_notices().len(), 1);
    }

    // [D] pure
    #[test]
    fn data_slack_with_still_reclaim_counters_sends_the_notice_after_an_hour() {
        let mut reg = DiskRegister::new();
        // 20 GiB unallocated is not low enough; 200 GiB of data slack is, once the counters stood still for an hour
        reg.report("desk", &btrfs_report(20, 7, false), NOW);
        assert!(reg.take_notices().is_empty());
        reg.report("desk", &btrfs_report(20, 7, false), NOW + 1800);
        assert!(reg.take_notices().is_empty(), "half an hour is not an hour");
        reg.report("desk", &btrfs_report(20, 7, false), NOW + 3700);
        let n = reg.take_notices();
        assert_eq!(n.len(), 1, "{n:?}");
        assert!(
            n[0].command
                .as_deref()
                .unwrap_or_default()
                .contains("dynamic_reclaim"),
            "{n:?}"
        );
        // a counter that moved starts the hour again, on a machine that was quiet
        let mut moving = DiskRegister::new();
        for (i, c) in [7, 8, 9, 10].into_iter().enumerate() {
            moving.report("desk", &btrfs_report(20, c, true), NOW + 2000 * i as u64);
        }
        assert!(moving.take_notices().is_empty());
        assert_eq!(moving.view(None, NOW + 6000)[0].reclaim_still_s, Some(0));
    }

    // [D] pure
    #[test]
    fn ephemeral_storage_holds_no_pins() {
        let mut reg = DiskRegister::new();
        reg.report(
            "vm",
            &DiskReport {
                ephemeral: true,
                ..report(500, vec![item("artifacts/a", ItemKind::Artifact, 9 * DAY)])
            },
            NOW,
        );
        reg.report(
            "desk",
            &report(500, vec![item("artifacts/a", ItemKind::Artifact, 9 * DAY)]),
            NOW,
        );
        let needed: BTreeSet<String> = ["artifacts/a".to_string()].into();
        let running: BTreeSet<String> = ["slot:s".to_string()].into();
        let p = reg.pins_for("vm", &needed, &running, BTreeMap::new());
        assert!(p.pinned.is_empty(), "{p:?}");
        assert_eq!(p.active, running, "what runs is still kept while it runs");
        let d = reg.pins_for("desk", &needed, &running, BTreeMap::new());
        assert_eq!(d.pinned, needed);
        assert!(reg.view(Some("vm"), NOW)[0].ephemeral);
    }

    // [D] pure
    #[test]
    fn a_hosted_runner_logs_the_notice_into_the_job() {
        let mut reg = DiskRegister::new();
        reg.report(
            "gh",
            &DiskReport {
                hosted: true,
                ..btrfs_report(12, 7, true)
            },
            NOW,
        );
        let n = reg.take_notices();
        assert_eq!(n.len(), 1, "{n:?}");
        assert_eq!(n[0].route, NoticeRoute::JobLog);
        assert!(
            n[0].log_line().contains("unallocated"),
            "{}",
            n[0].log_line()
        );
    }

    // [D] pure
    #[test]
    fn the_merged_set_reaches_the_pins() {
        let mut reg = DiskRegister::new();
        reg.report("desk", &report(500, vec![]), NOW);
        reg.set_merged("desk", ["slot:m".to_string()].into());
        let p = reg.pins_for("desk", &BTreeSet::new(), &BTreeSet::new(), BTreeMap::new());
        assert_eq!(p.merged, ["slot:m".to_string()].into());
        assert!(
            reg.pins_for("other", &BTreeSet::new(), &BTreeSet::new(), BTreeMap::new())
                .merged
                .is_empty()
        );
    }

    // [D] a fresh runtime.db
    #[test]
    fn a_report_with_filesystems_keeps_the_btrfs_history_in_disk_fs() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (mut reg, c) = on_db(b, d.path());
            reg.report("desk", &btrfs_report(12, 7, true), NOW);
            reg.report("desk", &btrfs_report(30, 9, false), NOW + 600);
            assert_eq!(
                count(&c, "select count(*) from disk_fs where machine = 'desk'"),
                2
            );
            let g = i64::from(1u32 << 30);
            assert_eq!(
                count(
                    &c,
                    &format!("select unallocated from disk_fs where at = {NOW}")
                ),
                12 * g
            );
            assert_eq!(
                count(
                    &c,
                    &format!("select reclaim_count from disk_fs where at = {}", NOW + 600)
                ),
                9
            );
            assert_eq!(
                count(
                    &c,
                    &format!(
                        "select dynamic_reclaim from disk_fs where at = {}",
                        NOW + 600
                    )
                ),
                0
            );
            // a machine with no btrfs adds no row
            reg.report("plain", &report(500, vec![]), NOW);
            assert_eq!(
                count(&c, "select count(*) from disk_fs where machine = 'plain'"),
                0
            );
        })
        .unwrap();
    }

    // [D] a fresh runtime.db
    #[test]
    fn an_eviction_keeps_what_the_filesystem_gave_back() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (mut reg, c) = on_db(b, d.path());
            reg.evicted(
                "desk",
                None,
                &[Evicted {
                    id: "build:a".into(),
                    kind: ItemKind::BuildDir,
                    bytes: GB,
                    why: Why::Floor,
                    at: NOW,
                    refused: None,
                    freed: Some(4 * GB),
                }],
            );
            assert_eq!(
                count(&c, "select freed from disk_evictions"),
                (4 * GB) as i64
            );
        })
        .unwrap();
    }

    // [D] a fresh runtime.db
    #[test]
    fn every_eviction_is_recorded_with_its_reason() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (mut reg, c) = on_db(b, d.path());
            reg.report(
                "desk",
                &report(
                    50,
                    vec![
                        item("build:a", ItemKind::BuildDir, 9 * DAY),
                        item("slot:b", ItemKind::Slot, 9 * DAY),
                    ],
                ),
                NOW,
            );
            let (n, _rx) = reg.ask_reclaim("desk", false);
            reg.reclaimed(n, vec![ordered("build:a"), ordered("slot:b")]);
            let done = [
                Evicted {
                    id: "build:a".into(),
                    kind: ItemKind::BuildDir,
                    bytes: GB,
                    why: Why::Floor,
                    at: NOW,
                    refused: None,
                    freed: None,
                },
                Evicted {
                    id: "slot:b".into(),
                    kind: ItemKind::Slot,
                    bytes: GB,
                    why: Why::Ordered("reclaim".into()),
                    at: NOW,
                    refused: Some("in use".into()),
                    freed: None,
                },
            ];
            reg.evicted("desk", Some(n), &done);
            let rows: Vec<(String, String, Option<String>)> = {
                let c = saman::lock(&c);
                let mut st = c
                    .prepare("select id, why, refused from disk_evictions order by id")
                    .unwrap();
                st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                    .unwrap()
                    .map(Result::unwrap)
                    .collect()
            };
            assert_eq!(
                rows,
                [
                    ("build:a".to_string(), "floor".to_string(), None),
                    (
                        "slot:b".to_string(),
                        "ordered: reclaim".to_string(),
                        Some("in use".to_string())
                    ),
                ]
            );
            assert_eq!(
                count(&c, "select count(*) from disk_items where id = 'build:a'"),
                0
            );
            assert_eq!(
                count(&c, "select count(*) from disk_items where id = 'slot:b'"),
                1
            );
            assert!(reg.machine("desk").unwrap().items.contains_key("slot:b"));
            assert!(!reg.machine("desk").unwrap().items.contains_key("build:a"));
        })
        .unwrap();
    }

    /// A source with two old backups: it keeps one live; removals are counted.
    struct Backups {
        removed: Mutex<Vec<String>>,
    }

    impl DiskSource for Backups {
        fn name(&self) -> &'static str {
            "records"
        }
        fn items(&self, _b: &saman::Blocking, _now: u64) -> villa::Result<Vec<DiskItem>> {
            Ok(vec![
                item("records:kept", ItemKind::RecordsBackup, 9 * DAY),
                item("records:old", ItemKind::RecordsBackup, 9 * DAY),
                item("records:new", ItemKind::RecordsBackup, 3600),
            ])
        }
        fn live(&self, _b: &saman::Blocking, id: &str) -> bool {
            id == "records:kept"
        }
        fn remove(&self, _b: &saman::Blocking, id: &str) -> villa::Result<u64> {
            saman::lock(&self.removed).push(id.to_string());
            Ok(GB)
        }
    }

    // [D] pure (a fixture source)
    #[test]
    fn a_source_item_is_removed_only_through_its_source_after_live_says_no() {
        saman::entry(|b| {
            let src = Arc::new(Backups {
                removed: Mutex::new(vec![]),
            });
            let mut reg = DiskRegister::new();
            reg.add_source(src.clone());
            let low = Df {
                total: 1000 * GB,
                avail: 10 * GB,
            };
            // below the stop floor no `min-age` holds: the young backup goes too, through its source
            let (policy, none) = (reg.hub_policy(low.total, None), BTreeSet::new());
            let done = reg.run_sources(b, low, &policy, &none, NOW);
            assert_eq!(
                *saman::lock(&src.removed),
                ["records:old".to_string(), "records:new".to_string()]
            );
            let refused: Vec<&str> = done
                .iter()
                .filter(|e| e.refused.is_some())
                .map(|e| e.id.as_str())
                .collect();
            assert_eq!(refused, ["records:kept"]);
            assert_eq!(done.len(), 3, "{done:?}");
            // above the floor nothing of a source goes
            let high = Df {
                total: 1000 * GB,
                avail: 500 * GB,
            };
            let policy = reg.hub_policy(high.total, None);
            assert!(reg.run_sources(b, high, &policy, &none, NOW).is_empty());
        })
        .unwrap();
    }

    /// A source that only reports: its owner removes inside what it owns; `remove` counts the calls it must never get.
    struct Reports {
        removed: Mutex<Vec<String>>,
    }

    impl DiskSource for Reports {
        fn name(&self) -> &'static str {
            "shadow"
        }
        fn items(&self, _b: &saman::Blocking, _now: u64) -> villa::Result<Vec<DiskItem>> {
            Ok(vec![
                item("shadow/a.git", ItemKind::ShadowRepo, 99 * DAY),
                item("shadow/b.git", ItemKind::ShadowRepo, 99 * DAY),
            ])
        }
        fn live(&self, _b: &saman::Blocking, _id: &str) -> bool {
            false
        }
        fn remove(&self, _b: &saman::Blocking, id: &str) -> villa::Result<u64> {
            saman::lock(&self.removed).push(id.to_string());
            Ok(GB)
        }
        fn reports_only(&self) -> bool {
            true
        }
    }

    // [D] pure (spec §12, a fixture source): a source that only reports is listed with its sizes and never planned, not
    // even below the stop floor
    #[test]
    fn report_only_sources_are_never_planned() {
        saman::entry(|b| {
            let src = Arc::new(Reports {
                removed: Mutex::new(vec![]),
            });
            let mut reg = DiskRegister::new();
            reg.add_source(src.clone());
            let low = Df {
                total: 1000 * GB,
                avail: 10 * GB,
            };
            let policy = reg.hub_policy(low.total, None);
            let done = reg.run_sources(b, low, &policy, &BTreeSet::new(), NOW);
            assert!(done.is_empty(), "{done:?}");
            assert!(saman::lock(&src.removed).is_empty());
            let hub = reg.machine(HUB_MACHINE).expect("the hub's own items");
            let ids: Vec<&str> = hub.items.keys().map(String::as_str).collect();
            assert_eq!(ids, ["shadow/a.git", "shadow/b.git"]);
            assert_eq!(hub.report.as_ref().map(|r| r.ours), Some(2 * GB));
        })
        .unwrap();
    }

    // [D] pure: a report-only item (an unknown folder) is never ordered: the runner plans, and it names no folder
    // nobody registered
    #[test]
    fn a_report_only_item_is_never_ordered() {
        let mut reg = DiskRegister::new();
        let mut low = report(
            10,
            vec![item("unknown:jobs/x", ItemKind::Unknown, 99 * DAY)],
        );
        low.ours = 1000 * GB;
        reg.report("desk", &low, NOW);
        assert!(reg.user_pin("desk", "unknown:jobs/x", true).is_err());
    }
}
