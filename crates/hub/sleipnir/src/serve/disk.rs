//! `serve`'s disk guard (`docs/develop/sleipnir.md`, "The disk guard"; editing-model design §4.8): the register's
//! items, the pass that evicts them ([`crate::sync::guard`]'s `plan` and `apply`), and the frames that carry them.
//!
//! - A pass runs before an admission while the disk is below the evict floor, every [`super::CLEANUP_EVERY`] from
//!   `tick` (after the register is reconciled and sized), and on the hub's `evict` order.
//! - A pass on a live link runs on a thread of its own (a removal may wait up to a minute on IO pressure), so pings go
//!   on; an offer that comes while it runs is refused, and admitted once it is done.
//! - The hub's `pins` are kept in `<root>/pins.json`: without the hub, `serve` goes on with the last ones it had.
//! - After a pass, and at hello and on the timer, a `disk` frame reports the items changed or gone since the last.

use super::attempts::COLLECTED;
use super::{Event, Next, Serve};
use crate::proto::Frame;
use crate::sync::guard::{self as sg, Df, Evict, Evicted, Pins, Why};
use crate::sync::outputs;
use crate::sync::register::{Register, blocks_bytes, epoch_s};
use crate::sync::slot::{self, SlotFamily};
use forseti::disk::{DiskItem, DiskReport, DiskRules, ItemKind, classes, owners_quota};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;
use stund::Instant;

/// The hub's last pins, kept under the runner folder.
pub const PINS: &str = "pins.json";

/// The artifacts among the register's ITEMS, each with its project, key and role (its id, `forseti::artifact::item_id`).
fn holdings(items: &[DiskItem]) -> Vec<crate::proto::Held> {
    items
        .iter()
        .filter(|i| i.kind == ItemKind::Artifact)
        .filter_map(|i| forseti::artifact::parse_item_id(&i.id))
        .map(|(role, project, key)| crate::proto::Held {
            project,
            key: key.0,
            role,
        })
        .collect()
}

/// The `committed` frame of a build of KEY by a job of PROJECT in ROLE: the artifact is that project's.
pub(super) fn committed(
    project: &forseti::ProjectId,
    role: forseti::Role,
    key: &forseti::ArtifactKey,
) -> Frame {
    Frame::Committed {
        project: project.0.clone(),
        key: key.0.clone(),
        role,
    }
}
/// How long a timer pass may spend sizing the register's items.
const MEASURE_BUDGET: Duration = Duration::from_secs(5);

/// What `serve` keeps of the disk between passes.
pub(super) struct DiskState {
    /// The hub's last pins (`learned_at`: when they came).
    pub pins: Pins,
    /// The last pass (or `serve`'s start).
    pub last_pass: Instant,
    /// A pass runs on its thread.
    pub guarding: bool,
    /// The hub's orders that came while a pass ran.
    pub pending: Vec<(u64, Vec<Evict>)>,
    /// The items as the last report had them.
    pub reported: BTreeMap<String, DiskItem>,
    /// Items gone since the last report.
    pub gone: BTreeSet<String>,
    /// What evictions really gave back, per kind (the plan counts with it).
    pub ratios: sg::Ratios,
}

impl DiskState {
    /// The state at `serve`'s start in ROOT: the pins the hub sent last, read back.
    pub fn load(root: &Path, now: Instant) -> DiskState {
        let pins: Pins =
            eitri::read_string(std::path::Path::new(&root.join(PINS)), eitri::SMALL_FILE)
                .ok()
                .and_then(|t| serde_json::from_str(&t).ok())
                .unwrap_or_default();
        if let Some(at) = pins.learned_at {
            annall::eline!(
                "sleipnir serve: the disk guard keeps the hub's pins of {at} until it hears again"
            );
        }
        DiskState {
            pins,
            last_pass: now,
            guarding: false,
            pending: vec![],
            reported: BTreeMap::new(),
            gone: BTreeSet::new(),
            ratios: sg::Ratios::default(),
        }
    }
}

