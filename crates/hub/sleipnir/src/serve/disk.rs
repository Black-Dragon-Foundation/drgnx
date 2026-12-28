//! `serve`'s disk guard (`docs/develop/sleipnir.md`, "The disk guard"; runner disk spec §6.3): the register's items,
//! the pass that removes them ([`crate::sync::guard`]'s `plan_pass` and `carry_out`, under the register's policy or the
//! built-in one), and the frames that carry them.
//!
//! - A pass is one entity ([`forseti::disk::pass`]: idle, planning, freeing, each with its reason). It runs on events: a
//!   job's end, an offer refused for disk, a new policy, or the hub's `evict` order, when [`forseti::disk::pass::why_due`]
//!   gives a reason. It never holds a job: admission reads the measured free space only.
//! - An item's size is read at its own events (made, written by a job that ended), never on a clock. The free-space check
//!   (for writers outside drgnx) runs only while a job or an offer waits for disk, at the interval [`check_interval`] sets
//!   from the fill rate (none for `check = "events"`); an idle runner has no disk timer.
//! - Job folders, runner bundles and telemetry day files are items like any other: a running attempt's folder is
//!   active, an uncollected one a queued job's pin until `keep-uncollected` ([`job_folder_holds`]); older bundles go by
//!   [`old_bundles`]; day files go past their kind's `max-age`.
//! - A pass runs on the `serve-guard` class (its plan reads the register and the folder; a removal may wait up to a
//!   minute on IO pressure), and so does the free-space check's reconcile and sizing: the loop never waits for them.
//!   One pass at a time; the hub's orders that come meanwhile wait for it.
//! - The hub's `pins` are kept in `<root>/pins.json`: without the hub, `serve` goes on with the last ones it had.
//! - After a pass, at an event that read sizes, at hello and on the check, a `disk` frame reports the whole item set: the
//!   hub replaces what it had, so it keeps no ledger of deltas.

use super::attempts::{Found, Meta};
use super::calls;
use super::cleanup::Bundle;
use super::work::Ctx;
use super::{Event, Next, Serve};
use crate::sync::guard::{self as sg, Df, Evicted, Pins};
use crate::sync::outputs;
#[cfg(test)]
use crate::sync::register::next_round;
use crate::sync::register::{Change, Register, blocks_bytes, epoch_s};
use crate::sync::results::{item_id, part_of};
use crate::sync::slot::{self, SlotFamily};
use forseti::disk::pass as fpass;
use forseti::disk::plan::{self as fplan, Pass, PlanPins};
use forseti::disk::policy::{Check, DiskPolicy};
use forseti::disk::real::Rates;
use forseti::disk::state::ItemState;
use forseti::disk::{DiskItem, DiskReport, ItemKind, classes, owners_quota};
use hofr::Frame;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use stund::Instant;

/// The hub's last pins, kept under the runner folder.
pub const PINS: &str = "pins.json";

/// The artifacts among the register's ITEMS, each with its project, key and variant (its id,
/// `forseti::artifact::item_id`), its kind, its content digest and its size.
fn holdings(b: &saman::Blocking, root: &Path, items: &[DiskItem]) -> Vec<hofr::Held> {
    let store = crate::artifact::store::Store::at(root);
    let reg = Register::open(b, root).ok();
    items
        .iter()
        .filter(|i| i.kind == ItemKind::Artifact)
        .filter_map(|i| forseti::artifact::parse_item_id(&i.id).map(|p| (i, p)))
        .filter_map(|(i, (variant, project, key))| {
            // its kind is the one its committed folder has; an item whose folder is gone is no holding
            let (kind, dir) = crate::artifact::store::KINDS
                .iter()
                .find_map(|k| store.path(b, &project, variant, k, &key).map(|d| (*k, d)))?;
            let digest = reg
                .as_ref()
                .and_then(|r| r.digest_of(&i.id))
                .or_else(|| crate::artifact::store::content_digest(b, &dir).ok())
                .unwrap_or_default();
            Some(hofr::Held {
                project,
                key: key.0,
                variant,
                kind: kind.to_string(),
                digest,
                bytes: i.bytes,
            })
        })
        .collect()
}

/// The digest and size of artifact KEY of PROJECT, VARIANT and KIND committed in ROOT's store: the register's record,
/// else the folder's (an artifact committed before digests were recorded).
fn digest_and_bytes(
    b: &saman::Blocking,
    root: &Path,
    project: &str,
    variant: forseti::artifact::Variant,
    kind: &str,
    key: &forseti::ArtifactKey,
) -> (String, u64) {
    let Some(dir) = crate::artifact::store::Store::at(root).path(b, project, variant, kind, key)
    else {
        return (String::new(), 0);
    };
    let id = forseti::artifact::item_id(variant, project, key);
    let digest = Register::open(b, root)
        .ok()
        .and_then(|r| r.digest_of(&id))
        .or_else(|| crate::artifact::store::content_digest(b, &dir).ok())
        .unwrap_or_default();
    (digest, blocks_bytes(b, &dir))
}

/// The `committed` frame of a build of KEY of KIND by a job of PROJECT in ROLE, committed in ROOT's store: the artifact
/// is that project's, of the variant the build makes, with its content digest, size and COST_S.
pub(super) fn committed(
    b: &saman::Blocking,
    root: &Path,
    project: &forseti::ProjectId,
    role: forseti::Role,
    kind: &str,
    key: &forseti::ArtifactKey,
    cost_s: f64,
) -> Frame {
    let variant = forseti::artifact::variant_of(kind, role);
    let (digest, bytes) = digest_and_bytes(b, root, &project.0, variant, kind, key);
    Frame::Committed {
        project: project.0.clone(),
        key: key.0.clone(),
        variant,
        kind: kind.to_string(),
        digest,
        bytes,
        cost_s,
    }
}
/// What `serve` keeps of the disk between passes.
pub(super) struct DiskState {
    /// The hub's last pins (`learned_at`: when they came).
    pub pins: Pins,
    /// The last pass (or `serve`'s start).
    pub last_pass: Instant,
    /// The pass: idle, planning or freeing, with its reason ([`fpass::step`] is the one writer). No pass holds a job: an
    /// offer reads the free space only.
    pub pass: fpass::PassState,
    /// What the disk still counts of the last passes' removals.
    pub settling: Arc<super::real::Settling>,
    /// The hub's orders that came while a pass ran, or whose pass the full class refused.
    pub pending: Vec<(u64, Vec<fplan::Evict>)>,
    /// When the next free-space check is due after the last pass ([`check_interval`]); none: `check = "events"`.
    pub next_check: Option<Duration>,
    /// The time to the first free-space check (`disk.first-check`).
    first_check: Duration,
    /// The free disk, MiB, at which the first of the jobs that the hub holds off this runner for its disk starts
    /// (`job-waiting`); none: the hub holds none.
    pub wanted_mib: Option<u64>,
    /// An event came while a pass or the reads of another event ran, or it failed: what it changed is looked at after the next
    /// call of the guard.
    pub event_owed: bool,
    /// An event read sizes that no `disk` report has yet.
    pub sized_owed: bool,
    /// The free bytes at the last check, and when: the fill rate is read from two checks.
    pub last_free: Option<(Instant, u64)>,
    /// The artifact copies this runner sends or takes ([`super::copies`]): what they hold of the disk.
    pub copies: super::copies::Copies,
    /// The quota the last pass that planned it could not meet (none: met, or not planned yet): the `disk` report carries
    /// it, and the log tells it once per holder ([`Serve::quota_short`]).
    pub short: Option<fplan::Shortfall>,
    /// The running pass's channel for the closed windows of the look (its pace's event, R3); none while no pass runs.
    /// Set when a pass starts ([`Serve::guard_pass`]), dropped when it ends.
    pub looks: Option<std::sync::mpsc::Sender<Option<f64>>>,
}

impl DiskState {
    /// A job begins to wait for the disk: the next free-space check is no later than the first one is after a start. The
    /// interval of a quiet disk (up to 30 minutes) is not for it.
    pub fn check_soon(&mut self) {
        let soon = self.first_check;
        self.next_check = self.next_check.map(|at| at.min(soon));
    }

    /// The state at `serve`'s start in ROOT: the pins the hub sent last, read back. STEP hears each step and says whether
    /// the start goes on: after a no, what is left is the next start's.
    pub fn load(
        b: &saman::Blocking,
        root: &Path,
        boot: &str,
        now: Instant,
        step: &mut dyn FnMut(&str) -> bool,
    ) -> DiskState {
        let pins: Pins =
            eitri::read_string(b, std::path::Path::new(&root.join(PINS)), eitri::SMALL_FILE)
                .ok()
                .and_then(|t| serde_json::from_str(&t).ok())
                .unwrap_or_default();
        if let Some(at) = pins.learned_at {
            annall::eline!(
                "sleipnir serve: the disk guard keeps the hub's pins of {at} until it hears again"
            );
        }
        // what the last run left half done (a removal, an item being made) ends or goes back, read from the register
        // the first check comes soon after the start: the policy's `disk.first-check` (the hub's last one, else the
        // built-in value)
        let mut first_check = Duration::from_secs(forseti::disk::policy::FIRST_CHECK_S);
        match Register::open(b, root) {
            Ok(mut reg) => {
                if let Some(p) = reg.policy() {
                    first_check = Duration::from_secs(p.first_check_s);
                }
                // a boot id other than the register's last is a reboot: the reboot rule runs in the same pass
                let restarted = sg::restart_while(b, &mut reg, boot, step);
                // an idle runner has no free-space timer: what the register holds for a folder that is not there (a moved
                // or emptied runner folder) is read now, so the first pass never counts it
                if restarted.is_some() && step("the disk register: the folders that are gone") {
                    let gone = reg.forget_gone(b);
                    if !gone.is_empty() {
                        annall::eline!(
                            "sleipnir serve: {} register item(s) whose folders are gone dropped",
                            gone.len()
                        );
                    }
                }
                // an image of an artifact build that no entry names (a crash between its build and its owner) goes
                if restarted.is_some() && step("the disk register: the images that no entry names")
                {
                    let dropped = sg::sweep_unowned_images(b, &reg, step);
                    if dropped > 0 {
                        annall::eline!("sleipnir serve: {dropped} image(s) no entry names removed");
                    }
                }
                if let Some(n) = restarted.filter(|n| *n > 0) {
                    annall::eline!(
                        "sleipnir serve: the disk register: {n} item(s) finished after a restart"
                    );
                }
            }
            Err(e) => annall::eline!("sleipnir serve: the disk register at start: {e}"),
        }
        DiskState {
            pins,
            last_pass: now,
            pass: fpass::PassState::Idle,
            settling: Default::default(),
            pending: vec![],
            next_check: Some(first_check),
            first_check,
            wanted_mib: None,
            event_owed: false,
            sized_owed: false,
            last_free: None,
            copies: super::copies::Copies::default(),
            short: None,
            looks: None,
        }
    }
}

/// Whether item ID is in use at its removal: LIVE (what runs here now) names it. A job folder's hold is read when the
/// pass plans ([`job_folder_holds`]): an attempt that starts meanwhile has a folder of its own, never a planned one.
fn in_use(live: &BTreeSet<String>, id: &str) -> bool {
    live.contains(id)
}