/// IO pressure now, `full avg10` percent, from `/proc/pressure/io` (0 where it can't be read).
fn io_full10_now() -> f64 {
    eitri::read_string(std::path::Path::new("/proc/pressure/io"), eitri::SMALL_FILE)
        .ok()
        .and_then(|t| {
            t.lines()
                .find(|l| l.starts_with("full"))?
                .split_whitespace()
                .find_map(|w| w.strip_prefix("avg10="))?
                .parse()
                .ok()
        })
        .unwrap_or(0.0)
}

/// Whether item ID is in use: LIVE names it, or it is a job folder whose attempt the hub hasn't collected yet (read
/// from the folder now, so a pass that waited sees an attempt that started meanwhile).
fn in_use(root: &Path, live: &BTreeSet<String>, id: &str) -> bool {
    live.contains(id) || (id.starts_with("jobs/") && !root.join(id).join(COLLECTED).exists())
}

/// The `image:<id>` ids of the image artifacts named in IDS: each `artifact:` id whose folder in ROOT's store holds an
/// image's record adds its podman image, so the image is kept as long as its artifact (placement spec §7.2, §7.3).
pub fn image_pins(root: &Path, ids: &BTreeSet<String>) -> BTreeSet<String> {
    let store = crate::artifact::store::Store::at(root);
    ids.iter()
        .filter_map(|id| forseti::artifact::parse_item_id(id))
        .filter_map(|(role, project, key)| store.path(&project, role, "image", &key))
        .filter_map(|dir| {
            let text = eitri::read_string(
                Path::new(&dir.join(crate::artifact::image::RECORD)),
                eitri::SMALL_FILE,
            )
            .ok()?;
            let rec: crate::artifact::image::Recorded = serde_json::from_str(&text).ok()?;
            let id = rec.id.trim();
            let id = id.strip_prefix("sha256:").unwrap_or(id);
            (!id.is_empty()).then(|| format!("image:{id}"))
        })
        .collect()
}

/// PINS as a pass reads them in ROOT: each pinned or active image artifact pins its podman image the same way
/// ([`image_pins`]).
fn pass_pins(root: &Path, pins: &Pins) -> Pins {
    let mut out = pins.clone();
    out.active.extend(image_pins(root, &pins.active));
    out.pinned.extend(image_pins(root, &pins.pinned));
    out
}

/// The bytes are GiB, rounded up.
fn gib(bytes: u64) -> u64 {
    bytes.div_ceil(1 << 30)
}

impl<W: Write> Serve<W> {
    /// The rules this runner's passes keep: §4.8's, with the owner's cap from its own `runner.conf` (the hub's own
    /// cap applies to its orders, [`owners_quota`]).
    pub(super) fn disk_rules(&self) -> DiskRules {
        let storage = self.platform.storage();
        // a hosted runner's small disk gets floors that scale to it
        // (read only for a hosted runner: a pass's own `df` reads are the guard's to count)
        let total_gb = if storage.hosted {
            self.platform
                .df(&self.cfg.root)
                .map_or(0, |d| d.total / sg::GB)
        } else {
            0
        };
        DiskRules {
            quota_gb: owners_quota(self.platform.disk_quota_gb(), None),
            ..DiskRules::for_machine(total_gb, storage.hosted)
        }
    }

    /// Every filesystem the runner's folders live on: the runner folder's first, then the image store's graph root.
    fn fs_now(&self) -> Vec<forseti::disk::FsReading> {
        self.platform
            .fs_readings(std::slice::from_ref(&self.cfg.root))
    }

    /// What is in use now: the live attempts' job folders, their slots and build dirs, and what the hub's pins say is
    /// active (an active image artifact's podman image with it).
    pub(super) fn live_ids(&self) -> BTreeSet<String> {
        let mut out = pass_pins(&self.cfg.root, &self.disk.pins).active;
        for l in self.live.values() {
            if let Ok(rel) = l.dir.strip_prefix(&self.cfg.root) {
                out.insert(rel.display().to_string());
            }
            if let Some(sid) = &l.meta.slot {
                out.insert(format!("slot:{sid}"));
                out.insert(format!("build:{sid}"));
            }
            // the caches it mounts stay while it runs, over their budget or not
            let s = &l.meta.spec;
            let caches: Vec<crate::sync::cache::SuiteCache> = s
                .derived
                .caches
                .iter()
                .map(crate::sync::cache::SuiteCache::from)
                .collect();
            out.extend(crate::sync::cache::item_ids(
                s.project.as_str(),
                s.trust,
                s.role,
                &format!("{}.{}", l.meta.r.job, l.meta.r.attempt),
                &caches,
            ));
        }
        out
    }

    /// The pins the hub sent: kept, and written down for a `serve` that runs without the hub.
    pub(super) fn pins(&mut self, mut pins: Pins) -> Next {
        pins.learned_at = Some(epoch_s());
        let body = serde_json::to_vec(&pins).unwrap_or_default();
        super::note(
            "pins",
            eitri::replace_file(
                std::path::Path::new(&self.cfg.root.join(PINS)),
                AsRef::<[u8]>::as_ref(&body),
            ),
        );
        self.disk.pins = pins;
        Next::Go
    }

    /// The hub's order ORDER: IDS removed for WHY, each re-checked first.
    pub(super) fn evict(&mut self, order: u64, ids: Vec<String>, why: String) -> Next {
        let plan = ids
            .into_iter()
            .map(|id| Evict {
                id,
                why: Why::Ordered(why.clone()),
            })
            .collect();
        self.guard_pass(Some((order, plan)))
    }

    /// Before an admission: below the evict floor a pass runs first. True while it runs on its thread (the offer
    /// waits for it).
    pub(super) fn guard_before_admission(&mut self) -> bool {
        if self.disk.guarding {
            return true;
        }
        let low = self
            .platform
            .df(&self.cfg.root)
            .is_ok_and(|d| d.below_evict(&self.disk_rules()));
        if low {
            self.guard_pass(None);
        }
        self.disk.guarding
    }

    /// The timer's pass: the register reconciled with the folder and sized (a bounded walk), a pass, a report.
    pub(super) fn guard_timer(&mut self) -> Next {
        self.disk.last_pass = Instant::now();
        if let Ok(mut reg) = Register::open(&self.cfg.root) {
            for rel in reg.reconcile() {
                annall::eline!(
                    "sleipnir serve: the disk register doesn't know {}: reported, kept",
                    rel.display()
                );
            }
            self.disk.gone.extend(reg.take_gone());
            reg.measure(MEASURE_BUDGET);
        }
        if self.guard_pass(None) == Next::Stop {
            return Next::Stop;
        }
        self.disk_report()
    }