/// The `image:<id>` ids of the image artifacts named in IDS: each `artifact:` id whose folder in ROOT's store holds an
/// image's record adds its podman image, so the image is kept as long as its artifact (placement spec §7.2, §7.3).
pub fn image_pins(b: &saman::Blocking, root: &Path, ids: &BTreeSet<String>) -> BTreeSet<String> {
    let store = crate::artifact::store::Store::at(root);
    ids.iter()
        .filter_map(|id| forseti::artifact::parse_item_id(id))
        .filter_map(|(variant, project, key)| store.path(b, &project, variant, "image", &key))
        .filter_map(|dir| {
            let text = eitri::read_string(
                b,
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

/// The cost of the job whose `result.json` is RESULT, seconds: `max(cpu_s, wall_s)`; none for a disturbed job (its time is
/// no fair sample) or a result without them.
pub(super) fn job_cost(result: &serde_json::Value) -> Option<f64> {
    if result["disturbed"].as_bool().unwrap_or(false) {
        return None;
    }
    let (cpu, wall) = result["cpu_s"].as_f64().zip(result["wall_s"].as_f64())?;
    Some(cpu.max(wall))
}

/// PINS as a pass reads them in ROOT: each pinned or active image artifact pins its podman image the same way
/// ([`image_pins`]).
fn pass_pins(b: &saman::Blocking, root: &Path, pins: &Pins) -> Pins {
    let mut out = pins.clone();
    out.active.extend(image_pins(b, root, &pins.active));
    out.pinned.extend(image_pins(b, root, &pins.pinned));
    out
}

/// The hub's PINS as the plan takes them (placement spec §7.2), with LIVE (what runs here now) active: what a queued
/// job will need (the hub's `pinned`) yields only to the stop floor, after every unpinned item.
fn plan_pins(b: &saman::Blocking, root: &Path, pins: &Pins, live: BTreeSet<String>) -> PlanPins {
    let p = pass_pins(b, root, pins);
    let mut active = p.active;
    active.extend(live);
    // the user's pin is in `pinned` too (the hub's own view): it is the user's here, and holds over the quota
    let queued = p.pinned.difference(&p.user).cloned().collect();
    PlanPins {
        active,
        queued,
        user: p.user,
        // the measured costs are the hub's (its artifact table): the runner reads them from the last pins, keeps no copy
        costs: p.costs,
        ..Default::default()
    }
}

/// The plan of the user's `reclaim` (spec §6.2): every item of ITEMS that the six steps may take now: not active, not
/// pinned (by the hub or the user), not `Unknown`, and unused as long as its kind's `max-age` (a kind with no `max-age`
/// never ages: none of its items is taken; the desktop, 2026-12-22: a reclaim past `min-age` alone planned 573 items, a
/// fresh deps artifact among them); the lowest value first, each with the step and rule that name it.
pub fn reclaim_plan(
    items: &[forseti::disk::value::Entry],
    pins: &PlanPins,
    policy: &DiskPolicy,
    now: u64,
) -> Vec<fplan::Evict> {
    let items = forseti::disk::value::with_costs(items, &pins.costs);
    let mut list: Vec<(f64, &str)> = items
        .iter()
        .filter(|e| {
            let k = policy.kind(e.item.kind);
            let idle = now.saturating_sub(e.item.last_used);
            e.item.kind != ItemKind::Unknown
                && k.style != forseti::disk::policy::Style::Never
                && idle >= k.min_age_s
                && k.max_age_s.is_some_and(|max| idle >= max)
                && ![&pins.active, &pins.queued, &pins.user]
                    .iter()
                    .any(|set| forseti::disk::names(set, &e.item.id))
        })
        .map(|e| {
            let k = policy.kind(e.item.kind);
            (
                forseti::disk::value::value(e, now, &k).per_gb,
                e.item.id.as_str(),
            )
        })
        .collect();
    list.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(b.1)));
    list.into_iter()
        .map(|(score, id)| fplan::Evict {
            id: id.to_string(),
            step: 0,
            why: fplan::Why::Ordered("reclaim".into()),
            score: Some(score),
            rule: "reclaim".into(),
        })
        .collect()
}

/// What podman holds, from the JSON of `podman system df --format json` (an array of `{Type, RawSize, RawReclaimable}`):
/// one entry per kind of thing that takes space, with the command for the user that would free it (never run here).
pub fn podman_foreign(json: &str) -> Vec<forseti::disk::Foreign> {
    let Ok(serde_json::Value::Array(rows)) = serde_json::from_str::<serde_json::Value>(json) else {
        return Vec::new();
    };
    rows.iter()
        .filter_map(|r| {
            let bytes = r.get("RawSize")?.as_u64().filter(|b| *b > 0)?;
            let what = match r.get("Type")?.as_str()? {
                "Images" => "podman images (free with `podman image prune`)".to_string(),
                "Containers" => {
                    "podman containers (free with `podman container prune`)".to_string()
                }
                "Local Volumes" => "podman volumes (free with `podman volume prune`)".to_string(),
                other => format!("podman {}", other.to_lowercase()),
            };
            Some(forseti::disk::Foreign { what, bytes })
        })
        .collect()
}

/// What the user's `disk.report-paths` hold: each path sized by [`eitri::tree_blocks`], which OUT_OF_TIME stops (the
/// check's time budget); a path that was not read to its end is marked, a path that is not there is left out.
pub fn paths_foreign(
    b: &saman::Blocking,
    paths: &[std::path::PathBuf],
    out_of_time: &dyn Fn() -> bool,
) -> Vec<forseti::disk::Foreign> {
    paths
        .iter()
        .filter(|p| eitri::fs::symlink_metadata(b, p).is_ok())
        .filter_map(|p| {
            let size = eitri::tree_blocks(b, p, out_of_time).ok()?;
            let mut what = p.display().to_string();
            if !size.complete {
                what.push_str(" (not read to its end)");
            }
            Some(forseti::disk::Foreign {
                what,
                bytes: size.bytes,
            })
        })
        .collect()
}

/// FOREIGN with the rest: what `TOTAL` holds that is neither free (FREE), drgnx's (OURS) nor in FOREIGN, as "other
/// programs" (none when it is nothing).
pub fn with_the_rest(
    mut foreign: Vec<forseti::disk::Foreign>,
    total: u64,
    free: u64,
    ours: u64,
) -> Vec<forseti::disk::Foreign> {
    let known: u64 = foreign.iter().map(|f| f.bytes).sum();
    let rest = total
        .saturating_sub(free)
        .saturating_sub(ours)
        .saturating_sub(known);
    if rest > 0 {
        foreign.push(forseti::disk::Foreign {
            what: "other programs".into(),
            bytes: rest,
        });
    }
    foreign
}

/// What the runner's state files lack for a job to run here: the register of ROOT that cannot be read, named with its
/// file and the error, in the words of the host's other lacks (`hello-ok` and `probe-result` carry it, so the hub and the
/// user see why every offer is refused; audit A2, 2026-12-17: the desktop said "no inventory" in its own log only).
pub(super) fn unreadable_state(b: &saman::Blocking, root: &Path) -> Vec<hofr::Missing> {
    match Register::open(b, root) {
        Ok(_) => Vec::new(),
        Err(e) => vec![hofr::Missing {
            what: format!(
                "the runner's state file {}: {e}",
                crate::sync::register::FILE
            ),
            fix: format!(
                "read {} under the runner folder: move it aside, and the runner builds its register again",
                crate::sync::register::FILE
            ),
            late: false,
        }],
    }
}

/// The bytes are GiB, rounded up.
pub(super) fn gib(bytes: u64) -> u64 {
    bytes.div_ceil(1 << 30)
}

/// Whether an event (spec §6.3: a job's end, a commit, a pull, a new slot, an admission that needs NEED more bytes, a
/// new policy) starts a pass over ITEMS under POLICY with DF: free space under `clean-below` (plus NEED), a class over
/// its budget, or drgnx over `total` or over the owner's quota.
pub fn needs_pass(
    items: &[DiskItem],
    policy: &DiskPolicy,
    df: forseti::disk::plan::Df,
    need: u64,
) -> bool {
    fpass::why_due(items, policy, df, need, &|_| true).is_some()
}

/// When the free-space check reads the disk next (spec §6.3), for writers outside drgnx: `auto` at
/// `clamp((F - F_low) / fill rate / 4, 1 min, 30 min)` (30 min with no fill rate or a disk that does not fill), `every`
/// at its own interval, `events` never.
pub fn check_interval(
    check: Check,
    free: u64,
    clean_below: u64,
    fill_rate: Option<f64>,
) -> Option<Duration> {
    const MIN_S: f64 = 60.0;
    const MAX_S: f64 = 1800.0;
    match check {
        Check::Events => None,
        Check::Every(s) => Some(Duration::from_secs(s)),
        Check::Auto => {
            let s = match fill_rate {
                _ if free <= clean_below => MIN_S,
                Some(rate) if rate > 0.0 => {
                    ((free - clean_below) as f64 / rate / 4.0).clamp(MIN_S, MAX_S)
                }
                // no fill rate yet, or a disk that empties
                _ => MAX_S,
            };
            Some(Duration::from_secs(s as u64))
        }
    }
}

/// The job folders of FOLDERS (every hub's, under ROOT) that a pass must keep (spec §12): a running attempt's is active;
/// one its hub has not collected stays as a queued job's pin (only the stop floor takes it, last) until it is
/// `keep-uncollected` (KEEP_UNCOLLECTED_S) old. A collected one goes by its kind's `keep`. Returns (active, queued).
pub fn job_folder_holds(
    root: &Path,
    folders: &[Found],
    keep_uncollected_s: u64,
) -> (BTreeSet<String>, BTreeSet<String>) {
    let (mut active, mut queued) = (BTreeSet::new(), BTreeSet::new());
    for f in folders {
        // the register's id of a job folder is its path under the runner folder
        let Ok(rel) = f.dir.strip_prefix(root) else {
            continue;
        };
        let id = rel.display().to_string();
        if f.state == hofr::AttemptState::Running {
            active.insert(id);
        } else if !f.collected() && f.age_s < keep_uncollected_s {
            queued.insert(id);
        }
    }
    (active, queued)
}

/// The runner bundles (`bin/<name>`) to remove (spec §12, kind `version`): OWN (the one this `serve` runs from), every
/// newer one, every one a process runs from or a running attempt (any hub's, of FOLDERS) started from stays; of the older
/// ones, the newest KEEP_NEWEST stay.
pub fn old_bundles(
    own: &str,
    bundles: &[Bundle],
    folders: &[Found],
    keep_newest: u32,
) -> Vec<String> {
    let list: Vec<fplan::Version> = bundles
        .iter()
        .map(|b| fplan::Version {
            name: b.name.clone(),
            mtime: b
                .mtime
                .duration_since(std::time::SystemTime::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
            held: b.in_use
                || folders
                    .iter()
                    .any(|f| f.meta.bundle == b.name && f.state == hofr::AttemptState::Running),
        })
        .collect();
    fplan::versions_to_drop(&list, own, keep_newest)
}

/// The register's sidecar images (named [`PX_NAME`]) to remove: CURRENT (`image:<id>`, the one this `serve` runs its
/// sidecars from) and every newer one stay; of the older ones, the newest one stays (spec §12, `keep-newest = 1`).
pub fn old_px(items: &[DiskItem], current: &str) -> Vec<String> {
    let list: Vec<fplan::Version> = items
        .iter()
        .filter(|i| i.kind == ItemKind::Image && i.name.as_deref() == Some(PX_NAME))
        .map(|i| fplan::Version {
            name: i.id.clone(),
            mtime: i.created,
            held: false,
        })
        .collect();
    fplan::versions_to_drop(&list, current, 1)
}

/// The register's name of the relay sidecar's images.
pub const PX_NAME: &str = "localhost/drgnx-px";

/// What a `disk` report reads of the folder and the machine ([`Ctx::disk_read`]); the owner makes the report of it.
pub(super) struct DiskRead {
    items: Vec<DiskItem>,
    /// [`DiskReport::counted`].
    counted: Option<u64>,
    df: Df,
    quota: Option<u64>,
    fs: Vec<forseti::disk::FsReading>,
    storage: super::platform::Storage,
    /// The policy of this reading: the report's per-kind figures read its ages.
    policy: DiskPolicy,
    /// The report's number ([`crate::sync::register::next_round`]).
    round: u64,
    /// The hash of the policy the register keeps (none sent yet: empty).
    policy_hash: String,
    role: forseti::MachineRole,
    /// Every item's state ([`states_now`]).
    states: BTreeMap<String, ItemState>,
    /// Every item's value under the policy now.
    values: BTreeMap<String, forseti::disk::value::ItemValue>,
    /// What other programs hold, never planned.
    foreign: Vec<forseti::disk::Foreign>,
    /// [`DiskReport::stuck`].
    stuck: Vec<String>,
}

/// Every item's state for a report, as REG has it. A part of a result that a job needs, and a part that a live attempt reads
/// (HELD), says that a job holds it: the results and the attempts know that, so the register's own state does not repeat it.
fn states_now(reg: &Register, held: &BTreeSet<String>) -> BTreeMap<String, ItemState> {
    let mut states: BTreeMap<String, ItemState> = reg.states().into_iter().collect();
    let results = reg.results();
    let (parts, spare) = (results.parts(), results.spare());
    let needed = parts.difference(&spare).map(|p| item_id(&p.0));
    let read = held.iter().filter(|id| part_of(id).is_some()).cloned();
    for id in needed.chain(read) {
        if let Some(s @ ItemState::Kept { .. }) = states.get_mut(&id) {
            *s = ItemState::Held {
                by: "a job that runs or waits".into(),
            };
        }
    }
    states
}

impl Ctx {
    /// The policy this runner's passes keep (runner disk spec §5.2, §9): the hub's last `disk-policy`, else the built-in
    /// one for this disk's size and profile; the owner's own cap (`runner.conf` `[disk] quota_gb`) lowers the quota.
    pub(super) fn disk_policy(&self, b: &saman::Blocking) -> DiskPolicy {
        let total = self.platform.df(b, &self.cfg.root).map_or(0, |d| d.total);
        self.disk_policy_for(b, total)
    }

    /// [`Self::disk_policy_for`] a pass: while a job waits for the disk, the pass makes the room that the job needs, not only
    /// the policy's.
    fn pass_policy(&self, b: &saman::Blocking, total: u64) -> DiskPolicy {
        let mut p = self.disk_policy_for(b, total);
        if let Some(mib) = self.disk_wanted_mib {
            let room = mib << 20;
            p.clean_below = p.clean_below.max(room);
            p.clean_to = p.clean_to.max(room);
        }
        p
    }

    /// [`Self::disk_policy`] for a disk of TOTAL bytes: a pass that has read `df` takes its size from that reading, so
    /// one decision costs one `statvfs`.
    pub(super) fn disk_policy_for(&self, b: &saman::Blocking, total: u64) -> DiskPolicy {
        let root = &self.cfg.root;
        let mut p = match Register::open(b, root) {
            Ok(reg) => reg.policy_or_builtin(total, self.limits.role),
            Err(_) => {
                forseti::disk::policy::resolve(
                    total,
                    self.limits.role,
                    &Default::default(),
                    Default::default(),
                )
                .0
            }
        };
        if let Some(own) = owners_quota(self.platform.disk_quota_gb(), None) {
            let own = own.saturating_mul(sg::GB);
            p.quota = Some(p.quota.map_or(own, |q| q.min(own)));
        }
        // a cap that cannot be read is unknown: no quota applies, and the policy says so (never a guess, never silence)
        if let Some(raw) = self.platform.disk_quota_unreadable() {
            p.notices.push(forseti::disk::policy::Notice {
                key: "disk.quota".into(),
                text: format!(
                    "the owner's quota is unknown: `quota_gb = {raw}` in runner.conf is not a number of GB, so no quota applies"
                ),
            });
        }
        // without PSI the IO stall reads 0: the wait for a quiet disk never has to wait, and the policy says so
        if self.platform.io_pressure_missing(b) {
            p.notices.push(forseti::disk::policy::Notice {
                key: "disk.psi".into(),
                text: format!(
                    "this machine has no IO pressure stall information (/proc/{} is missing): the guard cannot tell when the disk is busy, so a removal never waits for a quiet disk",
                    jord::linux::psi::SYSTEM_IO
                ),
            });
        }
        p
    }

    /// Every filesystem the runner's folders live on: the runner folder's first, then the image store's graph root.
    fn fs_now(&self, b: &saman::Blocking) -> Vec<forseti::disk::FsReading> {
        self.platform
            .fs_readings(b, std::slice::from_ref(&self.cfg.root))
    }

    /// What the `disk` report reads now, with what the live attempts hold ([`Serve::live_held`]) and the results that are STUCK;
    /// none, said on stderr, when the register can't be read: a torn register is never reported as empty.
    fn disk_read(
        &self,
        b: &saman::Blocking,
        probe_image_store: bool,
        costs: &BTreeMap<String, u64>,
        held: &BTreeSet<String>,
        stuck: &super::results::Stuck,
    ) -> Option<DiskRead> {
        let root = &self.cfg.root;
        let mut reg = match Register::open(b, root) {
            Ok(r) => r,
            Err(e) => {
                annall::eline!("sleipnir serve: the disk register: {e}: no disk report");
                return None;
            }
        };
        let df: Df = self.platform.df(b, root).ok()?;
        let policy = self.disk_policy_for(b, df.total);
        let round = match reg.next_round(b, epoch_s().saturating_mul(1000)) {
            Ok(n) => n,
            Err(e) => {
                annall::eline!("sleipnir serve: the disk register: {e}: no disk report");
                return None;
            }
        };
        let rates = self.rates(b, &reg);
        let items = rates.items(reg.items());
        let counted = rates
            .estimate()
            .then(|| forseti::disk::freed::ours(&reg.items()));
        let ours = forseti::disk::freed::ours(&items);
        // what other programs hold is read within a time budget and never planned
        let start = stund::now();
        let budget = Duration::from_secs(policy.foreign_budget_s);
        let out_of_time = || stund::now().saturating_sub(start) >= budget;
        // a pass that removes items adds no disk load of its own: podman's figures wait for the next report
        let mut foreign = probe_image_store
            .then(|| self.platform.podman_df(b))
            .flatten()
            .map(|json| podman_foreign(&json))
            .unwrap_or_default();
        let paths: Vec<std::path::PathBuf> = policy.report_paths.iter().map(Into::into).collect();
        foreign.extend(paths_foreign(b, &paths, &out_of_time));
        Some(DiskRead {
            // valued as the plan values them: by the hub's measured cost where it names one
            values: forseti::disk::value::item_values(
                &forseti::disk::value::with_costs(&rates.entries(reg.kept()), costs),
                epoch_s(),
                &policy,
            ),
            states: states_now(&reg, held),
            items,
            counted,
            df,
            quota: policy.quota,
            fs: self.fs_now(b),
            storage: self.platform.storage(),
            policy,
            round,
            policy_hash: reg.policy().map(|p| p.hash).unwrap_or_default(),
            role: self.limits.role,
            stuck: stuck.lines(reg.results()),
            // what is left for other programs is known when all of drgnx's own is
            foreign: match reg.unread().is_empty() {
                true => with_the_rest(foreign, df.total, df.avail, ours),
                false => foreign,
            },
        })
    }

    /// The `inventory` frame: every artifact this runner holds, whole (the hub's presence is the runner's word). A
    /// register that can't be read says nothing: a torn register is never an empty inventory.
    fn inventory(&self, b: &saman::Blocking) -> Option<Frame> {
        let reg = match Register::open(b, &self.cfg.root) {
            Ok(r) => r,
            Err(e) => {
                annall::eline!("sleipnir serve: the disk register: {e}: no inventory");
                return None;
            }
        };
        let artifacts = holdings(b, &self.cfg.root, &reg.items());
        Some(Frame::Inventory { artifacts })
    }

    /// The plan of the user's `reclaim` from the register and the policy now (none when either can't be read), with
    /// HUB_PINS and what HELD says runs here.
    fn reclaim_now(
        &self,
        b: &saman::Blocking,
        hub_pins: Pins,
        held: BTreeSet<String>,
    ) -> Vec<fplan::Evict> {
        let root = &self.cfg.root;
        let (Ok(reg), Ok(df)) = (Register::open(b, root), self.platform.df(b, root)) else {
            return Vec::new();
        };
        let live = live_ids(b, root, &hub_pins, held);
        let pins = plan_pins(b, root, &hub_pins, live);
        reclaim_plan(
            &self.rates(b, &reg).entries(reg.kept()),
            &pins,
            &self.disk_policy_for(b, df.total),
            epoch_s(),
        )
    }

    /// Why a pass for REG's items is due, if it is: a share is a reason only when an item of its class may go, with what
    /// the hub's PINS keep and what HELD says runs here.
    fn why_due(
        &self,
        b: &saman::Blocking,
        reg: &Register,
        policy: &DiskPolicy,
        df: Df,
        pins: &Pins,
        held: BTreeSet<String>,
    ) -> Option<fpass::Why> {
        let root = &self.cfg.root;
        let pins = plan_pins(b, root, pins, live_ids(b, root, pins, held));
        let now = epoch_s();
        fpass::why_due(&self.real_items(b, reg), policy, df, 0, &|i| {
            fpass::may_go(i, now, &pins.active, &pins.queued, policy)
        })
    }

    /// An event's reads, on the guard class: the items whose size is not known are read (a job ended in them, they are
    /// new), then why a pass is due, if it is. An error: the register or the disk could not be read, or the sizes that were read
    /// are not on record.
    fn event_read(
        &self,
        b: &saman::Blocking,
        pins: &Pins,
        held: BTreeSet<String>,
    ) -> villa::Result<EventRead> {
        let root = &self.cfg.root;
        let (mut reg, df) = (Register::open(b, root)?, self.platform.df(b, root)?);
        let policy = self.pass_policy(b, df.total);
        let measured = reg.try_measure(b, Duration::from_secs(policy.measure_budget_s))?;
        Ok(EventRead {
            why: self.why_due(b, &reg, &policy, df, pins, held),
            measured,
            // an event that read nothing owes no other: what is left has an event of its own
            more: measured > 0 && !reg.unread().is_empty(),
        })
    }

    /// The `committed` frame of SPEC's artifact build, which passed with RESULT (none: SPEC builds no artifact).
    pub(super) fn committed_of(
        &self,
        b2: &saman::Blocking,
        spec: &forseti::JobSpec,
        result: &serde_json::Value,
    ) -> Option<Frame> {
        let b = spec.derived.build.as_ref()?;
        Some(committed(
            b2,
            &self.cfg.root,
            &spec.project,
            spec.role,
            &b.kind,
            &b.key,
            job_cost(result).unwrap_or(0.0),
        ))
    }

    /// The attempt in DIR (job SPEC's) joins the register as a job folder, at admission, before its folder is made (R1):
    /// an error refuses the offer.
    pub(super) fn register_job(
        &self,
        b: &saman::Blocking,
        dir: &Path,
        spec: &forseti::JobSpec,
    ) -> villa::Result<()> {
        let Ok(rel) = dir.strip_prefix(&self.cfg.root) else {
            return Ok(());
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
            shared: 0,
            family: None,
            sizing: Default::default(),
            trust: key.trust,
        };
        Register::open(b, &self.cfg.root).and_then(|mut r| r.add(b, item, rel))
    }

    /// Instance N of the slot family job SPEC runs on joins the register (or is used again), at its start.
    pub(super) fn register_slot(&self, b: &saman::Blocking, spec: &forseti::JobSpec, n: u32) {
        let key = SlotFamily::of(spec);
        // the lease added the entry before the checkout; this is the use
        let id = format!("slot:{}", key.instance_id(n));
        let used = Register::open(b, &self.cfg.root)
            .and_then(|mut r| r.transition(b, &id, Change::Used, epoch_s()).map(|_| ()));
        super::note("the disk register", used);
    }

    /// How many instances a slot family may have here: what the free disk above `clean-below` holds at the p95 sizes
    /// the register measured ([`slot::slot_limit`]), at most the runner's `max_slots`.
    pub(super) fn slot_limit(&self, b: &saman::Blocking) -> u32 {
        let free = self.platform.df(b, &self.cfg.root).map_or(0, |d| d.avail);
        let floor = self.disk_policy(b).clean_below;
        let (slot_p95, build_p95) = Register::open(b, &self.cfg.root).map_or((0, 0), |r| {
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
    /// The attempt ended: the register reads the sizes of all that it wrote in again at this event.
    pub(super) fn measured_gib(&self, b: &saman::Blocking, dir: &Path, meta: &Meta) -> u64 {
        let own = blocks_bytes(b, dir);
        let build = meta.slot.as_ref().map_or(0, |sid| {
            blocks_bytes(b, &self.cfg.root.join("slots-target").join(sid))
        });
        let ids = written_in(&self.cfg.root, dir, meta);
        let marked = Register::open(b, &self.cfg.root).and_then(|mut reg| {
            reg.wrote(b, &ids)?;
            // the folder was used until now
            reg.transition(b, &ids[0], Change::Used, epoch_s())
        });
        super::note("the disk register", marked.map(|_| ()));
        gib(own + build)
    }
}

/// The register's ids of what the attempt in DIR (META's) writes in, but for its parts: its job folder first, its slot and build
/// dir, and the caches it mounts, over their budget or not.
fn written_in(root: &Path, dir: &Path, meta: &Meta) -> Vec<String> {
    let rel = dir.strip_prefix(root).unwrap_or(dir);
    let mut out = vec![rel.display().to_string()];
    if let Some(sid) = &meta.slot {
        out.extend([format!("slot:{sid}"), format!("build:{sid}")]);
    }
    let who = format!("{}.{}", meta.r.job, meta.r.attempt);
    out.extend(crate::sync::cache::mounted_item_ids(&meta.spec, &who));
    out
}

/// What is in use now in ROOT: HELD (what the live attempts hold, [`Serve::live_held`]) and what the hub's PINS say is
/// active (an active image artifact's podman image with it, read from its folder).
pub(super) fn live_ids(
    b: &saman::Blocking,
    root: &Path,
    pins: &Pins,
    held: BTreeSet<String>,
) -> BTreeSet<String> {
    let mut out = pass_pins(b, root, pins).active;
    out.extend(held);
    out
}

/// What a disk guard pass is given by the loop.
struct GuardIn {
    /// The hub's order (its number, its removals); none: the plan for the register now.
    order: Option<(u64, Vec<fplan::Evict>)>,
    /// Nothing runs here.
    idle: bool,
    /// What the live attempts hold ([`Serve::live_held`]).
    held: BTreeSet<String>,
    /// The hub's last pins.
    pins: Pins,
    /// The loop's events, on a live link: the hub hears `evicting` before the first removal. None: driven by hand.
    events: Option<std::sync::mpsc::Sender<Event>>,
    /// The free-space check's clock started the pass, not an event: the quota is not enforced by it.
    clock: bool,
    /// Only what no job's event takes goes ([`fpass::Why::Upkeep`]).
    upkeep: bool,
    /// The IO full share of the last closed window of `serve`'s look (none: no pressure, or no window yet).
    io: Option<f64>,
    /// The next closed windows' IO full shares, while the pass runs ([`Serve::pace_looked`] sends them).
    looks: std::sync::mpsc::Receiver<Option<f64>>,
}

/// The pace's look on a pass's thread (R3): WAIT none gives IO, the last window's share, at once; `Some(d)` waits for
/// the next closed window on LOOKS, at most D. At D the pass asks `serve` for one more read on REREAD (a pressure that
/// falls sends no event) and gives IO again. With LOOKS gone (`serve` ended) there is no pressure: the slice goes.
fn pace_look(
    b: &saman::Blocking,
    io: &mut Option<f64>,
    looks: &std::sync::mpsc::Receiver<Option<f64>>,
    reread: Option<&std::sync::mpsc::Sender<Event>>,
    wait: Option<Duration>,
) -> Option<f64> {
    let Some(d) = wait else {
        return *io;
    };
    // timer: deadline — the pace's re-read time (one window, `pace-max` at most): a falling pressure sends no event
    match saman::recv_timeout(b, looks, d) {
        Ok(v) => *io = v,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            if reread.is_some_and(|tx| tx.send(Event::Pressure).is_err()) {
                tracing::debug!("the disk guard's re-read came after serve ended");
            }
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => *io = None,
    }
    *io
}

/// The step of the first removal of PLAN and the bytes its removals free ([`forseti::disk::freed::freed`]: the one bytes
/// rule), ITEMS being the register now. Step 0: the plan removes nothing.
pub(super) fn freeing_of(plan: &[fplan::Evict], items: &[DiskItem]) -> (u8, u64) {
    let Some(first) = plan.first() else {
        return (0, 0);
    };
    let ids: BTreeSet<&str> = plan.iter().map(|e| e.id.as_str()).collect();
    (first.step, forseti::disk::freed::freed(items, &ids))
}

/// What a pass did: for the hub's order NUMBER, the removals DONE, and the `evicting` items a pass driven by hand
/// kept for the loop to send.
struct GuardOut {
    number: Option<u64>,
    done: Vec<Evicted>,
    going: Vec<sg::Going>,
    /// The quota the pass could not meet: nothing was removed for it, and the biggest item that stays is named.
    short: Option<fplan::Shortfall>,
    /// The pass judged the budgets (an event's pass, not the clock's and not the hub's order, with every size read): `short`
    /// none then means met.
    quota_planned: bool,
    /// [`resized`] by the pass.
    resized: bool,
}

/// What the free-space check read: the disk (none when `df` failed), why a pass is due (none: no reason), and whether MORE
/// sizes are to read.
struct TimerRead {
    df: Option<Df>,
    why: Option<fpass::Why>,
    more: bool,
}

/// What an event read: why a pass is due (none: no reason), how many sizes it read, and whether MORE are to read.
struct EventRead {
    why: Option<fpass::Why>,
    measured: usize,
    more: bool,
}

/// Whether a step owes a disk event: the sizes that are not read were BEFORE and are AFTER now. It made sizes unknown (a
/// removal does it to the items that shared files with the removed one), or it took the last one, so the total is known now.
/// A step that changed neither owes none: the event would come back for ever.
pub(super) fn resized(before: &BTreeSet<String>, after: &BTreeSet<String>) -> bool {
    !after.is_subset(before) || (after.is_empty() && !before.is_empty())
}

impl Ctx {
    /// The free-space check's reads: `df`, the register reconciled with the folder and sized (a bounded walk).
    fn guard_read(&self, b: &saman::Blocking, pins: &Pins, held: BTreeSet<String>) -> TimerRead {
        let root = &self.cfg.root;
        let df = self.platform.df(b, root).ok();
        let (mut why, mut more) = (None, false);
        if let Ok(mut reg) = Register::open(b, root) {
            for rel in reg.reconcile(b) {
                annall::eline!(
                    "sleipnir serve: the disk register doesn't know {}: reported, kept",
                    rel.display()
                );
            }
            // the folders that vanished leave the register in `reconcile`; the sizes still unread are read now, within the
            // policy's `disk.measure-budget` (the built-in policy's when `df` failed)
            let policy = self.pass_policy(b, df.as_ref().map_or(0, |d| d.total));
            let measured = reg.measure(b, Duration::from_secs(policy.measure_budget_s));
            more = measured > 0 && !reg.unread().is_empty();
            if let Some(df) = df {
                why = self.why_due(b, &reg, &policy, df, pins, held);
            }
        }
        TimerRead { df, why, more }
    }

    /// [`resized`] of the register now, whose unread sizes were BEFORE.
    fn resized_since(&self, b: &saman::Blocking, before: &BTreeSet<String>) -> bool {
        Register::open(b, &self.cfg.root).is_ok_and(|reg| resized(before, &reg.unread()))
    }

    /// One pass: G's order, or the plan for the register now, carried out. None: nothing to do, or the register or
    /// the disk can't be read.
    fn guard(&self, b: &saman::Blocking, g: GuardIn) -> Option<GuardOut> {
        let GuardIn {
            order,
            idle,
            held,
            pins: hub_pins,
            events,
            clock,
            upkeep,
            mut io,
            looks,
        } = g;
        let root = self.cfg.root.clone();
        let live = live_ids(b, &root, &hub_pins, held);
        // the rates stay for the whole pass: the disk shows a removal late
        let before = Register::open(b, &root)
            .ok()
            .map(|r| (self.volumes(b, &r), r.items(), r.folders(), r.unread()));
        let (volumes, counts, paths, unread) = before.unwrap_or_default();
        let rates = Rates::of(&counts, &self.settling.settled(volumes.clone()));
        let items = rates.items(counts);
        let (number, plan, policy, short, judged) = match order {
            Some((n, p)) => (Some(n), p, self.disk_policy(b), None, false),
            None => {
                let (plan, policy, short, judged) =
                    self.plan(b, &hub_pins, &live, (idle, clock, upkeep), &rates)?;
                (None, plan, policy, short, judged)
            }
        };
        if plan.is_empty() && number.is_none() {
            // nothing goes; a quota that no removal can meet is still told, once, by the loop
            let resized = self.resized_since(b, &unread);
            return (short.is_some() || resized).then(|| GuardOut {
                number: None,
                done: vec![],
                going: vec![],
                quota_planned: !clock && short.is_some(),
                short,
                resized,
            });
        }
        let quota_planned = !clock && !upkeep && number.is_none() && judged;
        let planned = plan_pins(b, &root, &hub_pins, BTreeSet::new());
        let mut going: Vec<sg::Going> = vec![];
        // the pace's look: the IO pressure of `serve`'s one look, never a pressure file read here (R3)
        let reread = events.clone();
        let mut look =
            |wait: Option<Duration>| pace_look(b, &mut io, &looks, reread.as_ref(), wait);
        let done = match events {
            Some(tx) => {
                // the loop learns what the pass frees before the first removal: an offer that waits names it
                let (step, bytes) = freeing_of(&plan, &items);
                if tx.send(Event::Freeing { step, bytes }).is_err() {
                    tracing::debug!("the disk guard's plan came after serve ended");
                }
                // the hub hears which artifacts go before the first removal: the loop sends it in order
                let mut evicting = |items: &[sg::Going]| {
                    let f = Frame::Evicting {
                        items: items.to_vec(),
                    };
                    if tx.send(Event::Telemetry(f)).is_err() {
                        tracing::debug!("the disk guard's evicting came after serve ended");
                    }
                };
                run_pass(
                    b,
                    &root,
                    &plan,
                    (&live, &planned),
                    &mut evicting,
                    &mut sg::Means {
                        b,
                        df: &mut || self.platform.df(b, &root).map_err(statvfs_error),
                        look: &mut look,
                        policy: &policy,
                        rates: &rates,
                        log: &mut log_outcome,
                    },
                )
            }
            None => run_pass(
                b,
                &root,
                &plan,
                (&live, &planned),
                &mut |items: &[sg::Going]| going.extend_from_slice(items),
                &mut sg::Means {
                    b,
                    df: &mut || self.platform.df(b, &root).map_err(statvfs_error),
                    look: &mut look,
                    policy: &policy,
                    rates: &rates,
                    log: &mut log_outcome,
                },
            ),
        };
        let gone: BTreeSet<&str> = done
            .iter()
            .filter(|e| e.refused.is_none())
            .map(|e| e.id.as_str())
            .collect();
        if !gone.is_empty() {
            let after = self.platform.volumes(b, &root, &paths);
            self.settling.removed(&volumes, &after, &items, &gone);
        }
        if done.is_empty() && !plan.is_empty() {
            annall::eline!(
                "sleipnir serve: a disk pass planned {} removal(s) and made none: its floor or the quota was met before",
                plan.len()
            );
        }
        let resized = self.resized_since(b, &unread);
        Some(GuardOut {
            number,
            done,
            going,
            short,
            quota_planned,
            resized,
        })
    }

    /// The plan for the register now with the real sizes by RATES, the policy it was made under, the quota it could not
    /// meet, and whether every size was read, so that the budgets were judged (LIVE: what is in use now; IDLE: nothing runs
    /// here; CLOCK: the free-space check's timer started the pass, so the quota is not planned: it counts drgnx's own bytes
    /// only, which change by events, and an event starts its pass). None when the register or the disk can't be read.
    fn plan(
        &self,
        b2: &saman::Blocking,
        hub_pins: &Pins,
        live: &BTreeSet<String>,
        (idle, clock, upkeep): (bool, bool, bool),
        rates: &Rates,
    ) -> Option<(
        Vec<fplan::Evict>,
        DiskPolicy,
        Option<fplan::Shortfall>,
        bool,
    )> {
        let root = &self.cfg.root;
        let mut reg = Register::open(b2, root).ok()?;
        // the quota counts what the register holds: an entry whose folders are gone holds nothing, and no item that is
        // there may go for its bytes
        reg.forget_gone(b2);
        let df = self.platform.df(b2, root).ok()?;
        let mut policy = self.pass_policy(b2, df.total);
        if clock {
            policy.quota = None;
        }
        // what slots left under `slots-target/` from before is registered idle and goes at the next pass
        if let Err(e) = outputs::register_legacy_targets(b2, &mut reg, epoch_s()) {
            annall::eline!("sleipnir serve: the legacy build dirs: {e}");
        }
        // the runner bundles and the telemetry day files are items too (spec §12)
        let bundles = super::cleanup::bundles(b2, root);
        super::note(
            "the disk register",
            super::cleanup::register_bundles(b2, &mut reg, &bundles),
        );
        super::note(
            "the disk register",
            super::telemetry_store::Store::at(&root.join("telemetry"))
                .register_days(b2, &mut reg)
                .map(|_| ()),
        );
        // a running attempt's folder is active; an uncollected one a queued job's pin, for `keep-uncollected`
        let folders = super::attempts::scan(b2, root, &|u| self.platform.active(b2, u));
        let (running, uncollected) = job_folder_holds(root, &folders, policy.keep_uncollected_s);
        let keep_newest = policy.kind(ItemKind::Version).keep_newest.unwrap_or(1);
        let old = old_bundles(&self.bundle, &bundles, &folders, keep_newest);
        let pass = Pass {
            df: Df {
                total: df.total,
                avail: df.avail,
            },
            trash_pending: 0,
            idle,
            now: epoch_s(),
        };
        let mut pins = plan_pins(b2, root, hub_pins, live.clone());
        pins.active.extend(running);
        pins.queued.extend(uncollected);
        let items = rates.items(reg.items());
        // the parts of a superseded toolchain go before any other item, and a job keeps the caches of its role
        let parts = crate::sync::results::worth(reg.results(), &pins);
        pins.dead.extend(parts.dead);
        pins.latest.extend(parts.latest);
        pins.roles.extend(parts.roles);
        pins.cache_roles.extend(items.iter().filter_map(|i| {
            crate::sync::cache::role_of_id(&i.id).map(|role| (i.id.clone(), role))
        }));
        // a part that a job needs or a build writes on is never taken: a new build waits before that
        let spare = reg.results().spare();
        pins.active.extend(
            reg.results()
                .parts()
                .difference(&spare)
                .map(|p| crate::sync::results::item_id(&p.0)),
        );
        // a bundle that does not go by `versions_to_drop` (the one serve runs from, a newer one, a held one, the
        // newest older one) is never taken, not even at the stop floor
        pins.active.extend(
            bundles
                .iter()
                .filter(|b| !old.contains(&b.name))
                .map(|b| format!("version:{}", b.name)),
        );
        // an upkeep pass takes only what no job's event takes: at `serve`'s start the hub's pins are not heard yet
        let (mut plan, mut short) = match upkeep {
            true => (vec![], None),
            false => sg::plan_pass_noted(&reg, &policy, &pass, &pins, rates),
        };
        // room for a waiting job that no removal can make costs nothing: the pass then goes by the policy alone
        let room = self.disk_wanted_mib.map_or(0, |mib| mib << 20);
        if !upkeep && pass.df.avail + freeing_of(&plan, &items).1 < room {
            let own = self.disk_policy_for(b2, df.total);
            policy.clean_below = own.clean_below;
            policy.clean_to = own.clean_to;
            (plan, short) = sg::plan_pass_noted(&reg, &policy, &pass, &pins, rates);
        }
        plan.extend(old.iter().map(|name| fplan::Evict {
            id: format!("version:{name}"),
            step: 0,
            why: fplan::Why::Ordered("an older runner bundle".into()),
            score: None,
            rule: "disk.kinds.version.keep-newest".into(),
        }));
        let legacy: Vec<fplan::Evict> = reg
            .items()
            .iter()
            .filter(|i| i.kind == ItemKind::BuildDir && i.last_used == 0)
            .filter(|i| !plan.iter().any(|e| e.id == i.id))
            .map(|i| fplan::Evict {
                id: i.id.clone(),
                step: 0,
                why: fplan::Why::Ordered("a build dir from before the output pool".into()),
                score: None,
                rule: "legacy".into(),
            })
            .collect();
        plan.extend(legacy);
        // a telemetry day past max-age goes also while jobs run (the age step takes it on an idle runner only): no job
        // reads it
        if let Some(max) = policy.kind(ItemKind::Telemetry).max_age_s {
            let days: Vec<fplan::Evict> = reg
                .items()
                .iter()
                .filter(|i| i.kind == ItemKind::Telemetry)
                .filter(|i| pass.now.saturating_sub(i.last_used) >= max)
                .filter(|i| !plan.iter().any(|e| e.id == i.id))
                .map(|i| fplan::Evict {
                    id: i.id.clone(),
                    step: 0,
                    why: fplan::Why::Ordered("a telemetry day past max-age".into()),
                    score: None,
                    rule: "disk.kinds.telemetry.max-age".into(),
                })
                .collect();
            plan.extend(days);
        }
        Some((plan, policy, short, reg.unread().is_empty()))
    }
}

impl<W: Write + 'static> Serve<W> {
    /// What the live attempts hold now: their job folders, their slots and build dirs, the parts of build results that they
    /// read or write, and the caches they mount (with the hub's active pins, [`live_ids`]: what is in use).
    pub(super) fn live_held(&self) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for l in self.live.values() {
            out.extend(written_in(&self.cfg.root, &l.dir, &l.meta));
            // the parts it reads, also after a join: no record names them for it then
            out.extend(l.pool.iter().flat_map(|p| p.items()));
        }
        out
    }

    /// The pins the hub sent: kept, and written down (on the control class) for a `serve` that runs without the hub.
    pub(super) fn pins(&mut self, mut pins: Pins) -> Next {
        pins.learned_at = Some(epoch_s());
        let body = serde_json::to_vec(&pins).unwrap_or_default();
        self.disk.pins = pins;
        let path = self.cfg.root.join(PINS);
        self.call(
            &calls::CONTROL,
            "pins",
            None,
            move |b| {
                super::note(
                    "pins",
                    eitri::replace_file(
                        b,
                        std::path::Path::new(&path),
                        AsRef::<[u8]>::as_ref(&body),
                    ),
                )
            },
            |_, _b, done| {
                if let Err(e) = done {
                    annall::eline!("sleipnir serve: the pins: {e}");
                }
                Next::Go
            },
        )
    }

    /// The hub's order ORDER: IDS removed for WHY, each re-checked first.
    pub(super) fn evict(&mut self, order: u64, ids: Vec<String>, why: String) -> Next {
        let plan = ids
            .into_iter()
            .map(|id| fplan::Evict {
                id,
                step: 0,
                why: fplan::Why::Ordered(why.clone()),
                score: None,
                rule: "reclaim".into(),
            })
            .collect();
        self.guard_pass(Some((order, plan)), fpass::Why::Order { number: order })
    }

    /// The hub's policy POLICY (of hash HASH): kept in the register, across restarts, and the next pass runs by it.
    pub(super) fn disk_policy_frame(&mut self, hash: &str, policy: &DiskPolicy) -> Next {
        // a policy whose hash is not the one the frame names was damaged on the way: it is not kept
        if policy.hash != hash {
            annall::eline!(
                "sleipnir serve: a disk policy of another hash than its frame's: not kept"
            );
            return Next::Go;
        }
        let (root, policy) = (self.cfg.root.clone(), policy.clone());
        self.call(
            &calls::CONTROL,
            "disk-policy",
            None,
            move |b| {
                super::note(
                    "the disk policy",
                    Register::open(b, &root).and_then(|mut r| r.set_policy(b, &policy)),
                )
            },
            |s, _b, done| {
                if let Err(e) = done {
                    annall::eline!("sleipnir serve: the disk policy: {e}");
                    return Next::Go;
                }
                // the next pass runs by it: a policy that makes the disk over budget starts one now
                s.disk_event()
            },
        )
    }

    /// The user's `reclaim` (spec §6.2): planned here from the register and the policy, answered as `reclaimed`; unless
    /// DRY_RUN, the plan is carried out as the order's pass.
    pub(super) fn reclaim(&mut self, order: u64, dry_run: bool) -> Next {
        let (ctx, hub_pins, held) = (self.ctx(), self.disk.pins.clone(), self.live_held());
        self.call(
            &calls::PROBE,
            "reclaim",
            None,
            move |b| ctx.reclaim_now(b, hub_pins, held),
            move |s, _b, done| {
                let plan = match done {
                    Ok(p) => p,
                    Err(e) => {
                        annall::eline!("sleipnir serve: the reclaim plan: {e}");
                        Vec::new()
                    }
                };
                let again = Frame::Reclaimed {
                    order,
                    plan: plan.clone(),
                };
                if s.send(&again) == Next::Stop {
                    return Next::Stop;
                }
                if dry_run || plan.is_empty() {
                    return Next::Go;
                }
                s.guard_pass(Some((order, plan)), fpass::Why::Order { number: order })
            },
        )
    }

    /// A job waits for this runner's disk: an offer that it refused, or one that the hub holds and does not offer.
    pub(super) fn disk_waited(&self) -> bool {
        self.link.disk_waiting() || self.disk.wanted_mib.is_some()
    }

    /// The hub holds jobs off this runner for its disk, and the first of them starts at FREE_MIB free (none: it holds none).
    /// The hub reads the room that this runner said last, so the runner looks at the disk for it: now and at each check.
    pub(super) fn disk_wanted(&mut self, free_mib: Option<u64>) -> Next {
        if self.disk.wanted_mib == free_mib {
            return Next::Go;
        }
        self.disk.wanted_mib = free_mib;
        if free_mib.is_none() {
            return Next::Go;
        }
        self.disk.check_soon();
        self.disk_event()
    }

    /// The free-space check is due (spec §6.3): a job or an offer waits for disk, no pass runs, and the interval the last
    /// check set has passed since the last pass. A runner with no disk wait has no disk timer: free space changed by a writer
    /// outside drgnx is read at the next offer, which asks the disk afresh.
    pub(super) fn disk_check_due(&self) -> bool {
        // timer: peer-may-vanish: a writer outside drgnx fills the disk with no notice, no event says it, and only a job or
        // an offer that waits for disk has a reason to look; with none waiting there is no timer
        self.disk_waited()
            && !self.disk.pass.running()
            && self
                .disk
                .next_check
                .is_some_and(|every| self.disk.last_pass.elapsed() >= every)
    }

    /// One step of the pass entity ([`fpass::step`] is its one writer): a refused step is logged and changes nothing.
    fn pass_step(&mut self, e: fpass::Event) {
        match fpass::step(&self.disk.pass, &e) {
            Ok(next) => self.disk.pass = next,
            Err(err) => annall::eline!("sleipnir serve: the disk pass: {err}"),
        }
    }

    /// An event that may need a pass (spec §6.3: a job's end, an offer refused for disk, a new policy): the items whose size
    /// is not known are read (their own event), then a pass runs when [`fpass::why_due`] gives a reason. A read that ends at
    /// its time (`disk.measure-budget`) owes the next one.
    pub(super) fn disk_event(&mut self) -> Next {
        if self.disk.pass.running() || self.running("disk-event") {
            self.disk.event_owed = true;
            return Next::Go;
        }
        self.disk.event_owed = false;
        let (ctx, pins, held) = (self.ctx(), self.disk.pins.clone(), self.live_held());
        self.call(
            &calls::GUARD,
            "disk-event",
            None,
            move |b| ctx.event_read(b, &pins, held),
            |s, _b, read| match read.and_then(|r| r) {
                Ok(EventRead {
                    why,
                    measured,
                    more,
                }) => {
                    s.disk.sized_owed |= measured > 0;
                    // the same event goes on until every size is read: only then a limit can be judged
                    s.disk.event_owed |= more;
                    let runs = s.disk.pass.running();
                    // a pass started meanwhile: it may not take what this reason is for (an upkeep or order's pass)
                    s.disk.event_owed |= why.is_some() && runs;
                    let next = match why {
                        Some(why) if !runs => s.guard_pass(None, why),
                        // a size that was read is a change the hub hears whole: once, at the event's last turn (a pass ends with
                        // a report of its own)
                        _ if !more && !runs && (s.disk.sized_owed || s.health_owed) => {
                            s.disk_report()
                        }
                        _ => Next::Go,
                    };
                    match next {
                        Next::Go => s.owed_event(),
                        stop => stop,
                    }
                }
                Err(e) => {
                    annall::eline!("sleipnir serve: the disk event: {e}");
                    // the class refused it, or the register or the disk could not be read or written: it stays owed, and the
                    // end of the guard's next call serves it. At once it would fail again, and for ever. An order that waits
                    // is such a call, and it may be the only one that comes.
                    s.disk.event_owed = true;
                    if s.health_owed && s.disk_report() == Next::Stop {
                        return Next::Stop;
                    }
                    s.owed_order()
                }
            },
        )
    }

    /// The first order that waits, when no pass runs.
    fn owed_order(&mut self) -> Next {
        if self.disk.pass.running() || self.disk.pending.is_empty() {
            return Next::Go;
        }
        let next = self.disk.pending.remove(0);
        let number = next.0;
        self.guard_pass(Some(next), fpass::Why::Order { number })
    }

    /// What waited while a pass or another event's reads ran, when no pass runs now: the first order, else the event.
    pub(super) fn owed_event(&mut self) -> Next {
        if self.disk.pass.running() || !self.disk.pending.is_empty() {
            return self.owed_order();
        }
        match self.disk.event_owed {
            true => self.disk_event(),
            false => Next::Go,
        }
    }

    /// The free-space check (for writers outside drgnx), while a job or an offer waits for disk: the register reconciled
    /// with the folder and its unread sizes read (bounded), a pass if the reads give a reason, a report; the next check's
    /// interval set by the fill rate since the last. The reads run on the guard class ([`Ctx::guard_read`]).
    pub(super) fn guard_timer(&mut self) -> Next {
        self.disk.last_pass = Instant::now();
        if self.running("guard-timer") {
            return Next::Go;
        }
        let (ctx, pins, held) = (self.ctx(), self.disk.pins.clone(), self.live_held());
        self.call(
            &calls::GUARD,
            "guard-timer",
            None,
            move |b| {
                let read = ctx.guard_read(b, &pins, held);
                let policy = read.df.map(|df| ctx.pass_policy(b, df.total));
                (read, policy)
            },
            |s, _b, done| match done {
                Ok((read, policy)) => match s.guard_timed(read, policy) {
                    Next::Go => s.owed_event(),
                    stop => stop,
                },
                Err(e) => {
                    annall::eline!("sleipnir serve: the free-space check: {e}");
                    Next::Go
                }
            },
        )
    }

    /// The free-space check read READ (POLICY: the disk's, when `df` answered): the next check's interval, then a
    /// pass when the read gives a reason (the owner's quota is no reason for a clock: only an event that changes drgnx's own
    /// bytes starts a pass for it), and a report.
    fn guard_timed(&mut self, read: TimerRead, policy: Option<DiskPolicy>) -> Next {
        // a job that the hub holds goes by the room that the hub heard: it hears the one of this read
        self.ready_due = true;
        self.disk.event_owed |= read.more;
        if let (Some(df), Some(policy)) = (read.df, policy) {
            let rate = self.disk.last_free.and_then(|(at, free)| {
                let s = at.elapsed().as_secs_f64();
                (s > 0.0).then(|| (free as f64 - df.avail as f64) / s)
            });
            self.disk.last_free = Some((Instant::now(), df.avail));
            self.disk.next_check = check_interval(policy.check, df.avail, policy.clean_below, rate);
        }
        if let Some(
            why @ (fpass::Why::Floor { .. } | fpass::Why::Clean { .. } | fpass::Why::Budget { .. }),
        ) = read.why
        {
            return self.guard_pass_by(None, true, why);
        }
        self.disk_report()
    }

    /// A pass for what no job's event takes: old runner bundles, build folders from before the output pool, and
    /// telemetry days past `max-age`. A pass that runs now planned with them; an order's pass leaves them to the next.
    pub(super) fn upkeep_pass(&mut self) -> Next {
        self.guard_pass(None, fpass::Why::Upkeep)
    }

    /// A new telemetry day's file was opened: the days past `max-age` go.
    pub(super) fn telemetry_day(&mut self) -> Next {
        self.upkeep_pass()
    }

    /// A pass for the register now, as a test starts it.
    #[cfg(test)]
    pub(super) fn guard_pass_now(&mut self) -> Next {
        self.guard_pass(None, fpass::Why::Clean { free: 0, clean: 0 })
    }

    /// One pass: ORDER's evictions, or the plan for the register now, for reason WHY, on the guard class
    /// ([`Ctx::guard`]); one at a time, and an order that comes meanwhile waits for it.
    pub(super) fn guard_pass(
        &mut self,
        order: Option<(u64, Vec<fplan::Evict>)>,
        why: fpass::Why,
    ) -> Next {
        self.guard_pass_by(order, false, why)
    }

    /// [`Self::guard_pass`]; CLOCK: the free-space check's timer started it, not an event (the quota is then not
    /// enforced: only an event that changes drgnx's own bytes starts a pass for it).
    fn guard_pass_by(
        &mut self,
        order: Option<(u64, Vec<fplan::Evict>)>,
        clock: bool,
        why: fpass::Why,
    ) -> Next {
        if self.disk.pass.running() {
            if let Some(o) = order {
                self.disk.pending.push(o);
            }
            return Next::Go;
        }
        let again = order.clone();
        let (looks_tx, looks) = std::sync::mpsc::channel();
        self.disk.looks = Some(looks_tx);
        let g = GuardIn {
            order,
            idle: self.live.is_empty(),
            held: self.live_held(),
            pins: self.disk.pins.clone(),
            events: self.events.clone(),
            clock,
            upkeep: why == fpass::Why::Upkeep,
            io: self.io_pct(),
            looks,
        };
        let ctx = self.ctx();
        self.pass_step(fpass::Event::Start(why));
        self.call(
            &calls::GUARD,
            "guard",
            None,
            move |b| ctx.guard(b, g),
            |s, _b, done| match done {
                Ok(Some(g)) => {
                    s.disk.event_owed |= g.resized;
                    s.quota_short(g.short, g.quota_planned);
                    if !g.going.is_empty()
                        && s.send(&Frame::Evicting { items: g.going }) == Next::Stop
                    {
                        return Next::Stop;
                    }
                    if s.guarded(g.number, g.done) == Next::Stop {
                        return Next::Stop;
                    }
                    // a part that went takes its results with it: the hub starts no job from them
                    s.results_held()
                }
                Ok(None) => s.guard_idle(),
                Err(e) => {
                    annall::eline!("sleipnir serve: the disk guard: {e}");
                    match e.kind() {
                        villa::Kind::Unavailable => s.guard_refused(again),
                        _ => s.guard_idle(),
                    }
                }
            },
        )
    }

    /// A pass that planned the quota (PLANNED) found a budget (the quota, a kind's `max`, `total`) unmet by what may go
    /// (SHORT), or every budget met (none): kept for the `disk` report, and said once per holder on the log, never repeated
    /// by each event's pass. No live item was removed for it: what a job needs next stays.
    fn quota_short(&mut self, short: Option<fplan::Shortfall>, planned: bool) {
        if !planned {
            return;
        }
        let holder = |s: &Option<fplan::Shortfall>| {
            s.as_ref()
                .and_then(|s| s.holder.as_ref())
                .map(|h| h.id.clone())
        };
        let told = holder(&self.disk.short) == holder(&short) && self.disk.short.is_some();
        if let Some(s) = &short
            && !told
        {
            let (name, bytes, why) = s
                .holder
                .as_ref()
                .map_or((String::new(), 0, "nothing holds one"), |h| {
                    (h.id.clone(), h.bytes, h.by.words())
                });
            let family = s
                .holder
                .as_ref()
                .and_then(|h| h.family.as_deref())
                .map_or(String::new(), |f| format!(", of the clone family {f}"));
            let pool = s.pool.as_ref().map_or(String::new(), |f| {
                format!(
                    " The biggest part of a build result is {} ({:.1} GB).",
                    f.id,
                    f.bytes as f64 / 1e9
                )
            });
            annall::eline!(
                "sleipnir serve: the disk guard cannot get under {}: {:.1} GB stay over it although everything that may go \
                 would go; it removed no live item for it. The biggest item that stays is {name} ({:.1} GB{family}; {why}).{pool}",
                s.budget.words(),
                s.over as f64 / 1e9,
                bytes as f64 / 1e9
            );
        }
        self.disk.short = short;
    }

    /// The IO full share of the controller's last look, percent; none where no pressure file was read.
    pub(super) fn io_pct(&self) -> Option<f64> {
        self.link.last.as_ref().filter(|l| l.psi).map(|l| {
            l.pressure
                .pct
                .get(&forseti::control::Signal::IoFullSystem)
                .copied()
                .unwrap_or(0.0)
        })
    }

    /// The look closed a window (FRESH): a running pass hears its IO full share, the event its pace waits for (R3).
    pub(super) fn pace_looked(&mut self, fresh: bool) {
        if !fresh {
            return;
        }
        let io = self.io_pct();
        if let Some(tx) = &self.disk.looks
            && tx.send(io).is_err()
        {
            // the pass ended between its last wait and this window: its end drops the channel too
            self.disk.looks = None;
        }
    }

    /// The running pass says what it frees (its first step, the bytes): the pass is `Freeing`.
    pub(super) fn freeing(&mut self, step: u8, bytes: u64) {
        self.pass_step(fpass::Event::Planned { step, bytes });
    }

    /// No pass runs now: an order that waited runs next.
    fn guard_idle(&mut self) -> Next {
        self.disk.looks = None;
        // a pass that planned nothing ends from `Planning`, one that failed from `Freeing` too; none runs after `guarded`
        match self.disk.pass {
            fpass::PassState::Planning { .. } => self.pass_step(fpass::Event::Nothing),
            fpass::PassState::Freeing { .. } => self.pass_step(fpass::Event::Ended),
            fpass::PassState::Idle => {}
        }
        // every pass ends here, also one that planned nothing: the one report of what a pass leaves
        if self.disk_report() == Next::Stop {
            return Next::Stop;
        }
        self.owed_event()
    }

    /// The guard's class was full, so the pass did not run: ORDER waits in front of the others, and a pass that had none owes
    /// its event. The end of the class's next call starts it ([`Self::owed_event`]): at once it would be refused again.
    fn guard_refused(&mut self, order: Option<(u64, Vec<fplan::Evict>)>) -> Next {
        self.disk.looks = None;
        self.pass_step(fpass::Event::Nothing);
        match order {
            Some(o) => self.disk.pending.insert(0, o),
            None => self.disk.event_owed = true,
        }
        Next::Go
    }

    /// A pass ended with DONE (for the hub's order NUMBER): the hub hears what went and what stayed, and the disk now;
    /// an order that waited runs next.
    pub(super) fn guarded(&mut self, number: Option<u64>, done: Vec<Evicted>) -> Next {
        self.disk.looks = None;
        self.pass_step(fpass::Event::Ended);
        self.disk.last_pass = Instant::now();
        // the room that the removals made ends the hub's hold of a job
        self.ready_due |= !done.is_empty();
        for e in done.iter().filter(|e| e.refused.is_none()) {
            self.mark(&e.id, "evicted", &e.why.text());
        }
        if (number.is_some() || !done.is_empty())
            && self.send(&Frame::Evicted {
                order: number,
                done,
            }) == Next::Stop
        {
            return Next::Stop;
        }
        self.guard_idle()
    }

    /// The `inventory` frame, at hello: every artifact this runner holds, whole (the hub's presence is the runner's word).
    /// A register that can't be read says nothing: a torn register is never an empty inventory.
    pub(super) fn inventory(&mut self) -> Next {
        let ctx = self.ctx();
        self.call(
            &calls::PROBE,
            "inventory",
            None,
            move |b| ctx.inventory(b),
            |s, _b, done| match done {
                Ok(Some(f)) => s.send(&f),
                Ok(None) => Next::Go,
                Err(e) => {
                    annall::eline!("sleipnir serve: the inventory: {e}");
                    Next::Go
                }
            },
        )
    }

    /// The `disk` frame: the disk now and every item the register holds (none sent before a hello).
    pub(super) fn disk_report(&mut self) -> Next {
        if !self.hello {
            return Next::Go;
        }
        self.disk.sized_owed = false;
        let ctx = self.ctx();
        let probe = !self.disk.pass.running();
        let costs = self.disk.pins.costs.clone();
        let (held, stuck) = (self.live_held(), self.results.stuck.clone());
        self.call(
            &calls::PROBE,
            "disk-report",
            None,
            move |b| ctx.disk_read(b, probe, &costs, &held, &stuck),
            |s, _b, done| match done {
                Ok(Some(read)) => {
                    let report = s.disk_now(read);
                    s.send(&Frame::Disk(Box::new(report)))
                }
                Ok(None) => Next::Go,
                Err(e) => {
                    annall::eline!("sleipnir serve: the disk report: {e}");
                    Next::Go
                }
            },
        )
    }

    /// The report of what READ found: the whole item set.
    fn disk_now(&self, read: DiskRead) -> DiskReport {
        let DiskRead {
            items,
            counted,
            df,
            quota,
            fs,
            storage,
            policy,
            round,
            policy_hash,
            role,
            states,
            values,
            foreign,
            stuck,
        } = read;
        let ours = forseti::disk::freed::ours(&items);
        DiskReport {
            free: df.avail,
            total: df.total,
            ours,
            counted,
            quota,
            // the runner folder's file system is the first reading
            btrfs_unallocated: fs
                .first()
                .and_then(|f| f.btrfs.as_ref())
                .map(|b| b.unallocated),
            classes: classes(&items, epoch_s(), &self.disk.pins, &policy),
            // the whole set, every time: the hub replaces what it had
            items,
            fs,
            ephemeral: storage.ephemeral,
            hosted: storage.hosted,
            round,
            policy_hash,
            role: Some(role),
            states,
            values,
            foreign,
            stuck,
            quota_short: self.disk.short.as_ref().map(|s| forseti::disk::QuotaShort {
                budget: s.budget,
                pool: s.pool.clone(),
                over: s.over,
                holder: s.holder.as_ref().map(|h| h.id.clone()).unwrap_or_default(),
                holder_bytes: s.holder.as_ref().map_or(0, |h| h.bytes),
                held_by: s.holder.as_ref().map(|h| h.by).unwrap_or_default(),
                family: s.holder.as_ref().and_then(|h| h.family.clone()),
            }),
        }
    }
}

/// A `statvfs` that failed, as the guard's `df` reports it.
fn statvfs_error(e: std::io::Error) -> villa::Error {
    villa::Error::io(format!("statvfs: {e}"))
}

/// The log line of one outcome of the disk guard.
fn log_outcome(e: &Evicted) {
    match &e.refused {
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
    }
}

/// PLAN carried out on ROOT's register with M, LIVE kept. The hub hears the artifacts that go first (EVICTING,
/// artifact placement spec §7.2), and the pins it sent meanwhile (`pins.json`, which the loop writes at each `pins`)
/// are read again at each removal.
fn run_pass(
    b: &saman::Blocking,
    root: &Path,
    plan: &[fplan::Evict],
    (live, planned): (&BTreeSet<String>, &PlanPins),
    evicting: &mut dyn FnMut(&[sg::Going]),
    m: &mut sg::Means<'_>,
) -> Vec<Evicted> {
    let Ok(mut reg) = Register::open(b, root) else {
        return vec![];
    };
    let read = || {
        let pins: Pins =
            eitri::read_string(b, std::path::Path::new(&root.join(PINS)), eitri::SMALL_FILE)
                .ok()
                .and_then(|t| serde_json::from_str(&t).ok())
                .unwrap_or_default();
        plan_pins(b, root, &pins, BTreeSet::new())
    };
    // only a pin the hub added after the plan (PLANNED: the pins it was made with) refuses a planned removal (a queued
    // pin the plan took at the stop floor goes)
    let added = || {
        let now = read();
        PlanPins {
            active: now.active.difference(&planned.active).cloned().collect(),
            queued: now.queued.difference(&planned.queued).cloned().collect(),
            user: now.user.difference(&planned.user).cloned().collect(),
            ..Default::default()
        }
    };
    let mut told = sg::Told {
        live: &|id| in_use(live, id),
        pins: &added,
        evicting,
    };
    sg::carry_out_told(b, &mut reg, plan, &mut told, m)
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
            shared: 0,
            family: None,
            sizing: Default::default(),
            trust: JobTrust::Private,
        }
    }

    // [D] tmpfs root (the 7 red fixture rows, 2026-11-30; artifact placement spec §12): the inventory names each
    // artifact's project and variant, read from its register id, so the hub keeps one project's artifact apart from
    // another's of the same key; and its kind and content digest, which the hub checks against the artifact's; other
    // items are no artifacts
    #[test]
    fn the_inventory_names_each_artifacts_project() {
        saman::entry(|b| {
            use crate::artifact::store::{Store, content_digest};
            use forseti::artifact::Variant;
            let t = tempfile::tempdir().unwrap();
            let mut reg = Register::open(b, t.path()).unwrap();
            let k = ArtifactKey("a".repeat(64));
            let store = Store::at(t.path());
            let mut dirs = vec![];
            for (project, variant, kind) in [
                ("pold", Variant::Gate, "command"),
                ("pnew", Variant::Any, "fetch"),
            ] {
                let part = store
                    .begin(b, project, variant, kind, &k)
                    .unwrap()
                    .part()
                    .unwrap();
                eitri::replace_file(b, &part.path().join("f"), project.as_bytes()).unwrap();
                dirs.push(part.commit(b, &mut reg, 1).unwrap());
            }
            eitri::fs::create_dir_all(b, t.path().join("jobs/x1")).unwrap();
            reg.add(
                b,
                item("jobs/x1".into(), ItemKind::JobFolder),
                Path::new("jobs/x1"),
            )
            .unwrap();
            let held = holdings(b, t.path(), &reg.items());
            let named: Vec<(&str, &str, Variant, &str, &str)> = held
                .iter()
                .map(|h| {
                    (
                        h.project.as_str(),
                        h.key.as_str(),
                        h.variant,
                        h.kind.as_str(),
                        h.digest.as_str(),
                    )
                })
                .collect();
            let (d0, d1) = (
                content_digest(b, &dirs[0]).unwrap(),
                content_digest(b, &dirs[1]).unwrap(),
            );
            assert!(!d0.is_empty() && d0 != d1, "{d0:?} {d1:?}");
            let mut want = vec![
                ("pold", k.0.as_str(), Variant::Gate, "command", d0.as_str()),
                ("pnew", k.0.as_str(), Variant::Any, "fetch", d1.as_str()),
            ];
            want.sort();
            let mut named = named;
            named.sort();
            assert_eq!(named, want);
        })
        .unwrap();
    }

    // [D] tmpfs root (placement spec §7.2, §7.3): an image artifact whose record names podman's image `36ed…` is pinned
    // by a queued job; its `image:36ed…` item is pinned with it, and a quota pass keeps both while it takes the cache
    #[test]
    fn a_pinned_image_artifact_pins_its_podman_image() {
        saman::entry(|b| {
            use crate::artifact::image::{RECORD, Recorded};
            use crate::artifact::store::Store;
            let t = tempfile::tempdir().unwrap();
            let mut reg = Register::open(b, t.path()).unwrap();
            let k = ArtifactKey("e".repeat(64));
            let image_id = format!("36ed{}", "0".repeat(60));
            let part = Store::at(t.path())
                .begin(b, "p", forseti::artifact::Variant::Gate, "image", &k)
                .unwrap()
                .part()
                .unwrap();
            let rec = Recorded {
                id: image_id.clone(),
                source: "built".into(),
                reference: None,
            };
            eitri::replace_file(
                b,
                Path::new(&part.path().join(RECORD)),
                AsRef::<[u8]>::as_ref(&serde_json::to_vec(&rec).unwrap()),
            )
            .unwrap();
            part.commit(b, &mut reg, 0).unwrap();
            reg.add(
                b,
                sg::image_item(&image_id, "localhost/p-image", "p", 0),
                Path::new(""),
            )
            .unwrap();
            let art = forseti::artifact::item_id(forseti::artifact::Variant::Gate, "p", &k);
            let pinned: BTreeSet<String> = [art.clone(), "artifact:gate:p:nokey".into()].into();
            assert_eq!(
                image_pins(b, t.path(), &pinned),
                BTreeSet::from([format!("image:{image_id}")])
            );
            eitri::fs::create_dir_all(b, t.path().join("cache/c")).unwrap();
            reg.add(
                b,
                DiskItem {
                    bytes: 50 * sg::GB,
                    ..item("cache:c".into(), ItemKind::Cache)
                },
                Path::new("cache/c"),
            )
            .unwrap();
            // a quota is judged when every size is read, the one of the new artifact too
            assert!(reg.measure(b, Duration::from_secs(60)) > 0);
            assert!(reg.unread().is_empty());
            let pins = Pins {
                pinned,
                ..Pins::default()
            };
            // a quota that the cache alone meets (an unmet one takes no live item)
            let quota = DiskPolicy {
                quota: Some(GB),
                ..builtin(1000 * GB)
            };
            let pass = Pass {
                df: Df {
                    total: 1000 * GB,
                    avail: 900 * GB,
                },
                trash_pending: 0,
                idle: false,
                now: 10 * 86_400,
            };
            let plan = sg::plan_pass(
                &reg,
                &quota,
                &pass,
                &plan_pins(b, t.path(), &pins, BTreeSet::new()),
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
                pass_pins(b, t.path(), &active)
                    .active
                    .contains(&format!("image:{image_id}"))
            );
        })
        .unwrap();
    }

    // [D] pure (`runner pin` on a part of a result, fault 4): the hub's `user` pins reach the plan as the user's, and what a queued
    // job needs stays a queued pin; over the quota neither goes
    #[test]
    fn the_runner_plans_the_users_pin_apart_from_a_queued_one() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let mut reg = Register::open(b, t.path()).unwrap();
            for id in ["output:usr", "output:que"] {
                let dir = format!("out/{}", &id[7..]);
                eitri::fs::create_dir_all(b, t.path().join(&dir)).unwrap();
                reg.add(
                    b,
                    DiskItem {
                        bytes: 50 * sg::GB,
                        ..item(id.into(), ItemKind::Output)
                    },
                    Path::new(&dir),
                )
                .unwrap();
            }
            let pins = Pins {
                pinned: ["output:usr".to_string(), "output:que".to_string()].into(),
                user: ["output:usr".to_string()].into(),
                ..Pins::default()
            };
            let planned = plan_pins(b, t.path(), &pins, BTreeSet::new());
            assert_eq!(planned.user, ["output:usr".to_string()].into());
            assert_eq!(planned.queued, ["output:que".to_string()].into());
            // both folders are held (a user's pin, a queued one): over the quota neither goes, the shortfall is told
            let quota = DiskPolicy {
                quota: Some(50 * GB),
                ..builtin(1000 * GB)
            };
            let pass = Pass {
                df: Df {
                    total: 1000 * GB,
                    avail: 900 * GB,
                },
                trash_pending: 0,
                idle: false,
                now: 10 * 86_400,
            };
            let plan = sg::plan_pass(&reg, &quota, &pass, &planned);
            let ids: Vec<&str> = plan.iter().map(|e| e.id.as_str()).collect();
            assert!(
                !ids.contains(&"output:usr"),
                "the quota took a user's pin: {ids:?}"
            );
            assert!(
                !ids.contains(&"output:que"),
                "the quota took a queued pin: {ids:?}"
            );
        })
        .unwrap();
    }

    // [D] pure (the disk plan review of 2026-12-20, option B): the measured costs the hub sends with its pins reach the plan
    // as they are: the runner keeps no copy of its own
    #[test]
    fn the_hubs_measured_costs_reach_the_plan() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let pins = Pins {
                costs: [("artifact:gate:p:k".to_string(), 1200)].into(),
                ..Pins::default()
            };
            let planned = plan_pins(b, t.path(), &pins, BTreeSet::new());
            assert_eq!(planned.costs, pins.costs);
        })
        .unwrap();
    }

    // [D] pure (spec §6.2): the runner plans a `reclaim` from its own register: what is not in use, not pinned, not
    // unknown, not a `never` kind and unused for its kind's `min-age`; each says it was named by the user's reclaim
    #[test]
    fn the_runner_plans_a_reclaim_from_its_register() {
        const NOW: u64 = 100 * 86_400;
        let entry = |id: &str, kind: ItemKind, age: u64| forseti::disk::value::Entry {
            item: DiskItem {
                last_used: NOW - age,
                created: NOW - age,
                bytes: GB,
                ..item(id.into(), kind)
            },
            cost_s: None,
            uses: 1.0,
            decayed_at: NOW - age,
        };
        let items = vec![
            entry("cache:old", ItemKind::Cache, 30 * 86_400),
            entry("cache:fresh", ItemKind::Cache, 60),
            entry("build:busy", ItemKind::BuildDir, 30 * 86_400),
            entry("build:queued", ItemKind::BuildDir, 30 * 86_400),
            entry("unknown:x", ItemKind::Unknown, 30 * 86_400),
            entry("records:b1", ItemKind::RecordsBackup, 30 * 86_400),
        ];
        let pins = PlanPins {
            active: ["build:busy".to_string()].into(),
            queued: ["build:queued".to_string()].into(),
            ..Default::default()
        };
        let mut policy = builtin(500 * GB);
        let cache = forseti::disk::policy::KindPolicy {
            max_age_s: Some(7 * 86_400),
            ..policy.kind(ItemKind::Cache)
        };
        policy.kinds.insert(ItemKind::Cache, cache);
        let plan = reclaim_plan(&items, &pins, &policy, NOW);
        assert_eq!(
            plan.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            ["cache:old"]
        );
        assert_eq!(plan[0].why, fplan::Why::Ordered("reclaim".into()));
        assert_eq!(plan[0].rule, "reclaim");
    }

    // [D] pure (the desktop, 2026-12-22: a `reclaim` with only `disk.kinds.output.max-age = 1m` removed 69 artifacts and
    // 14 slots, every item not pinned) A `reclaim` takes only what is past its kind's `max-age`, as the guide says: an old
    // output goes, a young one stays, and a kind with no `max-age` (an artifact here) is never taken, however old.
    #[test]
    fn a_reclaim_takes_only_what_is_past_its_kinds_max_age() {
        const NOW: u64 = 100 * 86_400;
        let entry = |id: &str, kind: ItemKind, age: u64| forseti::disk::value::Entry {
            item: DiskItem {
                last_used: NOW - age,
                created: NOW - age,
                bytes: GB,
                ..item(id.into(), kind)
            },
            cost_s: None,
            uses: 1.0,
            decayed_at: NOW - age,
        };
        let items = vec![
            entry("output:old", ItemKind::Output, 3600),
            entry("output:young", ItemKind::Output, 30),
            entry("artifact:old", ItemKind::Artifact, 30 * 86_400),
        ];
        let mut policy = builtin(500 * GB);
        let output = forseti::disk::policy::KindPolicy {
            max_age_s: Some(60),
            min_age_s: 0,
            ..policy.kind(ItemKind::Output)
        };
        policy.kinds.insert(ItemKind::Output, output);
        let artifact = forseti::disk::policy::KindPolicy {
            max_age_s: None,
            min_age_s: 0,
            ..policy.kind(ItemKind::Artifact)
        };
        policy.kinds.insert(ItemKind::Artifact, artifact);
        let plan = reclaim_plan(&items, &PlanPins::default(), &policy, NOW);
        assert_eq!(
            plan.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            ["output:old"]
        );
    }

    // [D] pure (spec §5.5): the wait text of a job that waits on the disk guard comes from the pass's plan: the step of
    // its first removal and the bytes of the items it removes (an item the plan does not name adds nothing); an empty
    // plan says step 0
    #[test]
    fn the_guard_names_its_step_and_what_it_frees() {
        let evict = |id: &str, step: u8| fplan::Evict {
            id: id.into(),
            step,
            why: fplan::Why::Step(step),
            score: None,
            rule: "disk.clean-below".into(),
        };
        let sized = |id: &str, bytes: u64| DiskItem {
            bytes,
            ..item(id.into(), ItemKind::Cache)
        };
        let items = [sized("a", 3 * GB), sized("b", 4 * GB), sized("c", 100 * GB)];
        let plan = [evict("b", 3), evict("a", 5)];
        assert_eq!(freeing_of(&plan, &items), (3, 7 * GB));
        assert_eq!(freeing_of(&[], &items), (0, 0));
    }

    // [D] tmpfs root, the fake machine (spec §5.5): a pass on a live link tells the loop its step and the bytes it
    // frees before its first removal (`Event::Freeing`), the loop's pass is `Freeing` with them, and an offer that comes while
    // the pass runs is not refused for it (F5: a pass that runs holds no job)
    #[test]
    fn an_offer_during_a_pass_is_not_held_by_it() {
        use hofr::{Frame, FrameReader, JobRef, Nonce};
        struct Sink(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
        impl Write for Sink {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                saman::lock(&self.0).extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let root = d.path().join("root");
            let out = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let cfg = crate::serve::Config {
                root: root.clone(),
                prefix: "t".into(),
                hub_id: "hubA".into(),
                name: "fake".into(),
                watchdog: None,
                allow: Default::default(),
                io_pct: None,
                island: None,
                features: vec![],
                exe: None,
                light: false,
            };
            let fake = super::super::platform::fake::Fake::new(d.path().join("run"));
            let mut s = Serve::with_platform(b, cfg, Sink(out.clone()), Box::new(fake)).unwrap();
            eitri::fs::create_dir_all(b, root.join("caches/big")).unwrap();
            let mut reg = Register::open(b, &root).unwrap();
            reg.add(
                b,
                DiskItem {
                    bytes: 3 * GB,
                    ..item("cache:big".into(), ItemKind::Cache)
                },
                Path::new("caches/big"),
            )
            .unwrap();
            drop(reg);
            // the pass, on a live link: it tells the loop before it removes anything
            let (tx, rx) = std::sync::mpsc::channel();
            let plan = vec![fplan::Evict {
                id: "cache:big".into(),
                step: 3,
                why: fplan::Why::Step(3),
                score: None,
                rule: "disk.clean-below".into(),
            }];
            let pass = GuardIn {
                order: Some((1, plan)),
                idle: true,
                held: BTreeSet::new(),
                pins: Pins::default(),
                events: Some(tx),
                clock: false,
                upkeep: false,
                io: None,
                looks: std::sync::mpsc::channel().1,
            };
            drop(s.ctx().guard(b, pass));
            let (step, bytes) = rx
                .try_iter()
                .find_map(|e| match e {
                    Event::Freeing { step, bytes } => Some((step, bytes)),
                    _ => None,
                })
                .expect("the pass sent no `freeing` event");
            assert_eq!((step, bytes), (3, 3 * GB));
            // the loop takes it: the pass is `Freeing` with its reason, and an offer that comes while it runs is not held by it
            s.disk.pass = fpass::PassState::Planning {
                why: fpass::Why::Order { number: 1 },
            };
            s.freeing(step, bytes);
            assert_eq!(
                s.disk.pass,
                fpass::PassState::Freeing {
                    why: fpass::Why::Order { number: 1 },
                    step: 3,
                    planned_bytes: 3 * GB
                }
            );
            let r = JobRef {
                job: "j1".into(),
                attempt: 1,
                nonce: Nonce([1; 16]),
            };
            s.offer(
                r,
                super::super::tests_spec(),
                forseti::Priority::P3,
                None,
                String::new(),
                Default::default(),
            );
            let sent = saman::lock(&out).clone();
            let mut frames = FrameReader::new(std::io::BufReader::new(std::io::Cursor::new(sent)));
            let mut refused = None;
            while let Ok(Some(f)) = frames.read() {
                if let Frame::Refuse { reason, .. } = f {
                    refused = Some(reason);
                }
            }
            assert_eq!(refused, None, "no refusal: a pass that runs holds nothing");
        })
        .unwrap();
    }

    // [D] tmpfs root, the fake machine: a report read while a pass removes items does not ask podman for the image
    // store's figures (the probe adds disk load to the pass); one read when no pass runs does
    #[test]
    fn a_report_read_during_a_pass_does_not_probe_the_image_store() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let cfg = crate::serve::Config {
                root: d.path().join("root"),
                prefix: "t".into(),
                hub_id: "hubA".into(),
                name: "fake".into(),
                watchdog: None,
                allow: Default::default(),
                io_pct: None,
                island: None,
                features: vec![],
                exe: None,
                light: false,
            };
            let fake = super::super::platform::fake::Fake::new(d.path().join("run"));
            let calls = fake.calls.clone();
            let s = Serve::with_platform(b, cfg, std::io::sink(), Box::new(fake)).unwrap();
            let (none, held, stuck) = (BTreeMap::new(), BTreeSet::new(), Default::default());
            let read = |probe| s.ctx().disk_read(b, probe, &none, &held, &stuck);
            assert!(read(false).is_some());
            assert_eq!(saman::lock(&calls).podman_dfs, 0);
            assert!(read(true).is_some());
            assert_eq!(saman::lock(&calls).podman_dfs, 1);
        })
        .unwrap();
    }

    // [D] pure over a temp folder (spec §8): what other programs hold is listed, the user's report paths sized within the
    // time budget, and the rest of the disk is "other programs". Nothing here is an item: the plan takes entries, which
    // `Foreign` is not, so no entry of it is ever planned; the bytes drgnx keeps are what its items say.
    #[test]
    fn foreign_entries_are_listed_and_never_planned() {
        saman::entry(foreign_entries_body).unwrap();
    }

    fn foreign_entries_body(b: &saman::Blocking) {
        let json = r#"[
            {"Type":"Images","Total":4,"Active":1,"RawSize":3221225472,"Reclaimable":"2.1GB (65%)","RawReclaimable":2147483648},
            {"Type":"Containers","Total":0,"Active":0,"RawSize":0,"RawReclaimable":0},
            {"Type":"Local Volumes","Total":1,"Active":0,"RawSize":1048576,"RawReclaimable":1048576}
        ]"#;
        let got = podman_foreign(json);
        assert_eq!(got.len(), 2, "a kind with no bytes is left out: {got:?}");
        assert_eq!(got[0].bytes, 3_221_225_472);
        assert!(got[0].what.starts_with("podman images"), "{}", got[0].what);
        assert!(
            got[0].what.contains("podman image prune"),
            "{}",
            got[0].what
        );
        assert_eq!(got[1].bytes, 1_048_576);
        assert!(
            got[1].what.contains("podman volume prune"),
            "{}",
            got[1].what
        );
        assert!(podman_foreign("not json").is_empty());
        // the user's paths
        let d = tempfile::tempdir().unwrap();
        let there = d.path().join("builder");
        eitri::fs::create_dir_all(b, &there).unwrap();
        eitri::replace_file(b, &there.join("big"), &vec![1u8; 64 * 1024]).unwrap();
        let missing = d.path().join("missing");
        let paths = [there.clone(), missing];
        let sized = paths_foreign(b, &paths, &|| false);
        assert_eq!(sized.len(), 1, "{sized:?}");
        assert_eq!(sized[0].what, there.display().to_string());
        assert!(sized[0].bytes >= 64 * 1024, "{}", sized[0].bytes);
        let cut = paths_foreign(b, &paths, &|| true);
        assert_eq!(cut.len(), 1);
        assert!(
            cut[0].what.ends_with("(not read to its end)"),
            "{}",
            cut[0].what
        );
        // the rest: 1000 total, 300 free, 400 ours, 100 foreign: 200 are other programs
        let all = with_the_rest(
            vec![forseti::disk::Foreign {
                what: "podman images".into(),
                bytes: 100,
            }],
            1000,
            300,
            400,
        );
        assert_eq!(all.len(), 2, "{all:?}");
        assert_eq!(all[1].what, "other programs");
        assert_eq!(all[1].bytes, 200);
        // nothing is left over: no entry
        assert_eq!(with_the_rest(vec![], 1000, 600, 400).len(), 0);
    }

    // [D] pure (spec §6.2): a report's round grows with each report and a restarted runner starts above its last
    // (the time in milliseconds is the floor); a clock that went back never lowers it
    #[test]
    fn the_round_grows_across_restarts() {
        assert_eq!(next_round(0, 5_000), 5_000);
        assert_eq!(next_round(5_000, 5_000), 5_001);
        assert_eq!(next_round(7_000, 5_000), 7_001);
        assert_eq!(next_round(7_000, 9_000), 9_000);
    }

    const GB: u64 = 1_000_000_000;

    // [D] tmpfs root (R4): the policy's first check sets the timer at the runner's start, its measure budget how many
    // new items one look sizes (one at least), and its foreign budget how far a report reads the report paths
    #[test]
    fn the_free_space_timer_and_its_budgets_are_the_policys() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let root = d.path().join("root");
            let user = d.path().join("user-folder");
            eitri::fs::create_dir_all(b, &user).unwrap();
            eitri::fs::write(b, user.join("f"), "x").unwrap();
            let mut reg = Register::open(b, &root).unwrap();
            let p = DiskPolicy {
                first_check_s: 7,
                measure_budget_s: 0,
                foreign_budget_s: 0,
                report_paths: vec![user.display().to_string()],
                ..builtin(500 * GB)
            };
            reg.set_policy(b, &p).unwrap();
            for n in ["a", "b"] {
                let rel = format!("caches/{n}");
                eitri::fs::create_dir_all(b, root.join(&rel)).unwrap();
                reg.add(
                    b,
                    DiskItem {
                        sizing: forseti::disk::freed::Sizing::Measuring,
                        ..item(format!("cache:{n}"), ItemKind::Cache)
                    },
                    Path::new(&rel),
                )
                .unwrap();
            }
            drop(reg);
            let cfg = crate::serve::Config {
                root: root.clone(),
                prefix: "t".into(),
                hub_id: "hubA".into(),
                name: "fake".into(),
                watchdog: None,
                allow: Default::default(),
                io_pct: None,
                island: None,
                features: vec![],
                exe: None,
                light: false,
            };
            let fake = super::super::platform::fake::Fake::new(d.path().join("run"));
            let s = Serve::with_platform(b, cfg, std::io::sink(), Box::new(fake)).unwrap();
            assert_eq!(s.disk.next_check, Some(Duration::from_secs(7)));
            let event = s.ctx().event_read(b, &Pins::default(), BTreeSet::new());
            let measured = event.unwrap().measured;
            assert_eq!(measured, 1, "a budget of 0 sizes one item, not both");
            let held = BTreeSet::new();
            let read = s
                .ctx()
                .disk_read(b, false, &BTreeMap::new(), &held, &Default::default())
                .unwrap();
            assert!(
                read.foreign
                    .iter()
                    .any(|f| f.what.ends_with("(not read to its end)")),
                "{:?}",
                read.foreign
            );
        })
        .unwrap();
    }

    fn builtin(total: u64) -> DiskPolicy {
        forseti::disk::policy::resolve(
            total,
            forseti::MachineRole::Dedicated,
            &Default::default(),
            Default::default(),
        )
        .0
    }

    fn df(avail: u64) -> forseti::disk::plan::Df {
        forseti::disk::plan::Df {
            total: 500 * GB,
            avail,
        }
    }

    // [D] pure (runner disk spec §6.3): a job's end starts a pass when a class is over its budget or the disk is under
    // `clean-below` (with an admission's need added); with the disk free and every class in budget, none
    #[test]
    fn a_job_end_starts_a_pass_when_a_budget_is_over() {
        let p = builtin(500 * GB);
        let budget = p.budget(ItemKind::Cache);
        assert!(budget > 0);
        let cache = |bytes| DiskItem {
            bytes,
            ..item("cache:c".into(), ItemKind::Cache)
        };
        let free = df(400 * GB);
        assert!(!needs_pass(&[cache(budget / 2)], &p, free, 0));
        assert!(
            needs_pass(&[cache(budget + GB)], &p, free, 0),
            "over its budget"
        );
        assert!(
            needs_pass(&[], &p, df(p.clean_below - 1), 0),
            "under clean-below"
        );
        assert!(
            needs_pass(&[], &p, df(p.clean_below + GB), 2 * GB),
            "the admission's need takes it under"
        );
        // the owner's quota: a write that pushes what drgnx keeps over it starts the pass (an event, not the timer's)
        let mut q = builtin(500 * GB);
        q.quota = Some(budget / 4);
        assert!(
            needs_pass(&[cache(budget / 2)], &q, free, 0),
            "over the quota, in budget"
        );
        q.quota = Some(budget);
        assert!(!needs_pass(&[cache(budget / 2)], &q, free, 0));
    }

    // [D] pure (spec §6.3): `auto` reads the disk at a quarter of the time the fill rate takes to reach `clean-below`,
    // between one and 30 minutes; a disk that does not fill is read every 30 minutes
    #[test]
    fn the_check_interval_follows_the_fill_rate() {
        let low = 40 * GB;
        let secs = |free, rate| {
            check_interval(Check::Auto, free, low, rate).map(|d: Duration| d.as_secs())
        };
        // 80 GB above the floor at 100 MB/s: 800 s to fill, read after 200 s
        assert_eq!(secs(120 * GB, Some(1e8)), Some(200));
        // a fast fill: one minute at least
        assert_eq!(secs(41 * GB, Some(1e10)), Some(60));
        // a slow one, none, or a disk that empties: 30 minutes at most
        assert_eq!(secs(400 * GB, Some(1e3)), Some(1800));
        assert_eq!(secs(400 * GB, None), Some(1800));
        assert_eq!(secs(400 * GB, Some(-5e6)), Some(1800));
        // already under the floor: the shortest
        assert_eq!(secs(30 * GB, Some(1e8)), Some(60));
    }

    // [D] pure (spec §6.3, Q3): `check = "events"` reads no timer; `every` reads its own
    #[test]
    fn check_events_reads_no_timer() {
        assert_eq!(check_interval(Check::Events, GB, 40 * GB, Some(1e9)), None);
        assert_eq!(
            check_interval(Check::Every(600), 400 * GB, 40 * GB, Some(1e9)),
            Some(Duration::from_secs(600))
        );
        assert!(check_interval(Check::Auto, 400 * GB, 40 * GB, None).is_some());
    }

    // [D] tmpfs root (Review Focus 1): a runner that never heard from a hub keeps its disk with the built-in policy for
    // its size, and a pass under the stop floor plans by it; once the hub sends one, that one stands
    #[test]
    fn a_runner_without_a_hub_keeps_the_disk_with_builtin_defaults() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let mut reg = Register::open(b, t.path()).unwrap();
            eitri::fs::create_dir_all(b, t.path().join("jobs/old.1")).unwrap();
            reg.add(
                b,
                DiskItem {
                    bytes: GB,
                    last_used: 1,
                    created: 1,
                    ..item("jobs/old.1".into(), ItemKind::JobFolder)
                },
                Path::new("jobs/old.1"),
            )
            .unwrap();
            let p = reg.policy_or_builtin(500 * GB, forseti::MachineRole::Dedicated);
            assert_eq!(p, builtin(500 * GB));
            let pass = forseti::disk::plan::Pass {
                df: df(p.stop_floor - 1),
                trash_pending: 0,
                idle: false,
                now: 10 * 86_400,
            };
            let plan = sg::plan_pass(&reg, &p, &pass, &Default::default());
            assert_eq!(
                plan.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
                ["jobs/old.1"]
            );
            let hubs = DiskPolicy {
                stop_floor: 33 * GB,
                ..builtin(500 * GB)
            };
            reg.set_policy(b, &hubs).unwrap();
            assert_eq!(
                reg.policy_or_builtin(500 * GB, forseti::MachineRole::Dedicated),
                hubs
            );
        })
        .unwrap();
    }

    // [D] tmpfs root (spec §12): telemetry day files are `telemetry` items made on their day; one past `max-age` (14
    // days) goes at any free space, a newer one stays
    #[test]
    fn telemetry_day_files_go_by_max_age() {
        saman::entry(|b| {
            // 2026-11-01 and 2026-12-01, 00:00 UTC; the pass runs on 2026-12-06
            const NOV1: u64 = 1_793_491_200;
            const DEC1: u64 = 1_796_083_200;
            let t = tempfile::tempdir().unwrap();
            let dir = t.path().join("telemetry");
            eitri::fs::create_dir_all(b, &dir).unwrap();
            for f in ["2026-11-01.bin", "2026-12-01.bin"] {
                eitri::fs::write(b, dir.join(f), "x").unwrap();
            }
            let mut reg = Register::open(b, t.path()).unwrap();
            let n = super::super::telemetry_store::Store::at(&dir)
                .register_days(b, &mut reg)
                .unwrap();
            assert_eq!(n, 2);
            let (old, rel) = reg.get("telemetry:2026-11-01.bin").expect("registered");
            // last used at its day's end
            assert_eq!(
                (old.kind, old.last_used),
                (ItemKind::Telemetry, NOV1 + 86_400)
            );
            assert_eq!(rel, Path::new("telemetry/2026-11-01.bin"));
            reg.measure(b, std::time::Duration::from_secs(60));
            let pass = forseti::disk::plan::Pass {
                df: df(400 * GB),
                trash_pending: 0,
                idle: true,
                now: DEC1 + 5 * 86_400,
            };
            let plan = sg::plan_pass(&reg, &builtin(500 * GB), &pass, &Default::default());
            let ids: Vec<&str> = plan.iter().map(|e| e.id.as_str()).collect();
            assert_eq!(ids, ["telemetry:2026-11-01.bin"]);
            assert_eq!(plan[0].why, forseti::disk::plan::Why::Age);
        })
        .unwrap();
    }

    // [D] tmpfs root (the `git/` mirror kind rule, the manager 2026-12-22: 53 old fixture mirrors stood as `unknown` on
    // the desktop): a `git/<lang>-<hash>` folder that no item names joins as a mirror, never `unknown`, last used at its
    // own time; one that no job used within the mirror kind's max-age is freed by the pass with its reason, a used one
    // stays
    #[test]
    fn a_stray_git_mirror_joins_as_a_mirror_and_goes_by_age() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            for n in ["py-1a2b", "rs-3c4d"] {
                eitri::fs::create_dir_all(b, t.path().join("git").join(n).join("objects")).unwrap();
            }
            let mut reg = Register::open(b, t.path()).unwrap();
            assert!(reg.reconcile(b).is_empty(), "no unknown item");
            let (m, rel) = reg.get("mirror:py-1a2b").expect("a mirror");
            assert_eq!(
                (m.kind, rel),
                (ItemKind::Mirror, std::path::PathBuf::from("git/py-1a2b"))
            );
            let later = m.last_used + 30 * 86_400;
            reg.touch(b, "mirror:rs-3c4d", later).unwrap();
            reg.measure(b, std::time::Duration::from_secs(60));
            let pass = forseti::disk::plan::Pass {
                df: df(400 * GB),
                trash_pending: 0,
                idle: true,
                now: later,
            };
            let plan = sg::plan_pass(&reg, &builtin(500 * GB), &pass, &Default::default());
            let ids: Vec<&str> = plan.iter().map(|e| e.id.as_str()).collect();
            assert_eq!(
                ids,
                ["mirror:py-1a2b"],
                "the unused one goes, the used one stays"
            );
            assert_eq!(plan[0].why, forseti::disk::plan::Why::Age);
        })
        .unwrap();
    }

    // [D] pure (spec §12): of the sidecar's images the current one, every newer one and the newest older one stay;
    // the older ones go, and an image of another name is not one of them
    #[test]
    fn an_old_sidecar_image_goes_by_keep_newest() {
        let px = |hex: &str, created| DiskItem {
            created,
            ..sg::image_item(hex, PX_NAME, "", created)
        };
        let items = vec![
            px("aa", 10),
            px("bb", 20),
            px("cc", 30),
            px("dd", 40),
            px("ee", 50),
            DiskItem {
                created: 5,
                ..sg::image_item("ff", "q.io/other@sha256:00", "p", 5)
            },
        ];
        assert_eq!(old_px(&items, "image:dd"), ["image:aa", "image:bb"]);
        assert!(old_px(&items, "image:aa").is_empty());
        assert!(
            old_px(&items, "image:zz").is_empty(),
            "an unknown current removes nothing"
        );
    }

    // [D] tmpfs root (artifact placement spec §9.1, §6.3): a build's `committed` frame names the project of the job that
    // built it, the variant its kind and role make (a gate's fetch is `any`), the content digest of what it committed,
    // its size and its cost
    #[test]
    fn a_committed_frame_names_the_builds_project() {
        saman::entry(|b| {
            use crate::artifact::store::{Store, content_digest};
            use forseti::artifact::Variant;
            let t = tempfile::tempdir().unwrap();
            let k = ArtifactKey("b".repeat(64));
            let mut reg = Register::open(b, t.path()).unwrap();
            let part = Store::at(t.path())
                .begin(b, "pnew", Variant::Any, "fetch", &k)
                .unwrap()
                .part()
                .unwrap();
            eitri::replace_file(b, &part.path().join("pkg"), "x".repeat(5000).as_bytes()).unwrap();
            let dir = part.commit(b, &mut reg, 1).unwrap();
            assert_eq!(
                committed(
                    b,
                    t.path(),
                    &ProjectId::from("pnew"),
                    Role::Gate,
                    "fetch",
                    &k,
                    12.5
                ),
                Frame::Committed {
                    project: "pnew".into(),
                    key: k.0.clone(),
                    variant: Variant::Any,
                    kind: "fetch".into(),
                    digest: content_digest(b, &dir).unwrap(),
                    bytes: blocks_bytes(b, &dir),
                    cost_s: 12.5,
                }
            );
            assert!(!content_digest(b, &dir).unwrap().is_empty());
        })
        .unwrap();
    }

    // [D] the fake machine (R3 of the control-loops standard: the pace waits on the closed windows of `serve`'s one look,
    // never on a pressure file of its own): a running pass hears each window that closes with its IO full share, a look
    // inside a window sends nothing, a machine with no pressure sends none, and the pass's end drops the channel
    #[test]
    fn a_running_pass_hears_each_closed_window_of_the_look() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let cfg = crate::serve::Config {
                root: d.path().join("root"),
                prefix: "t".into(),
                hub_id: "hubA".into(),
                name: "fake".into(),
                watchdog: None,
                allow: Default::default(),
                io_pct: None,
                island: None,
                features: vec![],
                exe: None,
                light: false,
            };
            let fake = super::super::platform::fake::Fake::new(d.path().join("run"));
            let mut s = Serve::with_platform(b, cfg, Vec::new(), Box::new(fake)).unwrap();
            let (tx, rx) = std::sync::mpsc::channel();
            s.disk.looks = Some(tx);
            let mut p = forseti::control::Pressure::default();
            p.pct.insert(forseti::control::Signal::IoFullSystem, 35.0);
            s.link.last = Some(super::super::control_link::Last {
                pressure: p,
                psi: true,
                ..Default::default()
            });
            s.pace_looked(true);
            assert_eq!(rx.try_recv(), Ok(Some(35.0)));
            s.pace_looked(false);
            assert!(rx.try_recv().is_err(), "a look inside a window closes none");
            if let Some(l) = s.link.last.as_mut() {
                l.psi = false;
            }
            s.pace_looked(true);
            assert_eq!(rx.try_recv(), Ok(None), "no pressure file: no pressure");
            assert!(
                s.guard_idle() == Next::Go,
                "an idle guard keeps the loop going"
            );
            assert!(s.disk.looks.is_none());
            assert_eq!(
                rx.try_recv(),
                Err(std::sync::mpsc::TryRecvError::Disconnected)
            );
        })
        .unwrap();
    }
}