    /// One pass: ORDER's evictions, or the plan for the register now. On a live link it runs on a thread of its own;
    /// in a test (no events) it runs here.
    pub(super) fn guard_pass(&mut self, order: Option<(u64, Vec<Evict>)>) -> Next {
        if self.disk.guarding {
            if let Some(o) = order {
                self.disk.pending.push(o);
            }
            return Next::Go;
        }
        let root = self.cfg.root.clone();
        let rules = self.disk_rules();
        // a timer pass also trims the output pool: below the floor every unheld folder, above it one a day each
        let mut trim_below = None;
        let (number, plan) = match order {
            Some((n, p)) => (Some(n), p),
            None => {
                let Ok(mut reg) = Register::open(&root) else {
                    return Next::Go;
                };
                let Ok(df) = self.platform.df(&root) else {
                    return Next::Go;
                };
                trim_below = Some(df.below_evict(&rules));
                // what slots left under `slots-target/` from before is registered idle and goes at the next pass
                if let Err(e) = outputs::register_legacy_targets(&mut reg, epoch_s()) {
                    annall::eline!("sleipnir serve: the legacy build dirs: {e}");
                }
                let items = reg.items();
                let ours = items.iter().map(|i| i.bytes).sum();
                // btrfs under 16 GiB unallocated plans as if below the floor, whatever `df` says
                let forced = self.fs_now().iter().any(|r| {
                    r.btrfs.as_ref().is_some_and(|b| {
                        forseti::disk::btrfs_level(b) >= forseti::disk::BtrfsLevel::Floor
                    })
                });
                let extra = sg::Extra {
                    force_floor: forced,
                    ratios: Some(&self.disk.ratios),
                };
                let pins = pass_pins(&root, &self.disk.pins);
                let mut plan = sg::plan_with(df, ours, &items, &pins, &rules, epoch_s(), &extra);
                if forced {
                    // `apply` stops a floor eviction once `df` says the floor is met: these are ordered by btrfs's
                    // allocation, which `df` does not show
                    for e in &mut plan {
                        if e.why == Why::Floor {
                            e.why = Why::Ordered("btrfs under 16 GiB unallocated".into());
                        }
                    }
                }
                plan.extend(
                    items
                        .iter()
                        .filter(|i| i.kind == ItemKind::BuildDir && i.last_used == 0)
                        .filter(|i| !plan.iter().any(|e| e.id == i.id))
                        .map(|i| Evict {
                            id: i.id.clone(),
                            why: Why::Ordered("a build dir from before the output pool".into()),
                        })
                        .collect::<Vec<_>>(),
                );
                (None, plan)
            }
        };
        let pool = trim_below
            .filter(|_| root.join("pool").is_dir())
            .and_then(|below| self.pool().map(|p| (p, below)));
        if plan.is_empty() && number.is_none() && pool.is_none() {
            return Next::Go;
        }
        let live = self.live_ids();
        if let Some(tx) = self.events.clone() {
            let started = saman::spawn_thread("sleipnir-disk-guard", move || {
                let done = run_pass(
                    &root,
                    &plan,
                    &live,
                    &mut || sg::df(&root),
                    &mut io_full10_now,
                    &rules,
                    pool,
                );
                // the loop may have ended meanwhile: nothing then waits for the answer
                if tx.send(Event::Guarded(number, done)).is_err() {
                    tracing::debug!("the disk guard's answer came after serve ended");
                }
            });
            match started {
                Ok(_) => self.disk.guarding = true,
                Err(e) => annall::eline!("sleipnir serve: the disk guard did not start: {e}"),
            }
            return Next::Go;
        }
        let platform = &self.platform;
        let limits = &self.limits;
        let done = run_pass(
            &root,
            &plan,
            &live,
            &mut || platform.df(&root),
            &mut || {
                platform
                    .machine(epoch_s(), limits)
                    .map_or(0.0, |m| m.psi.io_full10)
            },
            &rules,
            pool,
        );
        self.guarded(number, done)
    }

    /// A pass ended with DONE (for the hub's order NUMBER): the hub hears what went and what stayed, and the disk now;
    /// an order that waited runs next.
    pub(super) fn guarded(&mut self, number: Option<u64>, done: Vec<Evicted>) -> Next {
        self.disk.guarding = false;
        self.disk.last_pass = Instant::now();
        for e in done.iter().filter(|e| e.refused.is_none()) {
            if let Some(freed) = e.freed {
                self.disk.ratios.observe(e.kind, e.bytes, freed);
            }
            self.mark(&e.id, "evicted", &e.why.text());
            self.disk.gone.insert(e.id.clone());
            if let Some(sid) = e.id.strip_prefix("slot:") {
                self.disk.gone.insert(format!("build:{sid}"));
            }
        }
        if (number.is_some() || !done.is_empty())
            && self.send(&Frame::Evicted {
                order: number,
                done,
            }) == Next::Stop
        {
            return Next::Stop;
        }
        if self.disk_report() == Next::Stop {
            return Next::Stop;
        }
        if !self.disk.pending.is_empty() {
            let next = self.disk.pending.remove(0);
            return self.guard_pass(Some(next));
        }
        Next::Go
    }

    /// The `inventory` frame, at hello: every artifact this runner holds, whole (the hub's presence is the runner's word).
    /// A register that can't be read says nothing: a torn register is never an empty inventory.
    pub(super) fn inventory(&mut self) -> Next {
        let reg = match Register::open(&self.cfg.root) {
            Ok(r) => r,
            Err(e) => {
                annall::eline!("sleipnir serve: the disk register: {e}: no inventory");
                return Next::Go;
            }
        };
        let artifacts = holdings(&reg.items());
        self.send(&Frame::Inventory { artifacts })
    }

    /// The `disk` frame: the disk now and the items changed or gone since the last one (none sent before a hello).
    pub(super) fn disk_report(&mut self) -> Next {
        if !self.hello {
            return Next::Go;
        }
        let Some(report) = self.disk_now() else {
            return Next::Go;
        };
        self.send(&Frame::Disk(report))
    }

    /// The report as it stands; the items it carries become the last reported. None, said on stderr, when the
    /// register can't be read: a torn register is never reported as empty.
    fn disk_now(&mut self) -> Option<DiskReport> {
        let root = self.cfg.root.clone();
        let reg = match Register::open(&root) {
            Ok(r) => r,
            Err(e) => {
                annall::eline!("sleipnir serve: the disk register: {e}: no disk report");
                return None;
            }
        };
        let df: Df = self.platform.df(&root).ok()?;
        let items = reg.items();
        let now: BTreeMap<String, DiskItem> =
            items.iter().map(|i| (i.id.clone(), i.clone())).collect();
        let changed: Vec<DiskItem> = items
            .iter()
            .filter(|i| self.disk.reported.get(&i.id) != Some(*i))
            .cloned()
            .collect();
        let mut gone: BTreeSet<String> = std::mem::take(&mut self.disk.gone);
        gone.extend(
            self.disk
                .reported
                .keys()
                .filter(|id| !now.contains_key(*id))
                .cloned(),
        );
        gone.retain(|id| !now.contains_key(id));
        let rules = self.disk_rules();
        let storage = self.platform.storage();
        let report = DiskReport {
            free: df.avail,
            total: df.total,
            ours: items.iter().map(|i| i.bytes).sum(),
            quota: rules.quota_gb.map(|q| q.saturating_mul(sg::GB)),
            btrfs_unallocated: self.platform.btrfs_unallocated(&root),
            classes: classes(&items, epoch_s(), &self.disk.pins, &rules),
            changed,
            gone: gone.into_iter().collect(),
            fs: self.fs_now(),
            ephemeral: storage.ephemeral,
            hosted: storage.hosted,
        };
        self.disk.reported = now;
        Some(report)
    }

    /// The attempt in DIR (job SPEC's) joins the register as a job folder, at admission.
    pub(super) fn register_job(&self, dir: &Path, spec: &forseti::JobSpec) {
        let Ok(rel) = dir.strip_prefix(&self.cfg.root) else {
            return;
        };
        let key = SlotFamily::of(spec);
        let now = epoch_s();
        let item = DiskItem {
            id: rel.display().to_string(),
            kind: ItemKind::JobFolder,
            owner: key.project,
            machine: String::new(),
            bytes: 0,
            last_used: now,
            created: now,
            name: None,
            budget_bytes: None,
            trust: key.trust,
        };
        let added = Register::open(&self.cfg.root).and_then(|mut r| r.add(item, rel));
        super::note("the disk register", added);
    }

    /// Instance N of the slot family job SPEC runs on joins the register (or is used again), at its start.
    pub(super) fn register_slot(&self, spec: &forseti::JobSpec, n: u32) {
        let key = SlotFamily::of(spec);
        let p = slot::paths(&self.cfg.root, &key, n);
        let added = Register::open(&self.cfg.root)
            .and_then(|mut r| slot::register(&mut r, &p, &key, n, epoch_s()));
        super::note("the disk register", added);
    }

    /// How many instances a slot family may have here: what the free disk above the evict floor holds at the p95 sizes
    /// the register measured ([`slot::slot_limit`]), at most the runner's `max_slots`.
    pub(super) fn slot_limit(&self) -> u32 {
        let free = self.platform.df(&self.cfg.root).map_or(0, |d| d.avail);
        let floor = self.disk_rules().evict_below_gb.saturating_mul(sg::GB);
        let (slot_p95, build_p95) = Register::open(&self.cfg.root).map_or((0, 0), |r| {
            (r.p95(ItemKind::Slot), r.p95(ItemKind::BuildDir))
        });
        slot::slot_limit(
            free.saturating_sub(floor),
            slot_p95,
            build_p95,
            self.platform.max_slots(),
        )
    }

    /// What the attempt in DIR took on the disk at its end, GiB: its folder and its slot's build dir (`st_blocks`).
    /// The register keeps the folder's size.
    pub(super) fn measured_gib(&self, dir: &Path, slot: Option<&str>) -> u64 {
        let own = blocks_bytes(dir);
        let build = slot.map_or(0, |sid| {
            blocks_bytes(&self.cfg.root.join("slots-target").join(sid))
        });
        if let Ok(rel) = dir.strip_prefix(&self.cfg.root)
            && let Ok(mut reg) = Register::open(&self.cfg.root)
            && let Some((mut item, rel_kept)) = reg.get(&rel.display().to_string())
        {
            item.bytes = own;
            item.last_used = epoch_s();
            super::note("the disk register", reg.add(item, &rel_kept));
        }
        gib(own + build)
    }

    /// The running jobs' declared disk need they have not used yet, GiB (admission counts it as taken).
    pub(super) fn disk_unused_gib(&self) -> u64 {
        self.live
            .values()
            .filter(|l| {
                l.meta.started.is_some() && !l.dir.join(crate::linux::result::RESULT).exists()
            })
            .map(|l| u64::from(l.meta.spec.disk_gib).saturating_sub(gib(blocks_bytes(&l.dir))))
            .sum()
    }
}

/// PLAN carried out on ROOT's register, LIVE (and the job folders not collected yet) kept.
fn run_pass(
    root: &Path,
    plan: &[Evict],
    live: &BTreeSet<String>,
    df: &mut dyn FnMut() -> std::io::Result<Df>,
    io: &mut dyn FnMut() -> f64,
    rules: &DiskRules,
    pool: Option<(outputs::Pool, bool)>,
) -> Vec<Evicted> {
    let Ok(mut reg) = Register::open(root) else {
        return vec![];
    };
    let root: PathBuf = root.to_path_buf();
    let done = sg::apply(
        &mut reg,
        plan,
        &|id| in_use(&root, live, id),
        &mut || df().map_err(|e| villa::Error::io(format!("statvfs: {e}"))),
        io,
        rules,
        &mut |e| match &e.refused {
            None => annall::eline!(
                "sleipnir serve: the disk guard removed {} ({} bytes, {})",
                e.id,
                e.bytes,
                e.why.text()
            ),
            Some(why) => annall::eline!(
                "sleipnir serve: the disk guard kept {} ({}): {why}",
                e.id,
                e.why.text()
            ),
        },
    );
    // the output pool's folders are trimmed, never removed (below the floor: all of them)
    if let Some((mut pool, below_floor)) = pool {
        match pool.trim_pass(below_floor, epoch_s()) {
            Ok(trimmed) => {
                for t in trimmed {
                    annall::eline!(
                        "sleipnir serve: the disk guard trimmed {} ({} bytes)",
                        t.id,
                        t.freed
                    );
                }
            }
            Err(e) => annall::eline!("sleipnir serve: the disk guard's pool trim: {e}"),
        }
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;
    use forseti::{ArtifactKey, JobTrust, ProjectId, Role};

    fn item(id: String, kind: ItemKind) -> DiskItem {
        DiskItem {
            id,
            kind,
            owner: String::new(),
            machine: String::new(),
            bytes: 0,
            last_used: 0,
            created: 0,
            name: None,
            budget_bytes: None,
            trust: JobTrust::Private,
        }
    }

    // [D] pure (the 7 red fixture rows, 2026-11-30): the inventory names each artifact's project, read from its register
    // id, so the hub keeps one project's artifact apart from another's of the same key; other items are no artifacts
    #[test]
    fn the_inventory_names_each_artifacts_project() {
        let k = ArtifactKey("a".repeat(64));
        let items = vec![
            item(
                forseti::artifact::item_id(Role::Gate, "pold", &k),
                ItemKind::Artifact,
            ),
            item(
                forseti::artifact::item_id(Role::Author, "pnew", &k),
                ItemKind::Artifact,
            ),
            item("jobs/x1".into(), ItemKind::JobFolder),
        ];
        let held = holdings(&items);
        let named: Vec<(&str, &str, Role)> = held
            .iter()
            .map(|h| (h.project.as_str(), h.key.as_str(), h.role))
            .collect();
        assert_eq!(
            named,
            vec![
                ("pold", k.0.as_str(), Role::Gate),
                ("pnew", k.0.as_str(), Role::Author)
            ]
        );
    }

    // [D] tmpfs root (placement spec §7.2, §7.3): an image artifact whose record names podman's image `36ed…` is pinned
    // by a queued job; its `image:36ed…` item is pinned with it, and a quota pass keeps both while it takes the cache
    #[test]
    fn a_pinned_image_artifact_pins_its_podman_image() {
        use crate::artifact::image::{RECORD, Recorded};
        use crate::artifact::store::Store;
        let t = tempfile::tempdir().unwrap();
        let mut reg = Register::open(t.path()).unwrap();
        let k = ArtifactKey("e".repeat(64));
        let image_id = format!("36ed{}", "0".repeat(60));
        let part = Store::at(t.path())
            .begin("p", Role::Gate, "image", &k)
            .unwrap()
            .part()
            .unwrap();
        let rec = Recorded {
            id: image_id.clone(),
            source: "built".into(),
            reference: None,
        };
        eitri::replace_file(
            Path::new(&part.path().join(RECORD)),
            AsRef::<[u8]>::as_ref(&serde_json::to_vec(&rec).unwrap()),
        )
        .unwrap();
        part.commit(&mut reg, 0).unwrap();
        reg.add(
            sg::image_item(&image_id, "localhost/p-image", "p", 0),
            Path::new(""),
        )
        .unwrap();
        let art = forseti::artifact::item_id(Role::Gate, "p", &k);
        let pinned: BTreeSet<String> = [art.clone(), "artifact:gate:p:nokey".into()].into();
        assert_eq!(
            image_pins(t.path(), &pinned),
            BTreeSet::from([format!("image:{image_id}")])
        );
        let mut items = reg.items();
        items.push(DiskItem {
            bytes: 50 * sg::GB,
            ..item("cache:c".into(), ItemKind::Cache)
        });
        let pins = Pins {
            pinned,
            ..Pins::default()
        };
        let rules = DiskRules {
            quota_gb: Some(0),
            ..DiskRules::standard()
        };
        let high = Df {
            total: 1000 * sg::GB,
            avail: 900 * sg::GB,
        };
        let plan = sg::plan(
            high,
            1000 * sg::GB,
            &items,
            &pass_pins(t.path(), &pins),
            &rules,
            0,
        );
        let ids: Vec<&str> = plan.iter().map(|e| e.id.as_str()).collect();
        assert!(ids.contains(&"cache:c"), "{ids:?}");
        assert!(
            !ids.contains(&format!("image:{image_id}").as_str()),
            "the quota took the image of a pinned artifact: {ids:?}"
        );
        // an active artifact keeps its image as in use
        let active = Pins {
            active: [art].into(),
            ..Pins::default()
        };
        assert!(
            pass_pins(t.path(), &active)
                .active
                .contains(&format!("image:{image_id}"))
        );
    }

    // [D] pure: a build's `committed` frame names the project of the job that built it
    #[test]
    fn a_committed_frame_names_the_builds_project() {
        let k = ArtifactKey("b".repeat(64));
        assert_eq!(
            committed(&ProjectId::from("pnew"), Role::Gate, &k),
            Frame::Committed {
                project: "pnew".into(),
                key: k.0.clone(),
                role: Role::Gate,
            }
        );
    }
}
