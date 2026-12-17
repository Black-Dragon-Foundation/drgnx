//! The runner's disk guard (docs/develop/sleipnir.md, "Disk and caches"; runner disk spec §5.3, §6.1, §6.4).
//!
//! It removes only what the disk register ([`super::register`]) holds, never by path pattern. A pass plans with
//! `forseti::disk::plan` over the items at rest (`Kept`), the register's policy ([`plan_pass`]), and carries the plan out
//! ([`carry_out`]). Free space comes from `statvfs` (`df`), never from adding up sizes; steps 1 and 3 re-read it before each removal and stop once their floor is met.
//!
//! A removal re-checks the item first (`live`: a running job, the hub's pins; a slot's locks; a pool folder's hold and
//! its partition's lock) and records every refusal as the item's state. A folder goes in two halves (spec §6.1): the
//! intent is recorded (`Trashed`, with a fresh `trash/<n>`) before any file moves, each of its paths is renamed into that
//! trash folder, and the trash is emptied (`Gone`). A crash between the halves is finished at start ([`restart`]). An
//! image goes by `podman image rm`, never through the trash. Nothing leaves the runner folder and no link is followed:
//! a rename refuses a link in either path, and the trash is emptied by `eitri::remove_tree`. An `unknown` folder is
//! reported and kept; an image the register doesn't hold (one we didn't pull) is never removed.

use std::collections::BTreeSet;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use forseti::disk::plan::{self as fplan, Pass, PlanPins};
use forseti::disk::policy::DiskPolicy;
use forseti::disk::state::{Event, ItemState, RestartStep, on_restart};
use forseti::disk::{DiskItem, ItemKind, names};

pub use forseti::disk::plan::Df;
pub use forseti::disk::{Evicted, Pins, Why};

use super::register::{Change, Register, epoch_s};
use super::slot::{Held, Locks, SlotPaths};
use super::{Result, refused};

/// A gigabyte, as the floors and quotas count it.
pub const GB: u64 = 1_000_000_000;

/// `statvfs` of `path`.
pub fn df(_b: &saman::Blocking, path: &Path) -> io::Result<Df> {
    let s = rustix::fs::statvfs(path)?;
    Ok(Df {
        total: s.f_blocks * s.f_frsize,
        avail: s.f_bavail * s.f_frsize,
    })
}

/// The plan of one pass over REG's items at rest (`Kept`) under POLICY with PINS: `forseti`'s six steps
/// (runner disk spec §5.3). A clone family counts by what its removal frees.
///
/// A cache its tool keeps at its share (`size-env`) that is still over twice that share (`budget_bytes`) goes whole at
/// step 4, between jobs: the tool did not keep it.
pub fn plan_pass(
    reg: &Register,
    policy: &DiskPolicy,
    pass: &Pass,
    pins: &PlanPins,
) -> Vec<fplan::Evict> {
    plan_pass_noted(reg, policy, pass, pins).0
}

/// [`plan_pass`], and the quota's [`fplan::Shortfall`] when the items that may go cannot meet it (the plan then takes
/// nothing for the quota).
pub fn plan_pass_noted(
    reg: &Register,
    policy: &DiskPolicy,
    pass: &Pass,
    pins: &PlanPins,
) -> (Vec<fplan::Evict>, Option<fplan::Shortfall>) {
    let items = reg.kept();
    let (mut out, short) = fplan::plan_noted(pass, &items, pins, policy);
    if !pass.idle {
        return (out, short);
    }
    for e in &items {
        if out.len() >= policy.max_removals as usize {
            break;
        }
        let i = &e.item;
        let twice_over = i.kind == ItemKind::Cache
            && i.budget_bytes
                .is_some_and(|b| i.bytes > b.saturating_mul(2));
        let young = pass.now.saturating_sub(i.last_used) < policy.kind(i.kind).min_age_s;
        let pinned = [&pins.active, &pins.queued, &pins.newest, &pins.user]
            .iter()
            .any(|set| names(set, &i.id));
        if twice_over && !young && !pinned && !out.iter().any(|x| x.id == i.id) {
            out.push(fplan::Evict {
                id: i.id.clone(),
                step: 4,
                why: fplan::Why::Budget(ItemKind::Cache),
                score: None,
                rule: "disk.kinds.cache.size-env".into(),
            });
        }
    }
    (out, short)
}

/// The wire's reason for W (the `evicted` frame still carries the old words: the hub's view moves in W3).
pub fn wire_why(w: &fplan::Why) -> Why {
    match w {
        fplan::Why::Step(_) => Why::Floor,
        fplan::Why::Quota => Why::Quota,
        fplan::Why::Budget(ItemKind::Cache) => Why::CacheBudget,
        fplan::Why::Ordered(why) => Why::Ordered(why.clone()),
        fplan::Why::Folder(rule, why) => Why::Folder {
            rule: *rule,
            why: Box::new(wire_why(why)),
        },
        other => Why::Ordered(other.text()),
    }
}

/// The free-space floor a removal of STEP stops at: the stop floor for step 1, `F_high` for step 3; none for the others
/// (they do not count free space).
fn floor_of(step: u8, policy: &DiskPolicy) -> Option<u64> {
    match step {
        1 => Some(policy.stop_floor),
        3 => Some(policy.clean_to),
        _ => None,
    }
}

/// What a pass reads and tells while it carries a plan out: the caller's blocking token B (a removal is file and podman
/// work), DF and IO_FULL10 (the disk's free space and IO stall, read again at each removal), the POLICY, and LOG, which
/// takes each outcome. A function at the argument limit carries the token in its context.
pub struct Means<'a> {
    pub b: &'a saman::Blocking,
    pub df: &'a mut dyn FnMut() -> villa::Result<Df>,
    pub io_full10: &'a mut dyn FnMut() -> f64,
    pub policy: &'a DiskPolicy,
    pub log: &'a mut dyn FnMut(&Evicted),
}

/// Carries out PLAN on REG's runner folder with M (runner disk spec §6.1). Steps 1 and 3 re-read M's `df` (plus the
/// trash not yet emptied) before each removal and stop once their floor is met; steps 4 to 6 wait while M's
/// `io_full10` is above `pace-io`, at most `pace-max`. Each item is re-checked first: one not in the register, an
/// `unknown` one, one LIVE names, one whose lock a job holds or one behind a link is kept, `Refuse` recorded. A folder
/// goes into trash ([`trash`]) and is emptied ([`empty`]); an image goes by podman. Every outcome goes to M's `log` and
/// is returned.
pub fn carry_out(
    b3: &saman::Blocking,
    reg: &mut Register,
    plan: &[fplan::Evict],
    live: &dyn Fn(&str) -> bool,
    m: &mut Means<'_>,
) -> Vec<Evicted> {
    let (b2, policy) = (m.b, m.policy);
    let mut out = Vec::new();
    // the steps whose floor is met: their other removals are skipped
    let mut met: BTreeSet<u8> = BTreeSet::new();
    // the last `df` reading: the next removal's "before", so each removal costs one `statvfs`
    let mut last: Option<Df> = None;
    for e in plan {
        // the quota is read from the register again before each removal for it: an item whose folder was gone leaves the
        // register ([`forget_if_gone`]), and what it held no longer counts, so a quota that is met by now takes nothing more
        if e.step == 2
            && let Some(quota) = policy.quota
            && reg
                .items()
                .iter()
                .filter(|i| i.kind != ItemKind::Unknown)
                .map(|i| i.bytes)
                .sum::<u64>()
                <= quota
        {
            continue;
        }
        if let Some(floor) = floor_of(e.step, policy) {
            if met.contains(&e.step) {
                continue;
            }
            last = last.take().or_else(|| (m.df)().ok());
            if !last.is_some_and(|d| d.avail < floor) {
                met.insert(e.step);
                continue;
            }
        }
        let mut freed = None;
        let mut gone = false;
        let (kind, bytes, refused) = match reg.get(&e.id) {
            None => (
                ItemKind::Unknown,
                0,
                Some("not in the disk register".to_string()),
            ),
            Some((item, _)) if item.kind == ItemKind::Unknown => (
                item.kind,
                item.bytes,
                Some("an unknown folder: kept".to_string()),
            ),
            Some((item, _)) => {
                if (2..=6).contains(&e.step) {
                    pace(m.io_full10, policy);
                }
                let refused = if live(&e.id) {
                    refuse(b3, reg, &e.id, e, "in use");
                    Some("in use".to_string())
                } else if forget_if_gone(b2, reg, &e.id) {
                    // its folder is not there (removed by hand, or by another run): it is removed, with 0 bytes freed, and
                    // no ratio learns from it
                    gone = true;
                    None
                } else {
                    // what the filesystem gives back is the `df` delta around the removal, not the item's measured
                    // size (on btrfs `st_blocks` counts shared extents twice)
                    let before = last.take().or_else(|| (m.df)().ok());
                    // a big tree goes in slices, and the wait for IO pressure of steps 2 to 6 runs between them too
                    let mut between = || {
                        if (2..=6).contains(&e.step) {
                            pace(m.io_full10, policy);
                        }
                    };
                    let mut slicing = Slicing {
                        slice: policy.slice_bytes.max(1),
                        between: Some(&mut between),
                    };
                    match remove_one_sliced(
                        b2,
                        reg,
                        &e.id,
                        e,
                        &|id| remove_image(b2, id),
                        &mut slicing,
                    ) {
                        Ok(()) => {
                            let after = (m.df)().ok();
                            freed = before
                                .zip(after)
                                .map(|(b, a)| a.avail.saturating_sub(b.avail));
                            last = after;
                            None
                        }
                        Err(err) => {
                            last = before;
                            Some(err.to_string())
                        }
                    }
                };
                (item.kind, if gone { 0 } else { item.bytes }, refused)
            }
        };
        let done = Evicted {
            id: e.id.clone(),
            kind,
            bytes,
            why: wire_why(&e.why),
            at: epoch_s(),
            refused,
            freed,
        };
        (m.log)(&done);
        out.push(done);
    }
    out
}

/// Item ID at rest whose every path is gone from the runner folder (a folder removed by hand): it leaves the register, so
/// its recorded bytes stop counting (the register is the one record of what drgnx holds; a copy of a folder that is not
/// there is stale). True when it was forgotten; false for an image, an unknown item, an item not at rest, an item with a
/// path left, or one that cannot be read.
fn forget_if_gone(b: &saman::Blocking, reg: &mut Register, id: &str) -> bool {
    let Some((item, rel)) = reg.get(id) else {
        return false;
    };
    if matches!(item.kind, ItemKind::Image | ItemKind::Unknown) || rel.as_os_str().is_empty() {
        return false;
    }
    if !matches!(
        reg.state(id),
        Some(ItemState::Kept { .. } | ItemState::Doomed { .. })
    ) {
        return false;
    }
    let Ok(paths) = paths_of(&item, &rel) else {
        return false;
    };
    let absent = paths.iter().all(|p| {
        plain(p).is_ok()
            && matches!(
                eitri::fs::symlink_metadata(b, reg.root().join(p)),
                Err(ref e) if e.kind() == io::ErrorKind::NotFound
            )
    });
    if !absent {
        return false;
    }
    let mut forgotten = reg.remove(b, id).is_ok();
    if forgotten
        && item.kind == ItemKind::Slot
        && let Some(sid) = id.strip_prefix("slot:")
    {
        forgotten = reg.remove(b, &format!("build:{sid}")).is_ok();
    }
    forgotten
}

/// An item the guard is about to remove, and why: one entry of the `evicting` frame.
pub type Going = (String, fplan::Why);

/// What the guard tells the hub and reads from it while it carries a plan out (artifact placement spec §7.2).
pub struct Told<'a> {
    /// What the runner holds now (a running job, an export in flight): [`carry_out`]'s LIVE.
    pub live: &'a dyn Fn(&str) -> bool,
    /// The pins the hub added since the plan was made, read again at each removal, so an item the hub pinned after the
    /// plan is kept (a queued pin the plan itself took at the stop floor is not among them).
    pub pins: &'a dyn Fn() -> PlanPins,
    /// Says which artifact items go and why, once, before the first of them is removed (the `evicting` frame).
    pub evicting: &'a mut dyn FnMut(&[Going]),
}

/// [`carry_out`] with M, and the hub is told (TOLD): the plan's artifact items go out in one `evicting` before any
/// removal, and an item that a pin added since the plan names `active` or `queued` is refused at its removal.
pub fn carry_out_told(
    b: &saman::Blocking,
    reg: &mut Register,
    plan: &[fplan::Evict],
    told: &mut Told,
    m: &mut Means<'_>,
) -> Vec<Evicted> {
    let going: Vec<Going> = plan
        .iter()
        .filter(|e| forseti::artifact::parse_item_id(&e.id).is_some())
        .map(|e| (e.id.clone(), e.why.clone()))
        .collect();
    if !going.is_empty() {
        (told.evicting)(&going);
    }
    let (live, pins) = (told.live, told.pins);
    // the pins as they are at the removal: a consumer that entered after the plan keeps its input
    let now_live = |id: &str| {
        live(id) || {
            let p = pins();
            names(&p.active, id) || names(&p.queued, id)
        }
    };
    let mut done = carry_out(b, reg, plan, &now_live, m);
    // the hub's copy of an announced item waits for its answer: one the pass skipped (a floor or the quota met) is kept
    let skipped: Vec<_> = plan
        .iter()
        .filter(|e| going.iter().any(|g| g.0 == e.id) && !done.iter().any(|d| d.id == e.id))
        .map(|e| Evicted {
            id: e.id.clone(),
            kind: reg.get(&e.id).map_or(ItemKind::Unknown, |(i, _)| i.kind),
            bytes: 0,
            why: wire_why(&e.why),
            at: epoch_s(),
            refused: Some("not needed: the floor was met".to_string()),
            freed: None,
        })
        .collect();
    done.extend(skipped);
    done
}

/// Item ID planned for EVICT: `Doomed` (from `Kept`; one already `Doomed` stays). Any other state refuses: a held item
/// is in use, one being made or removed is not the plan's.
fn doom(b: &saman::Blocking, reg: &mut Register, id: &str, evict: &fplan::Evict) -> io::Result<()> {
    match reg.state(id) {
        Some(ItemState::Kept { .. }) => {
            reg.transition(b, id, Change::State(Event::Plan(evict.clone())), epoch_s())
                .map_err(io::Error::other)?;
            Ok(())
        }
        Some(ItemState::Doomed { .. }) => Ok(()),
        Some(s) => Err(io::Error::other(format!(
            "{id} is not at rest: {}",
            s.reason()
        ))),
        None => Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("{id} is not in the disk register"),
        )),
    }
}

/// Item ID is kept for WHY: planned first when it was at rest, then `Refuse` recorded (`Kept`, with the reason).
fn refuse(b: &saman::Blocking, reg: &mut Register, id: &str, evict: &fplan::Evict, why: &str) {
    let r = doom(b, reg, id, evict)
        .map_err(|e| villa::Error::refused(e.to_string()))
        .and_then(|()| reg.transition(b, id, Change::State(Event::Refuse(why.into())), epoch_s()));
    if let Err(e) = r {
        tracing::warn!(id, error = %e, "the disk register: a refusal is not recorded");
    }
}

/// Removes item ID for EVICT: an image by RM_IMAGE (podman, with its bare id), never through trash; any other item by
/// [`trash`] and [`empty`]. A refusal is recorded as the item's state and returned.
pub fn remove_one(
    b: &saman::Blocking,
    reg: &mut Register,
    id: &str,
    evict: &fplan::Evict,
    rm_image: &dyn Fn(&str) -> io::Result<()>,
) -> io::Result<()> {
    remove_one_sliced(b, reg, id, evict, rm_image, &mut Slicing::whole())
}

/// How a tree removal is cut: each slice frees SLICE bytes (and one entry more), and BETWEEN runs after each slice that
/// leaves more to do (the disk guard waits for IO pressure there).
pub struct Slicing<'a> {
    pub slice: u64,
    pub between: Option<&'a mut dyn FnMut()>,
}

impl Slicing<'_> {
    /// No cut: the tree goes in one piece, nothing between.
    pub fn whole() -> Self {
        Slicing {
            slice: u64::MAX,
            between: None,
        }
    }
}

/// [`remove_one`] with its folder removal cut as SLICING says.
pub fn remove_one_sliced(
    b: &saman::Blocking,
    reg: &mut Register,
    id: &str,
    evict: &fplan::Evict,
    rm_image: &dyn Fn(&str) -> io::Result<()>,
    slicing: &mut Slicing<'_>,
) -> io::Result<()> {
    let Some((item, _)) = reg.get(id) else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("{id} is not in the disk register"),
        ));
    };
    if item.kind != ItemKind::Image {
        let Some((_, rel)) = reg.get(id) else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("{id} is not in the disk register"),
            ));
        };
        // a job folder that built an image holds its iidfile: the id goes on the item before the folder moves, so the
        // image has an owner until it is dropped (an end that never ran `done`; design 3.6)
        if item.kind == ItemKind::JobFolder
            && let Ok(img) = crate::artifact::image::built_id(
                b,
                &reg.root().join(&rel).join(crate::artifact::image::IIDFILE),
            )
            && !img.is_empty()
        {
            reg.transition(b, id, Change::Image(img), epoch_s())
                .map_err(io::Error::other)?;
        }
        // a part in the folder is linked to blobs: they go with it
        let held_part =
            eitri::fs::present(b, reg.root().join(&rel).join(crate::artifact::store::PART));
        let image = reg.image_of(id);
        trash(b, reg, id, evict)?;
        // an item's podman image goes with it unless another entry names it: the image has a next owner before this
        // item goes (rule R4; artifact placement §7.1)
        if let Some(img) = image {
            drop_image(b, reg, &img, id, rm_image);
        }
        let done = empty_sliced(b, reg, id, slicing);
        if held_part {
            sweep_blobs(b, reg.root());
        }
        return done;
    }
    doom(b, reg, id, evict)?;
    match rm_image(id.strip_prefix("image:").unwrap_or("")) {
        Ok(()) => reg
            .transition(b, id, Change::State(Event::Emptied(epoch_s())), epoch_s())
            .map(|_| ())
            .map_err(io::Error::other),
        Err(e) => {
            refuse(b, reg, id, evict, &e.to_string());
            Err(e)
        }
    }
}

/// Podman image IMG, which item FROM named and no longer does, goes when no other entry names it (rule R4: the next owner
/// first, then the removal). With no other owner the image gets an `image:<id>` item of its own before podman is asked, so
/// a crash or a refusal leaves an owner: a refusal keeps that item `Kept` with its reason, and a later pass plans it.
fn drop_image(
    b: &saman::Blocking,
    reg: &mut Register,
    img: &str,
    from: &str,
    rm_image: &dyn Fn(&str) -> io::Result<()>,
) {
    let img = bare_id(img);
    if img.is_empty() || reg.image_owned_besides(img, from) {
        return;
    }
    let image = format!("image:{img}");
    let now = epoch_s();
    let owner = reg.get(from).map(|(i, _)| i.owner).unwrap_or_default();
    if let Err(e) = reg.add(b, image_item(img, "", &owner, now), Path::new("")) {
        tracing::warn!(image = %img, error = %e, "the guard: an image has no item of its own");
        return;
    }
    let evict = fplan::Evict {
        id: image.clone(),
        step: 0,
        why: fplan::Why::Step(0),
        score: None,
        rule: "image.owner-gone".into(),
    };
    if let Err(e) = remove_one(b, reg, &image, &evict, rm_image) {
        tracing::warn!(image = %img, error = %e, "the guard: an image stays, kept with its reason");
    }
}

/// The path of ITEM's claim (kept at REL under the runner folder), where a live maker or reader holds a shared `flock`
/// (rule R3); none for an item that has no claim. One function, so the restart pass, the removal and the makers agree.
pub(crate) fn claim_path(item: &DiskItem, rel: &Path) -> Option<PathBuf> {
    if item.id.starts_with(super::outputs::ID_PREFIX) {
        Some(rel.join("hold"))
    } else if item.id.starts_with("import:") || item.id.starts_with("export:") {
        Some(rel.join("claim"))
    } else if item.id.starts_with("artifact:") {
        Some(rel.to_path_buf())
    } else {
        None
    }
}

/// The maker's lock of item ID under the runner folder: `locks/<id as one path component>`. A maker takes it before it
/// writes the item's entry and keeps it until the item's own claim (the folder's, [`claim_path`]) is held, so an entry
/// that is `Making` never has a moment with no live claim: the restart probe reads both ([`claim_live`]).
pub(crate) fn lock_rel(id: &str) -> PathBuf {
    Path::new("locks").join(super::cache::component(id))
}

/// Takes the maker's lock of item ID under ROOT, alone (the one decision of who makes: a second maker finds it busy), or
/// shared (ALONE false: makers that may meet, as the commits of one key do).
pub(crate) fn take_lock(
    b: &saman::Blocking,
    root: &Path,
    id: &str,
    alone: bool,
) -> villa::Result<eitri::claim::Claim> {
    let dir = root.join("locks");
    eitri::fs::create_dir_all(b, &dir)
        .map_err(|e| villa::Error::io(format!("{}: {e}", dir.display())))?;
    let path = root.join(lock_rel(id));
    let got = if alone {
        eitri::claim::take_alone(b, &path)
    } else {
        eitri::claim::take(b, &path)
    };
    got.map_err(|e| match e {
        eitri::claim::ClaimError::Busy => {
            villa::Error::unavailable(format!("{id} is being made by another process"))
        }
        other => villa::Error::io(format!("{}: {other}", path.display())),
    })
}

/// Blocks until no process holds item ID's maker lock under ROOT (the kernel gives the lock when its holder ends or
/// dies), then lets it go. Made for a thread that waits for an event the kernel is the source of: no timer, no probe loop.
/// STARTED runs right before the thread blocks (a test hook: it says the wait began; the serve passes a no-op).
pub(crate) fn wait_free(
    b: &saman::Blocking,
    root: &Path,
    id: &str,
    started: impl FnOnce(),
) -> villa::Result<()> {
    let path = root.join(lock_rel(id));
    started();
    eitri::claim::wait_free(b, &path)
        .map_err(|e| villa::Error::io(format!("{}: {e}", path.display())))
}

/// Whether a process holds ITEM's claim, or its maker's lock ([`lock_rel`]). An item with no claim, or a claim path that
/// is not there, has no live holder; a probe that fails is taken as live (nothing is done to an item that may be read).
fn claim_live(b: &saman::Blocking, reg: &Register, id: &str) -> bool {
    let Some((item, rel)) = reg.get(id) else {
        return false;
    };
    let Some(path) = claim_path(&item, &rel) else {
        return false;
    };
    [path, lock_rel(id)]
        .iter()
        .any(|p| match eitri::claim::probe(b, &reg.root().join(p)) {
            Ok(p) => p == eitri::claim::Probe::Live,
            Err(_) => true,
        })
}

/// What a removal holds while it moves an item's paths: a slot's locks, or a pool folder's partition lock and its
/// `hold`, so no job takes the item meanwhile.
struct Holds {
    _slot: Vec<Held>,
    _files: Vec<std::fs::File>,
}

/// Takes what keeps a job off ITEM (kept at REL under ROOT) while it moves, or says why it can't go now.
fn hold_for_removal(
    b: &saman::Blocking,
    root: &Path,
    item: &DiskItem,
    rel: &Path,
) -> io::Result<Holds> {
    let (mut locks_held, mut files) = (vec![], vec![]);
    let slot = match item.kind {
        ItemKind::Slot => Some(slot_id(rel, "slots")?),
        ItemKind::BuildDir => Some(slot_id(rel, "slots-target")?),
        _ => None,
    };
    if let Some(sid) = slot {
        let locks = Locks::of(&slot_paths(root, sid)?);
        locks_held.push(take(sid, "checkout", locks.try_update(b))?);
        locks_held.push(take(sid, "build dir", locks.try_target(b))?);
    }
    // a reader or maker that holds the item's claim keeps it where it is (a copy streams from an export, an import's
    // maker writes its part, an artifact's reader mounts it)
    let live = |p: PathBuf| {
        eitri::claim::probe(b, &root.join(p)).map_or(true, |p| p == eitri::claim::Probe::Live)
    };
    if let Some(claim) = claim_path(item, rel)
        && ((!item.id.starts_with(super::outputs::ID_PREFIX) && live(claim))
            || live(lock_rel(&item.id)))
    {
        return Err(io::Error::other(format!(
            "{} is in use (its claim is held)",
            item.id
        )));
    }
    if item.id.starts_with(super::outputs::ID_PREFIX) {
        let dir = root.join(rel);
        let part = dir
            .parent()
            .ok_or_else(|| io::Error::other("a pool folder with no partition"))?;
        for (file, what) in [
            (part.join("lock"), "partition"),
            (dir.join("hold"), "folder"),
            (dir.join("seed"), "folder (a copy reads it)"),
        ] {
            let f = eitri::open_lock(b, &file, 0o600).map_err(io::Error::from)?;
            match rustix::fs::flock(&f, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
                Ok(()) => files.push(f),
                Err(rustix::io::Errno::WOULDBLOCK) => {
                    return Err(io::Error::other(format!(
                        "the pool {what} of {} is in use",
                        item.id
                    )));
                }
                Err(e) => return Err(e.into()),
            }
        }
    }
    Ok(Holds {
        _slot: locks_held,
        _files: files,
    })
}

/// The paths of ITEM (kept at REL) under the runner folder: a slot is its checkout, its git dir and its build dir.
fn paths_of(item: &DiskItem, rel: &Path) -> io::Result<Vec<PathBuf>> {
    if item.kind != ItemKind::Slot {
        return Ok(vec![rel.to_path_buf()]);
    }
    let sid = slot_id(rel, "slots")?;
    Ok(["slots", "slots-git", "slots-target"]
        .iter()
        .map(|d| Path::new(d).join(sid))
        .collect())
}

/// REL is a plain path under the runner folder: no root, no `..`, not empty.
fn plain(rel: &Path) -> io::Result<()> {
    let ok = rel.components().next().is_some()
        && rel.components().all(|c| matches!(c, Component::Normal(_)));
    if ok {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{}: not a plain relative path", rel.display()),
        ))
    }
}

/// Each of PATHS (under ROOT) can be moved: a plain path whose parents hold no link and which is no link itself (one
/// that is not there is fine). Checked before the intent is recorded, so a refusal leaves the item `Kept`.
fn movable(b: &saman::Blocking, root: &Path, paths: &[PathBuf]) -> io::Result<()> {
    for rel in paths {
        plain(rel)?;
        let from = root.join(rel);
        let md = match eitri::fs::symlink_metadata(b, &from) {
            Ok(md) => md,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        if md.file_type().is_symlink() {
            return Err(io::Error::other(format!("{} is a link", rel.display())));
        }
        let parent = from.parent().unwrap_or(root);
        eitri::open_path(b, parent, eitri::Kind::Dir).map_err(io::Error::from)?;
    }
    Ok(())
}

/// Each of PATHS (under ROOT) renamed into `ROOT/TRASH/<i>`, in order; one no longer there is already moved. A link
/// at a path or in its parents is refused (`eitri::rename_dir`, `rename_file`), so nothing outside the folder moves.
fn move_into(b: &saman::Blocking, root: &Path, paths: &[PathBuf], trash: &str) -> io::Result<()> {
    let into = root.join(trash);
    eitri::fs::create_dir_all(b, &into)?;
    for (i, rel) in paths.iter().enumerate() {
        plain(rel)?;
        let from = root.join(rel);
        let md = match eitri::fs::symlink_metadata(b, &from) {
            Ok(md) => md,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        let to = into.join(i.to_string());
        let moved = if md.is_dir() {
            eitri::rename_dir(b, &from, &to)
        } else {
            eitri::rename_file(b, &from, &to)
        };
        moved.map_err(io::Error::from)?;
    }
    Ok(())
}

/// The first half of a folder's removal (spec §6.1): `Doomed`, then the intent recorded (`Trashed` with a fresh trash
/// folder) before any file moves, then each of the item's paths renamed into `<root>/trash/<n>/<i>` (a slot's three
/// paths together, under its locks; a pool folder under its partition's lock). Returns the trash folder.
pub fn trash(
    b: &saman::Blocking,
    reg: &mut Register,
    id: &str,
    evict: &fplan::Evict,
) -> io::Result<String> {
    let Some((item, rel)) = reg.get(id) else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("{id} is not in the disk register"),
        ));
    };
    let checked = if item.kind == ItemKind::Unknown {
        Err(io::Error::other("an unknown folder: kept"))
    } else if rel.as_os_str().is_empty() {
        Err(io::Error::other("an image goes by podman, never by trash"))
    } else {
        plain(&rel)
            .and_then(|()| paths_of(&item, &rel))
            .and_then(|paths| {
                let holds = hold_for_removal(b, reg.root(), &item, &rel)?;
                movable(b, reg.root(), &paths)?;
                Ok((paths, holds))
            })
    };
    let (paths, _holds) = match checked {
        Ok(c) => c,
        Err(e) => {
            refuse(b, reg, id, evict, &e.to_string());
            return Err(e);
        }
    };
    doom(b, reg, id, evict)?;
    let name = reg.next_trash(b).map_err(io::Error::other)?;
    // the intent first: a crash from here on is finished at start
    reg.transition(
        b,
        id,
        Change::State(Event::Renamed(name.clone())),
        epoch_s(),
    )
    .map_err(io::Error::other)?;
    move_into(b, reg.root(), &paths, &name)?;
    Ok(name)
}

/// [`remove_tree`] in the slices SLICING names (`eitri::remove_tree_slice`), its `between` run after each slice that
/// leaves more: a tree another uid of the user's range owns goes whole through `podman unshare` (as [`remove_beneath`]
/// does), so a big tree of that kind is not cut. Gone already counts as removed.
fn remove_tree_sliced(
    b: &saman::Blocking,
    root: &Path,
    rel: &Path,
    slicing: &mut Slicing<'_>,
) -> io::Result<()> {
    loop {
        match eitri::remove_tree_slice(b, root, rel, slicing.slice) {
            Ok(s) if s.done => return Ok(()),
            Ok(_) => {
                if let Some(between) = slicing.between.as_mut() {
                    between();
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                return remove_unshared(b, root, rel)
                    .map_err(|u| io::Error::new(e.kind(), format!("{e}; podman unshare: {u}")));
            }
            Err(e) => return Err(e),
        }
    }
}

/// The second half: item ID's trash folder emptied (the podman-unshare fallback for another uid's tree), then `Gone`.
/// A slot's build dir item goes with it.
pub fn empty(b: &saman::Blocking, reg: &mut Register, id: &str) -> io::Result<()> {
    empty_sliced(b, reg, id, &mut Slicing::whole())
}

/// [`empty`] with the trash folder's removal cut as SLICING says.
pub fn empty_sliced(
    b: &saman::Blocking,
    reg: &mut Register,
    id: &str,
    slicing: &mut Slicing<'_>,
) -> io::Result<()> {
    let Some(ItemState::Trashed { trash, .. }) = reg.state(id) else {
        return Err(io::Error::other(format!("{id} is not in the trash")));
    };
    let kind = reg.get(id).map(|(i, _)| i.kind);
    remove_tree_sliced(b, reg.root(), Path::new(&trash), slicing)?;
    reg.transition(b, id, Change::State(Event::Emptied(epoch_s())), epoch_s())
        .map_err(io::Error::other)?;
    if kind == Some(ItemKind::Slot)
        && let Some(sid) = id.strip_prefix("slot:")
    {
        reg.remove(b, &format!("build:{sid}"))
            .map_err(io::Error::other)?;
    }
    // the copy's files are gone: the blobs that only it held have no other name now
    if kind == Some(ItemKind::Artifact) {
        sweep_blobs(b, reg.root());
    }
    Ok(())
}

/// The blob store swept (removal event: an artifact copy is gone, or the runner starts). A failure leaves the blobs for
/// the next sweep.
fn sweep_blobs(b: &saman::Blocking, root: &Path) {
    if let Err(e) = crate::artifact::blobs::sweep(b, root) {
        tracing::warn!(error = %e, "the disk guard: the blob store was not swept");
    }
}

/// At start (spec §6.4): what each item's state asks, read from the register. `Making` goes into trash, `Doomed` is
/// `Kept` again, `Trashed` renames what is still outside its trash folder and empties it, `Held` is released (the
/// holder was this runner's, which stopped). Returns how many items it acted on.
pub fn restart(b: &saman::Blocking, reg: &mut Register) -> usize {
    let mut acted = 0;
    let now = epoch_s();
    for (id, state) in reg.states() {
        let r = match on_restart(&state) {
            RestartStep::Stay => continue,
            // a holder or a maker of another serve (or another hub that shares the folder) is alive while it holds the
            // item's claim: its item stays as it is (rule R3)
            RestartStep::CheckHolder | RestartStep::CheckMaker if claim_live(b, reg, &id) => {
                continue;
            }
            RestartStep::Replan | RestartStep::CheckHolder => {
                let ev = if matches!(state, ItemState::Held { .. }) {
                    Event::Release
                } else {
                    Event::Restart
                };
                reg.transition(b, &id, Change::State(ev), now)
                    .map(|_| ())
                    .map_err(io::Error::other)
            }
            RestartStep::CheckMaker => reg
                .next_trash(b)
                .and_then(|trash| {
                    let evict = fplan::Evict {
                        id: id.clone(),
                        step: 0,
                        why: fplan::Why::Ordered("unfinished at a restart".into()),
                        score: None,
                        rule: "restart".into(),
                    };
                    reg.transition(
                        b,
                        &id,
                        Change::State(Event::MakeFailed { evict, trash }),
                        now,
                    )
                })
                .map_err(io::Error::other)
                .and_then(|_| finish(b, reg, &id)),
            RestartStep::FinishRemoval(_) => finish(b, reg, &id),
        };
        acted += 1;
        if let Err(e) = r {
            tracing::warn!(id, error = %e, "the disk guard: an item's restart step failed");
        }
    }
    // a crash between a commit's link and its record leaves blobs that no copy holds
    sweep_blobs(b, reg.root());
    acted + super::outputs::trash_unfinished(b, reg) // a merge or a scratch that did not end: trashed whole
}

/// The rest of item ID's removal from `Trashed`: its paths renamed again (one already moved is skipped), the trash
/// emptied.
fn finish(b: &saman::Blocking, reg: &mut Register, id: &str) -> io::Result<()> {
    let (Some((item, rel)), Some(ItemState::Trashed { trash, .. })) = (reg.get(id), reg.state(id))
    else {
        return Err(io::Error::other(format!("{id} is not in the trash")));
    };
    move_into(b, reg.root(), &paths_of(&item, &rel)?, &trash)?;
    empty(b, reg, id)
}

/// Waits while IO_FULL10 is above POLICY's `pace-io`, in steps of at most a second, `pace-max` at most.
fn pace(io_full10: &mut dyn FnMut() -> f64, policy: &DiskPolicy) {
    let max = Duration::from_secs(policy.pace_max_s);
    let start = stund::now();
    while io_full10() > policy.pace_io_pct {
        let waited = stund::now().saturating_sub(start);
        if waited >= max {
            break;
        }
        stund::sleep_blocking((max - waited).min(Duration::from_secs(1)));
    }
}

/// The slot id in REL when REL is `<parent>/<id>`.
fn slot_id<'a>(rel: &'a Path, parent: &str) -> io::Result<&'a str> {
    let mut c = rel.components();
    match (c.next(), c.next(), c.next()) {
        (Some(Component::Normal(p)), Some(Component::Normal(id)), None) if p == parent => id
            .to_str()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "not a slot id")),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{}: not under {parent}/", rel.display()),
        )),
    }
}

/// Removes `root/rel` whole (`eitri::remove_tree`): each folder on the way is opened with `O_NOFOLLOW` (a link there
/// fails the removal), and below it nothing is followed: a link is removed as a link.
///
/// A tree a rootless podman container wrote belongs to another uid of the user's range (a folder of mode 000 there is
/// the common case): the user can't open or change it. That removal goes through `podman unshare`, which enters the
/// user's namespace where those uids are the user's own ([`remove_unshared`]).
pub(super) fn remove_beneath(b: &saman::Blocking, root: &Path, rel: &Path) -> io::Result<()> {
    match eitri::remove_tree(b, root, rel) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => remove_unshared(b, root, rel)
            .map_err(|u| io::Error::new(e.kind(), format!("{e}; podman unshare: {u}"))),
        r => r,
    }
}

/// The argv of the removal of PATH in the user's namespace: `podman unshare rm -rf --one-file-system -- PATH`.
fn unshare_rm_args(path: &str) -> Vec<String> {
    ["unshare", "rm", "-rf", "--one-file-system", "--", path]
        .map(String::from)
        .to_vec()
}

/// Removes `root/rel` in the user's namespace. REL was checked plain (no `..`, no root) by `eitri::remove_tree`; a link
/// as its last name is removed as a link, as `rm` does.
fn remove_unshared(b: &saman::Blocking, root: &Path, rel: &Path) -> io::Result<()> {
    let path = root.join(rel);
    let path = path
        .to_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "not a UTF-8 path"))?;
    let args = unshare_rm_args(path);
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = podman(b, &refs, PODMAN_LIMIT)?;
    if out.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ))
    }
}

fn slot_paths(root: &Path, id: &str) -> io::Result<SlotPaths> {
    if id.is_empty() || id.contains('/') || id == "." || id == ".." {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a slot id"));
    }
    Ok(SlotPaths {
        slot: root.join("slots").join(id),
        git_dir: root.join("slots-git").join(id),
        target: root.join("slots-target").join(id),
    })
}

/// A lock of a slot's, or "in use" when a job holds it.
fn take(
    id: &str,
    what: &str,
    l: Result<Option<super::slot::Held>>,
) -> io::Result<super::slot::Held> {
    l.map_err(|e| io::Error::other(e.to_string()))?
        .ok_or_else(|| io::Error::other(format!("slot {id}'s {what} is in use")))
}

/// How long a podman call that only reads or removes may take.
const PODMAN_LIMIT: Duration = Duration::from_secs(120);
/// How long a pull may take: an image's layers over the runner's link.
const PULL_LIMIT: Duration = Duration::from_secs(30 * 60);

/// `podman ARGS`, stdin closed, its output captured, ended when it outlives LIMIT.
fn podman(b: &saman::Blocking, args: &[&str], limit: Duration) -> io::Result<crate::tool::Output> {
    crate::tool::limited(b, Path::new("podman"), args, &[], limit).map_err(io::Error::other)
}

/// At the start of `serve` (design decision 4): each podman image with the label of an artifact (`artifact::LABEL`) that
/// no register entry names, and no job folder's iidfile (a build that ended while `serve` was down is committed by its
/// end), is removed. Returns how many went. A failure of podman is a warning; the next start tries again.
pub fn sweep_unowned_images(b: &saman::Blocking, reg: &Register) -> usize {
    let filter = format!("label={}", crate::artifact::LABEL);
    let out = match podman(
        b,
        &["images", "--no-trunc", "-q", "--filter", &filter],
        PODMAN_LIMIT,
    ) {
        Ok(o) if o.status.success() => o,
        Ok(o) => {
            tracing::warn!(stderr = %String::from_utf8_lossy(&o.stderr).trim(), "the guard: the labelled images were not listed");
            return 0;
        }
        Err(e) => {
            tracing::warn!(error = %e, "the guard: the labelled images were not listed");
            return 0;
        }
    };
    // the images a job folder's iidfile names are a build's, not yet committed
    let mut built = BTreeSet::new();
    if let Ok(rd) = eitri::fs::read_dir(b, reg.root().join("jobs")) {
        for d in rd.flatten() {
            if let Ok(id) =
                crate::artifact::image::built_id(b, &d.path().join(crate::artifact::image::IIDFILE))
            {
                built.insert(id);
            }
        }
    }
    let mut n = 0;
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let id = bare_id(line);
        if id.is_empty() || built.contains(id) || reg.image_owned_besides(id, "") {
            continue;
        }
        match remove_image(b, id) {
            Ok(()) => n += 1,
            Err(e) => tracing::warn!(image = %id, error = %e, "the guard: an unowned image stays"),
        }
    }
    n
}

/// Podman's `image rm` of image ID (a bare hex id). An image podman does not know is removed already.
pub fn remove_image(b2: &saman::Blocking, id: &str) -> io::Result<()> {
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not an image id",
        ));
    }
    let out = podman(b2, &["image", "rm", id], PODMAN_LIMIT)?;
    let said = String::from_utf8_lossy(&out.stderr).to_lowercase();
    if out.status.success() || said.contains("no such image") || said.contains("image not known") {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "podman image rm {id}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )))
    }
}

fn bare_id(s: &str) -> &str {
    let s = s.trim();
    s.strip_prefix("sha256:").unwrap_or(s)
}

/// An image reference we may pull: `<repository>@sha256:<64 hex>`, its digest (or INDEX, the registry's index digest
/// that lists it) on the project's image allow-list, the hub's own list of digests ([`forseti::image_allowed`]).
pub fn check_pull(reference: &str, index: Option<&str>, allow: &[String]) -> Result<()> {
    let bad = |why| Err(refused(reference.as_bytes(), why));
    let Some((repo, digest)) = reference.split_once("@sha256:") else {
        return bad("an image is pulled by digest only");
    };
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return bad("not a sha256 digest");
    }
    if repo.is_empty() || repo.starts_with('-') {
        return bad("not an image repository");
    }
    let on_list = |e: &str| allow.iter().any(|a| a == e);
    if !forseti::image_allowed(on_list, &format!("sha256:{digest}"), index) {
        return bad("not on the project's image allow-list");
    }
    Ok(())
}

/// The register's entry for image ID (podman's id, hex) pulled as REFERENCE for OWNER at NOW: `image:<id>`, named by
/// its repository, so the guard keeps the newest two per name.
pub fn image_item(id: &str, reference: &str, owner: &str, now: u64) -> DiskItem {
    let repo = reference
        .split_once('@')
        .map_or(reference, |(r, _)| r)
        .to_string();
    DiskItem {
        id: format!("image:{id}"),
        kind: ItemKind::Image,
        owner: owner.to_string(),
        machine: String::new(),
        bytes: 0,
        last_used: now,
        created: now,
        name: Some(repo),
        budget_bytes: None,
        shared: 0,
        family: None,
        sizing: Default::default(),
        trust: forseti::JobTrust::PrivateKeys,
    }
}

/// Pulls `reference` (checked by `check_pull`) and registers it as ours (`image_item`); returns podman's id. Jobs run
/// `--pull=never`.
pub fn pull(
    b: &saman::Blocking,
    reg: &mut Register,
    reference: &str,
    allow: &[String],
    owner: &str,
) -> Result<String> {
    check_pull(reference, None, allow)?;
    let out = podman(b, &["pull", "-q", reference], PULL_LIMIT)?;
    let id = bare_id(
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .last()
            .unwrap_or(""),
    )
    .to_string();
    if !out.status.success() || id.is_empty() {
        return Err(io::Error::other(format!(
            "podman pull {reference}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))
        .into());
    }
    reg.add(
        b,
        image_item(&id, reference, owner, epoch_s()),
        Path::new(""),
    )
    .map_err(|e| io::Error::other(e.to_string()))?;
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::register::Change;
    use forseti::JobTrust;
    use std::cell::Cell;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    const NOW: u64 = 10_000_000;
    const DAY: u64 = 24 * 3600;

    fn low() -> Df {
        Df {
            total: 500 * GB,
            avail: 10 * GB,
        }
    }

    fn high() -> Df {
        Df {
            total: 500 * GB,
            avail: 200 * GB,
        }
    }

    fn item(id: &str, kind: ItemKind, age_s: u64) -> DiskItem {
        DiskItem {
            id: id.into(),
            kind,
            owner: "p".into(),
            machine: String::new(),
            bytes: GB,
            last_used: NOW - age_s,
            created: NOW - age_s,
            name: None,
            budget_bytes: None,
            shared: 0,
            family: None,
            sizing: Default::default(),
            trust: JobTrust::Private,
        }
    }

    fn cache(id: &str, trust: JobTrust, bytes: u64, age_s: u64) -> DiskItem {
        DiskItem {
            trust,
            bytes,
            budget_bytes: Some(10 * GB),
            shared: 0,
            family: None,
            sizing: Default::default(),
            ..item(id, ItemKind::Cache, age_s)
        }
    }

    /// The policy of a dedicated 500 GB disk: S 10 GB, F_low 40, F_high 60, total 250, reserve 25; image share 15 %.
    fn pol() -> DiskPolicy {
        forseti::disk::policy::resolve(
            500 * GB,
            forseti::Profile::Dedicated,
            &Default::default(),
            Default::default(),
        )
        .0
    }

    fn pass_at(avail: u64, idle: bool) -> Pass {
        Pass {
            df: fplan::Df {
                total: 500 * GB,
                avail,
            },
            trash_pending: 0,
            idle,
            now: NOW,
        }
    }

    fn plan_pins(active: &[&str], queued: &[&str], user: &[&str]) -> PlanPins {
        let set = |v: &[&str]| v.iter().map(|s| s.to_string()).collect();
        PlanPins {
            active: set(active),
            queued: set(queued),
            user: set(user),
            ..Default::default()
        }
    }

    fn plan_ids(p: &[fplan::Evict]) -> Vec<&str> {
        p.iter().map(|e| e.id.as_str()).collect()
    }

    /// Each item of ITEMS with its cost (seconds to make again) in a register of their folders.
    fn costed(b: &saman::Blocking, items: &[(DiskItem, f64)]) -> (tempfile::TempDir, Register) {
        let plain: Vec<DiskItem> = items.iter().map(|(i, _)| i.clone()).collect();
        let (t, mut reg) = folder(b, &plain);
        for (i, c) in items {
            reg.transition(b, &i.id, Change::Cost(*c), NOW).unwrap();
        }
        (t, reg)
    }

    fn sized(i: DiskItem, bytes: u64) -> DiskItem {
        DiskItem { bytes, ..i }
    }

    // [D] tmpfs root (runner disk spec §5.3 step 1): below the stop floor everything not active or user-pinned goes,
    // what is cheap to make again first (job folder, then cache, then artifact), lowest value (cost per gigabyte)
    // inside a class, a queued job's pin after every unpinned item; above the floors with no idle machine, nothing
    #[test]
    fn below_the_floor_it_evicts_in_the_designs_order() {
        saman::entry(|b| {
            let (_t, reg) = costed(
                b,
                &[
                    (
                        sized(item("jobs/a.1", ItemKind::JobFolder, 4 * DAY), GB),
                        10.0,
                    ),
                    (
                        sized(item("artifact:c", ItemKind::Artifact, 4 * DAY), 2 * GB),
                        20.0,
                    ),
                    (sized(item("cache:b", ItemKind::Cache, 4 * DAY), GB), 100.0),
                    (sized(item("slot:d", ItemKind::Slot, 4 * DAY), GB), 1.0),
                    (
                        sized(item("jobs/run.1", ItemKind::JobFolder, 4 * DAY), GB),
                        1.0,
                    ),
                ],
            );
            let pins = plan_pins(&["jobs/run.1"], &["slot:d"], &[]);
            let p = plan_pass(&reg, &pol(), &pass_at(0, false), &pins);
            assert_eq!(
                plan_ids(&p),
                ["jobs/a.1", "cache:b", "artifact:c", "slot:d"],
                "{p:?}"
            );
            assert!(
                p.iter()
                    .all(|e| e.step == 1 && e.why == fplan::Why::Step(1))
            );
            // above every floor, with jobs starting: nothing
            assert!(plan_pass(&reg, &pol(), &pass_at(400 * GB, false), &pins).is_empty());
        })
        .unwrap();
    }

    /// A runner folder with one folder per id, all registered.
    fn folder(b: &saman::Blocking, items: &[DiskItem]) -> (tempfile::TempDir, Register) {
        let t = tempfile::tempdir().unwrap();
        let mut reg = Register::open(b, t.path()).unwrap();
        for i in items {
            let rel = Path::new("jobs").join(i.id.replace(['/', ':'], "_"));
            eitri::fs::create_dir_all(b, t.path().join(&rel).join("x")).unwrap();
            reg.add(b, i.clone(), &rel).unwrap();
        }
        (t, reg)
    }

    fn calm() -> f64 {
        0.0
    }

    /// An old artifact item and an old job folder, registered with their folders; the plan of a pass far below the
    /// stop floor names both.
    fn artifact_and_job(b: &saman::Blocking) -> (tempfile::TempDir, Register, Vec<fplan::Evict>) {
        let (t, reg) = folder(
            b,
            &[
                item("artifact:gate:p:aa", ItemKind::Artifact, 4 * DAY),
                item("jobs/a.1", ItemKind::JobFolder, 4 * DAY),
            ],
        );
        let p = plan_pass(&reg, &pol(), &pass_at(0, false), &PlanPins::default());
        assert_eq!(p.len(), 2, "{p:?}");
        (t, reg, p)
    }

    fn rel_of(id: &str) -> PathBuf {
        Path::new("jobs").join(id.replace(['/', ':'], "_"))
    }

    // [D] tmpfs root (artifact placement spec §7.2): the hub hears which artifact items go before any is removed: one
    // `evicting` with the artifact (and its reason), never the job folder, while the artifact's folder is still there
    #[test]
    fn evicting_goes_out_before_the_removal() {
        saman::entry(|b| {
            let (t, mut reg, p) = artifact_and_job(b);
            let art = t.path().join(rel_of("artifact:gate:p:aa"));
            let heard: std::cell::RefCell<Vec<(Vec<String>, bool)>> = Default::default();
            let mut evicting = |items: &[Going]| {
                heard.borrow_mut().push((
                    items.iter().map(|(id, _)| id.clone()).collect(),
                    eitri::fs::present(b, &art),
                ));
            };
            let none = PlanPins::default();
            let mut told = Told {
                live: &|_| false,
                pins: &|| none.clone(),
                evicting: &mut evicting,
            };
            let below = Df {
                total: 500 * GB,
                avail: GB,
            };
            let done = carry_out_told(
                b,
                &mut reg,
                &p,
                &mut told,
                &mut Means {
                    b,
                    df: &mut || Ok(below),
                    io_full10: &mut calm,
                    policy: &pol(),
                    log: &mut |_| {},
                },
            );
            assert_eq!(
                heard.into_inner(),
                vec![(vec!["artifact:gate:p:aa".to_string()], true)],
                "told once, before the removal"
            );
            assert!(done.iter().all(|d| d.refused.is_none()), "{done:?}");
            assert!(!eitri::fs::present(b, &art));
        })
        .unwrap();
    }

    // [D] tmpfs root (spec §7.2; F12): every artifact item the guard announces gets an answer, also when the disk is above
    // the floor before the pass reaches it: the hub's copy waits in `evicting` for that answer (K: floor holds K reads).
    #[test]
    fn every_announced_artifact_is_answered_at_every_cut_point() {
        saman::entry(|b| {
            for k in 0..3usize {
                let (_t, mut reg, p) = artifact_and_job(b);
                let heard: std::cell::RefCell<Vec<String>> = Default::default();
                let mut evicting =
                    |i: &[Going]| heard.borrow_mut().extend(i.iter().map(|g| g.0.clone()));
                let mut told = Told {
                    live: &|_| false,
                    pins: &PlanPins::default,
                    evicting: &mut evicting,
                };
                let below = Df {
                    avail: GB,
                    ..high()
                };
                let mut reads = 0usize;
                let done = carry_out_told(
                    b,
                    &mut reg,
                    &p,
                    &mut told,
                    &mut Means {
                        b,
                        df: &mut || {
                            reads += 1;
                            Ok(if reads <= k { below } else { high() })
                        },
                        io_full10: &mut calm,
                        policy: &pol(),
                        log: &mut |_| {},
                    },
                );
                let heard = heard.into_inner();
                assert_eq!(heard, vec!["artifact:gate:p:aa".to_string()], "cut {k}");
                assert!(
                    done.iter().any(|d| d.id == heard[0]),
                    "cut {k}: unanswered: {done:?}"
                );
            }
        })
        .unwrap();
    }

    // [D] tmpfs root (spec §7.2, Review Focus 3): a consumer entered after the plan: the hub's pins now name the item
    // queued; its removal is refused and the folder stays; an item no pin names goes
    #[test]
    fn a_newly_queued_item_is_refused_at_removal() {
        saman::entry(|b| {
            let (t, mut reg, p) = artifact_and_job(b);
            let now_pinned = plan_pins(&[], &["artifact:gate:p:aa"], &[]);
            let mut told = Told {
                live: &|_| false,
                pins: &|| now_pinned.clone(),
                evicting: &mut |_| {},
            };
            let below = Df {
                total: 500 * GB,
                avail: GB,
            };
            let done = carry_out_told(
                b,
                &mut reg,
                &p,
                &mut told,
                &mut Means {
                    b,
                    df: &mut || Ok(below),
                    io_full10: &mut calm,
                    policy: &pol(),
                    log: &mut |_| {},
                },
            );
            let art = done
                .iter()
                .find(|d| d.id == "artifact:gate:p:aa")
                .expect("the artifact's outcome");
            assert!(art.refused.is_some(), "{art:?}");
            assert!(eitri::fs::present(
                b,
                t.path().join(rel_of("artifact:gate:p:aa"))
            ));
            assert!(!eitri::fs::present(b, t.path().join(rel_of("jobs/a.1"))));
        })
        .unwrap();
    }

    // [D] tmpfs root (spec §6.2, §7.2): an item a copy reads is held: no pass plans it and an order for it is refused;
    // once the copy ends it is at rest, and the next pass plans it
    #[test]
    fn an_exported_item_is_active_until_the_copy_ends() {
        saman::entry(|b| {
            let (t, mut reg, p) = artifact_and_job(b);
            let id = "artifact:gate:p:aa";
            crate::artifact::export::hold(b, &mut reg, id, "copy-1", NOW).unwrap();
            let planned = plan_pass(&reg, &pol(), &pass_at(0, false), &PlanPins::default());
            assert!(!plan_ids(&planned).contains(&id), "{planned:?}");
            let below = Df {
                total: 500 * GB,
                avail: GB,
            };
            let done = carry_out(
                b,
                &mut reg,
                &p,
                &|_| false,
                &mut Means {
                    b,
                    df: &mut || Ok(below),
                    io_full10: &mut calm,
                    policy: &pol(),
                    log: &mut |_| {},
                },
            );
            let art = done.iter().find(|d| d.id == id).expect("its outcome");
            assert!(art.refused.is_some(), "{art:?}");
            assert!(eitri::fs::present(b, t.path().join(rel_of(id))));
            crate::artifact::export::release(b, &mut reg, id, NOW + 1).unwrap();
            let planned = plan_pass(&reg, &pol(), &pass_at(0, false), &PlanPins::default());
            assert!(plan_ids(&planned).contains(&id), "{planned:?}");
        })
        .unwrap();
    }

    // [D] tmpfs root; a fixture df
    #[test]
    fn it_stops_once_the_floor_is_met() {
        saman::entry(|b| {
            let items = [
                item("jobs/a.1", ItemKind::JobFolder, 4 * DAY),
                item("jobs/b.1", ItemKind::JobFolder, 4 * DAY),
                item("jobs/c.1", ItemKind::JobFolder, 4 * DAY),
            ];
            let (t, mut reg) = folder(b, &items);
            let p = plan_pass(&reg, &pol(), &pass_at(0, false), &PlanPins::default());
            assert_eq!(p.len(), 3);
            // below the stop floor at first; the first removal frees enough: df reads above it from then on
            let below = Df {
                total: 500 * GB,
                avail: GB,
            };
            let mut reads = vec![high(), high(), below];
            let done = carry_out(
                b,
                &mut reg,
                &p,
                &|_| false,
                &mut Means {
                    b,
                    df: &mut || Ok(reads.pop().unwrap()),
                    io_full10: &mut calm,
                    policy: &pol(),
                    log: &mut |_| {},
                },
            );
            assert_eq!(done.len(), 1);
            assert_eq!(done[0].refused, None);
            assert_eq!(reg.items().len(), 2);
            let left = items
                .iter()
                .filter(|i| {
                    eitri::fs::present(b, t.path().join("jobs").join(i.id.replace('/', "_")))
                })
                .count();
            assert_eq!(left, 2);
            // a df that fails stops the floor's removals too
            let again = carry_out(
                b,
                &mut reg,
                &p[1..],
                &|_| false,
                &mut Means {
                    b,
                    df: &mut || Err(villa::Error::io("statvfs")),
                    io_full10: &mut calm,
                    policy: &pol(),
                    log: &mut |_| {},
                },
            );
            assert!(again.is_empty());
        })
        .unwrap();
    }

    // [D] in-memory register (spec §5.3 step 3): the image class over its share below F_low: what the newest two of
    // each name do not hold goes first, and it is enough here; with the disk free, nothing
    #[test]
    fn images_keep_the_newest_two_per_name() {
        saman::entry(|b| {
            let img = |id: &str, name: Option<&str>, created_ago: u64| DiskItem {
                name: name.map(String::from),
                bytes: 11 * GB,
                last_used: NOW - 4 * DAY,
                created: NOW - created_ago,
                ..item(id, ItemKind::Image, 4 * DAY)
            };
            let t = tempfile::tempdir().unwrap();
            let mut reg = Register::open(b, t.path()).unwrap();
            for i in [
                img("image:a1", Some("q.io/a"), 10),
                img("image:a2", Some("q.io/a"), 20),
                img("image:a3", Some("q.io/a"), 30),
                img("image:a4", Some("q.io/a"), 40),
                img("image:b1", Some("q.io/b"), 50),
                img("image:b2", Some("q.io/b"), 60),
                img("image:c1", Some("q.io/c"), 70),
                img("image:loose", None, 80),
            ] {
                reg.add(b, i, Path::new("")).unwrap();
            }
            let p = pol();
            // 1 GB under F_low: 21 GB to F_high; the two images no name's newest two hold give 22
            let none = PlanPins::default();
            let plan = plan_pass(&reg, &p, &pass_at(p.clean_below - GB, false), &none);
            assert_eq!(plan_ids(&plan), ["image:a3", "image:a4"], "{plan:?}");
            assert!(
                plan.iter()
                    .all(|e| e.step == 3 && e.why == fplan::Why::Budget(ItemKind::Image))
            );
            // a queued job's pin keeps one of them; the free machine takes none
            let queued = plan_pins(&[], &["image:a4"], &[]);
            let plan = plan_pass(&reg, &p, &pass_at(p.clean_below - GB, false), &queued);
            assert!(!plan_ids(&plan).contains(&"image:a4"), "{plan:?}");
            assert!(plan_pass(&reg, &p, &pass_at(400 * GB, true), &none).is_empty());
        })
        .unwrap();
    }

    // [D] tmpfs root (spec §5.3, Task 9): a cache's tool keeps it at its share (`size-env`); only one past twice that
    // goes whole, between jobs and above the floors; a user's pin keeps it
    #[test]
    fn a_cache_over_its_budget_is_trimmed_above_the_floor() {
        saman::entry(|b| {
            let items = [
                cache("cache:over2", JobTrust::Public, 21 * GB, 4 * DAY),
                cache("cache:over", JobTrust::Public, 15 * GB, 4 * DAY),
                DiskItem {
                    budget_bytes: None,
                    shared: 0,
                    family: None,
                    sizing: Default::default(),
                    ..cache("cache:unbudgeted", JobTrust::Public, 90 * GB, 4 * DAY)
                },
                cache("cache:over2-pinned", JobTrust::Public, 21 * GB, 4 * DAY),
            ];
            let (t, mut reg) = folder(b, &items);
            let p = pol();
            let pins = plan_pins(&[], &[], &["cache:over2-pinned"]);
            let plan = plan_pass(&reg, &p, &pass_at(400 * GB, true), &pins);
            assert_eq!(plan_ids(&plan), ["cache:over2"], "{plan:?}");
            assert_eq!(
                (plan[0].step, &plan[0].why),
                (4, &fplan::Why::Budget(ItemKind::Cache))
            );
            // jobs start: steps 4 to 6 wait
            assert!(plan_pass(&reg, &p, &pass_at(400 * GB, false), &pins).is_empty());
            let done = carry_out(
                b,
                &mut reg,
                &plan,
                &|_| false,
                &mut Means {
                    b,
                    df: &mut || Ok(high()),
                    io_full10: &mut calm,
                    policy: &p,
                    log: &mut |_| {},
                },
            );
            assert_eq!(done.len(), 1);
            assert_eq!(done[0].refused, None);
            assert!(!eitri::fs::present(b, t.path().join("jobs/cache_over2")));
            assert!(eitri::fs::present(b, t.path().join("jobs/cache_over/x")));
            assert!(reg.get("cache:over2").is_none());
        })
        .unwrap();
    }

    fn evict(id: &str, step: u8) -> fplan::Evict {
        fplan::Evict {
            id: id.into(),
            step,
            why: fplan::Why::Step(step),
            score: None,
            rule: "disk.clean-below".into(),
        }
    }

    fn trashed(reg: &Register, id: &str) -> Option<String> {
        match reg.state(id) {
            Some(forseti::disk::state::ItemState::Trashed { trash, .. }) => Some(trash),
            _ => None,
        }
    }

    // [D] tmpfs root (spec §6.1): a removal records its intent first, then renames the folder into the trash, then
    // empties the trash; only then is the item gone
    #[test]
    fn a_removal_is_a_rename_then_an_empty() {
        saman::entry(|b| {
            let items = [item("jobs/a.1", ItemKind::JobFolder, 4 * DAY)];
            let (t, mut reg) = folder(b, &items);
            let e = evict("jobs/a.1", 3);
            let tr = trash(b, &mut reg, "jobs/a.1", &e).unwrap();
            assert_eq!(trashed(&reg, "jobs/a.1").as_deref(), Some(tr.as_str()));
            assert!(tr.starts_with("trash/"), "{tr}");
            assert!(
                !eitri::fs::present(b, t.path().join("jobs/jobs_a.1")),
                "renamed away"
            );
            assert!(
                eitri::fs::present(b, t.path().join(&tr).join("0/x")),
                "into the trash"
            );
            // the record is on disk: another process reads it
            assert!(trashed(&Register::open(b, t.path()).unwrap(), "jobs/a.1").is_some());
            empty(b, &mut reg, "jobs/a.1").unwrap();
            assert!(
                !eitri::fs::present(b, t.path().join(&tr)),
                "the trash is emptied"
            );
            assert!(reg.get("jobs/a.1").is_none(), "and the item is gone");
        })
        .unwrap();
    }

    // [D] tmpfs root (spec §6.4): a crash after the record and before the rename: the restart renames again and empties;
    // a planned item no file of which moved is kept again; one being made goes into the trash
    #[test]
    fn a_crash_between_record_and_rename_renames_again() {
        saman::entry(|b| {
            use forseti::disk::state::{Event, ItemState, KeptWhy};
            let items = [
                item("jobs/a.1", ItemKind::JobFolder, 4 * DAY),
                item("jobs/b.1", ItemKind::JobFolder, 4 * DAY),
            ];
            let (t, mut reg) = folder(b, &items);
            let e = evict("jobs/a.1", 3);
            reg.transition(b, "jobs/a.1", Change::State(Event::Plan(e.clone())), NOW)
                .unwrap();
            let name = reg.next_trash(b).unwrap();
            reg.transition(
                b,
                "jobs/a.1",
                Change::State(Event::Renamed(name.clone())),
                NOW,
            )
            .unwrap();
            reg.transition(
                b,
                "jobs/b.1",
                Change::State(Event::Plan(evict("jobs/b.1", 3))),
                NOW,
            )
            .unwrap();
            eitri::fs::create_dir_all(b, t.path().join("jobs/half")).unwrap();
            reg.transition(
                b,
                "jobs/half",
                Change::Add {
                    item: item("jobs/half", ItemKind::JobFolder, 0),
                    rel: PathBuf::from("jobs/half"),
                    making: true,
                },
                NOW,
            )
            .unwrap();
            // the crash: nothing was renamed
            assert!(eitri::fs::present(b, t.path().join("jobs/jobs_a.1/x")));
            let mut again = Register::open(b, t.path()).unwrap();
            assert_eq!(restart(b, &mut again), 3);
            assert!(!eitri::fs::present(b, t.path().join("jobs/jobs_a.1")));
            assert!(!eitri::fs::present(b, t.path().join(&name)));
            assert!(again.get("jobs/a.1").is_none());
            assert_eq!(
                again.state("jobs/b.1"),
                Some(ItemState::Kept {
                    why: KeptWhy::InBudget
                })
            );
            assert!(eitri::fs::present(b, t.path().join("jobs/jobs_b.1/x")));
            assert!(!eitri::fs::present(b, t.path().join("jobs/half")));
            assert!(again.get("jobs/half").is_none());
            // a second restart finds nothing to do
            assert_eq!(restart(b, &mut again), 0);
        })
        .unwrap();
    }

    // [D] tmpfs root (spec §6.1): an image goes by podman's `image rm`, never through the trash
    #[test]
    fn an_image_goes_by_podman_and_never_through_trash() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let mut reg = Register::open(b, t.path()).unwrap();
            let hex = "ab".repeat(32);
            reg.add(
                b,
                image_item(&hex, "q.io/a@sha256:00", "p", NOW - 4 * DAY),
                Path::new(""),
            )
            .unwrap();
            let id = format!("image:{hex}");
            let asked = std::cell::RefCell::new(Vec::new());
            remove_one(b, &mut reg, &id, &evict(&id, 3), &|i| {
                asked.borrow_mut().push(i.to_string());
                Ok(())
            })
            .unwrap();
            assert_eq!(*asked.borrow(), std::slice::from_ref(&hex));
            assert!(reg.get(&id).is_none());
            assert!(
                !eitri::fs::present(b, t.path().join("trash")),
                "no trash for an image"
            );
            // podman refuses: the image is kept, with the reason
            reg.add(
                b,
                image_item(&hex, "q.io/a@sha256:00", "p", NOW - 4 * DAY),
                Path::new(""),
            )
            .unwrap();
            let r = remove_one(b, &mut reg, &id, &evict(&id, 3), &|_| {
                Err(io::Error::other("image is in use by a container"))
            });
            assert!(r.is_err());
            assert!(matches!(
                reg.state(&id),
                Some(forseti::disk::state::ItemState::Kept {
                    why: forseti::disk::state::KeptWhy::Refused(_)
                })
            ));
        })
        .unwrap();
    }

    // [D] tmpfs root (the proof run 10g of 2026-12-13: a 109 GB folder held over a 100 GB quota, and every pass removed
    // the running proof's job folders, its cargo home, its artifacts and its git mirror) A quota that what may go cannot
    // meet takes nothing: a running job's folder, its queued inputs and the biggest holder are never in the plan, and
    // the holder is named.
    #[test]
    fn a_quota_the_removable_cannot_meet_removes_no_live_work() {
        saman::entry(|b| {
            let (_t, reg) = folder(
                b,
                &[
                    sized(
                        item(
                            "output:pool/p/private/author/sha256%3Aold/target/o1",
                            ItemKind::Output,
                            4 * DAY,
                        ),
                        109 * GB,
                    ),
                    sized(item("jobs/x.29", ItemKind::JobFolder, 4 * DAY), 2 * GB),
                    sized(item("cache:cargo-home", ItemKind::Cache, 4 * DAY), 5 * GB),
                    sized(item("artifact:gate:p:k", ItemKind::Artifact, 4 * DAY), GB),
                    sized(item("jobs/run.1", ItemKind::JobFolder, 4 * DAY), GB),
                ],
            );
            let mut policy = pol();
            policy.quota = Some(100 * GB);
            // the pool folder is a queued pin (the newest of its stage); the rest is a running job's and its inputs
            let pins = plan_pins(
                &["jobs/run.1"],
                &[
                    "output:pool/p/private/author/sha256%3Aold/target/o1",
                    "jobs/x.29",
                    "cache:cargo-home",
                    "artifact:gate:p:k",
                ],
                &[],
            );
            // a queued pin no longer holds a pool folder over the quota: it goes alone, the rest stays
            let (p, short) = plan_pass_noted(&reg, &policy, &pass_at(400 * GB, true), &pins);
            assert_eq!(
                plan_ids(&p),
                ["output:pool/p/private/author/sha256%3Aold/target/o1"]
            );
            assert_eq!(short, None);
            // a user's pin on it holds: nothing goes, and the holder is named
            let pins = plan_pins(
                &["jobs/run.1"],
                &["jobs/x.29", "cache:cargo-home", "artifact:gate:p:k"],
                &["output:pool/p/private/author/sha256%3Aold/target/o1"],
            );
            let (p, short) = plan_pass_noted(&reg, &policy, &pass_at(400 * GB, true), &pins);
            assert!(p.is_empty(), "{p:?}");
            let short = short.expect("the shortfall is told");
            assert_eq!(
                short.holder,
                Some(forseti::disk::plan::Holder {
                    id: "output:pool/p/private/author/sha256%3Aold/target/o1".to_string(),
                    bytes: 109 * GB,
                    by: forseti::disk::plan::HeldBy::UserPin,
                    ..Default::default()
                })
            );
            // the pool folder not a pin (dead): it goes first and alone
            let pins = plan_pins(
                &["jobs/run.1"],
                &["jobs/x.29", "cache:cargo-home", "artifact:gate:p:k"],
                &[],
            );
            let (p, short) = plan_pass_noted(&reg, &policy, &pass_at(400 * GB, true), &pins);
            assert_eq!(
                plan_ids(&p),
                ["output:pool/p/private/author/sha256%3Aold/target/o1"]
            );
            assert_eq!(short, None);
        })
        .unwrap();
    }

    // [D] tmpfs root (the proof run 10g, after the user removed a 109 GB pool folder by hand: every pass planned its
    // recorded folders, got "No such file or directory", kept them, stayed over the quota and removed other items) An
    // item whose folder is gone leaves the register at once, counts as removed with 0 bytes, teaches no ratio, and the
    // quota read from the register again is met: no other item goes.
    #[test]
    fn an_item_whose_folder_is_gone_leaves_the_register_and_the_quota_is_met_without_another_item()
    {
        saman::entry(|b| {
            let (t, mut reg) = folder(
                b,
                &[
                    sized(item("jobs/big.1", ItemKind::JobFolder, 4 * DAY), 50 * GB),
                    sized(item("jobs/other.1", ItemKind::JobFolder, 4 * DAY), 5 * GB),
                ],
            );
            // removed by hand, behind the register's back
            eitri::remove_tree(b, t.path(), &rel_of("jobs/big.1")).unwrap();
            let mut policy = pol();
            policy.quota = Some(10 * GB);
            let plan = [evict("jobs/big.1", 2), evict("jobs/other.1", 2)];
            let done = carry_out(
                b,
                &mut reg,
                &plan,
                &|_| false,
                &mut Means {
                    b,
                    df: &mut || Ok(high()),
                    io_full10: &mut calm,
                    policy: &policy,
                    log: &mut |_| {},
                },
            );
            assert_eq!(done.len(), 1, "the second removal is not needed: {done:?}");
            assert_eq!((done[0].refused.clone(), done[0].bytes), (None, 0));
            assert_eq!(done[0].freed, None, "no ratio learns from it");
            assert!(reg.get("jobs/big.1").is_none(), "it left the register");
            assert!(reg.get("jobs/other.1").is_some());
            assert!(eitri::fs::present(b, t.path().join(rel_of("jobs/other.1"))));
        })
        .unwrap();
    }

    // [D] tmpfs root (the proof run 10g: `podman image rm` of three images failed) An image that podman will not remove
    // is kept with its reason, and the plan goes on with the items after it.
    #[test]
    fn a_failed_image_removal_does_not_stop_the_plan() {
        saman::entry(|b| {
            let (t, mut reg) = folder(b, &[item("jobs/a.1", ItemKind::JobFolder, 4 * DAY)]);
            // an image id no podman has: its removal fails, whether or not podman is installed
            let hex = "0f".repeat(32);
            reg.add(
                b,
                image_item(&hex, "q.io/a@sha256:00", "p", NOW - 4 * DAY),
                Path::new(""),
            )
            .unwrap();
            let image = format!("image:{hex}");
            let plan = [evict(&image, 3), evict("jobs/a.1", 3)];
            let done = carry_out(
                b,
                &mut reg,
                &plan,
                &|_| false,
                &mut Means {
                    b,
                    df: &mut || Ok(low()),
                    io_full10: &mut calm,
                    policy: &pol(),
                    log: &mut |_| {},
                },
            );
            assert_eq!(done.len(), 2, "{done:?}");
            assert!(done[0].refused.is_some(), "the image stays: {:?}", done[0]);
            assert_eq!(
                done[1].refused, None,
                "the folder after it goes: {:?}",
                done[1]
            );
            assert!(!eitri::fs::present(b, t.path().join(rel_of("jobs/a.1"))));
        })
        .unwrap();
    }

    /// An artifact item ID that names podman image HEX, with its folder.
    fn artifact_with_image(b: &saman::Blocking, reg: &mut Register, id: &str, hex: &str) {
        let rel = rel_of(id);
        eitri::fs::create_dir_all(b, reg.root().join(&rel).join("x")).unwrap();
        reg.add(b, item(id, ItemKind::Artifact, 4 * DAY), &rel)
            .unwrap();
        reg.transition(b, id, Change::Image(hex.into()), NOW)
            .unwrap();
    }

    // [D] tmpfs root (runner disk owners design, test 15; B6; R4) An artifact whose podman image would not go leaves an
    // `image:<id>` item of its own, made before the removal and `Kept` with the refusal; a later pass removes it.
    #[test]
    fn a_failed_image_removal_keeps_an_image_item() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let mut reg = Register::open(b, t.path()).unwrap();
            let hex = "1f".repeat(32);
            artifact_with_image(b, &mut reg, "artifact:gate:p:a1", &hex);
            let id = "artifact:gate:p:a1";
            remove_one(b, &mut reg, id, &evict(id, 3), &|_| {
                Err(io::Error::other("image is in use by a container"))
            })
            .unwrap();
            assert!(reg.get(id).is_none(), "the artifact is gone");
            let image = format!("image:{hex}");
            assert!(matches!(
                reg.state(&image),
                Some(forseti::disk::state::ItemState::Kept {
                    why: forseti::disk::state::KeptWhy::Refused(_)
                })
            ));
            // the next pass plans the image item and podman lets it go
            remove_one(b, &mut reg, &image, &evict(&image, 3), &|_| Ok(())).unwrap();
            assert!(reg.get(&image).is_none());
        })
        .unwrap();
    }

    // [D] tmpfs root (test 16; R4) An image that two entries name goes only when the last of them goes.
    #[test]
    fn an_image_two_entries_name_stays_until_the_last_goes() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let mut reg = Register::open(b, t.path()).unwrap();
            let hex = "2f".repeat(32);
            artifact_with_image(b, &mut reg, "artifact:gate:p:a1", &hex);
            artifact_with_image(b, &mut reg, "artifact:gate:q:a1", &hex);
            let asked = std::cell::RefCell::new(Vec::new());
            let rm = |i: &str| {
                asked.borrow_mut().push(i.to_string());
                Ok(())
            };
            remove_one(
                b,
                &mut reg,
                "artifact:gate:p:a1",
                &evict("artifact:gate:p:a1", 3),
                &rm,
            )
            .unwrap();
            assert!(
                asked.borrow().is_empty(),
                "the image went while another entry names it: {:?}",
                asked.borrow()
            );
            remove_one(
                b,
                &mut reg,
                "artifact:gate:q:a1",
                &evict("artifact:gate:q:a1", 3),
                &rm,
            )
            .unwrap();
            assert_eq!(*asked.borrow(), std::slice::from_ref(&hex));
        })
        .unwrap();
    }

    // [D] tmpfs root (test 18; B7) A job folder of an image build that crashed before `done` holds the iidfile: its
    // removal reads the id first and drops the image, when no entry names it.
    #[test]
    fn a_job_folder_with_an_iidfile_drops_its_image() {
        saman::entry(|b| {
            let (t, mut reg) = folder(b, &[item("job:b.1", ItemKind::JobFolder, 4 * DAY)]);
            let hex = "3f".repeat(32);
            let dir = t.path().join(rel_of("job:b.1"));
            eitri::replace_file(
                b,
                &dir.join(crate::artifact::image::IIDFILE),
                format!("sha256:{hex}\n").as_bytes(),
            )
            .unwrap();
            let asked = std::cell::RefCell::new(Vec::new());
            remove_one(b, &mut reg, "job:b.1", &evict("job:b.1", 3), &|i| {
                asked.borrow_mut().push(i.to_string());
                Ok(())
            })
            .unwrap();
            assert_eq!(*asked.borrow(), std::slice::from_ref(&hex));
        })
        .unwrap();
    }

    /// An export staging item for key K with its folder (`claim`, `stream.tar`).
    fn staging(b: &saman::Blocking, reg: &mut Register, k: &str) -> (String, PathBuf) {
        let key = forseti::ArtifactKey(k.repeat(64));
        let id = crate::artifact::export::staging_id(forseti::artifact::Variant::Gate, "p", &key);
        let rel = Path::new("exports").join(format!("gate@{k}"));
        eitri::fs::create_dir_all(b, reg.root().join(&rel)).unwrap();
        eitri::replace_file(b, &reg.root().join(&rel).join("stream.tar"), b"tar").unwrap();
        reg.add(b, item(&id, ItemKind::Artifact, 4 * DAY), &rel)
            .unwrap();
        (id, rel)
    }

    // [D] tmpfs root, real flock (test 21; B9) A staging item that a copy still reads (its claim is held) is not removed,
    // though the first copy's release made it `Kept`.
    #[test]
    fn the_guard_keeps_a_staging_file_a_copy_still_reads() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let mut reg = Register::open(b, t.path()).unwrap();
            let (id, rel) = staging(b, &mut reg, "a");
            let claim = eitri::claim::take(b, &t.path().join(&rel).join("claim")).unwrap();
            let r = remove_one(b, &mut reg, &id, &evict(&id, 3), &|_| Ok(()));
            assert!(r.is_err(), "removed while a copy reads it");
            assert!(eitri::fs::present(
                b,
                t.path().join(&rel).join("stream.tar")
            ));
            drop(claim);
            remove_one(b, &mut reg, &id, &evict(&id, 3), &|_| Ok(())).unwrap();
            assert!(!eitri::fs::present(b, t.path().join(&rel)));
        })
        .unwrap();
    }

    // [D] tmpfs root, real flock (test 22; 2.3) A restart of this serve leaves a pool clone that another serve makes
    // (its folder's `hold` is held): the `Making` item stays.
    #[test]
    fn restart_keeps_a_pool_clone_another_serve_makes() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let mut reg = Register::open(b, t.path()).unwrap();
            let rel = Path::new("pool/p/private/author/tc/target/o1");
            eitri::fs::create_dir_all(b, t.path().join(rel).join("data")).unwrap();
            let id = "output:p/private/author/tc/target/o1";
            reg.transition(
                b,
                id,
                Change::Add {
                    item: item(id, ItemKind::Output, 0),
                    rel: rel.to_path_buf(),
                    making: true,
                },
                NOW,
            )
            .unwrap();
            let claim = eitri::claim::take(b, &t.path().join(rel).join("hold")).unwrap();
            restart(b, &mut reg);
            assert_eq!(
                reg.state(id),
                Some(forseti::disk::state::ItemState::Making),
                "a live maker's clone was trashed"
            );
            drop(claim);
            restart(b, &mut reg);
            assert_eq!(reg.state(id), None, "no live maker: the folder goes");
        })
        .unwrap();
    }

    // [D] tmpfs root, real flock (gap 1) An entry that is `Making` has no moment with no live claim: while the maker holds
    // its lock (taken before the entry) and the folder is not made yet, and again while the folder exists with no `hold`
    // yet, a restart pass of another serve never trashes it.
    #[test]
    fn a_restart_between_the_steps_of_a_pool_folders_making_never_trashes_it() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let mut reg = Register::open(b, t.path()).unwrap();
            let rel = Path::new("pool/p/private/author/tc/target/o1");
            let id = "output:p/private/author/tc/target/o1";
            // step 1: the maker's lock, nothing else
            let lock = take_lock(b, t.path(), id, false).unwrap();
            restart(b, &mut reg);
            // step 2: the entry, no folder yet
            reg.transition(
                b,
                id,
                Change::Add {
                    item: item(id, ItemKind::Output, 0),
                    rel: rel.to_path_buf(),
                    making: true,
                },
                NOW,
            )
            .unwrap();
            restart(b, &mut reg);
            assert_eq!(reg.state(id), Some(ItemState::Making), "no folder yet");
            // step 3: the folder, no `hold` yet
            eitri::fs::create_dir_all(b, t.path().join(rel).join("data")).unwrap();
            restart(b, &mut reg);
            assert_eq!(reg.state(id), Some(ItemState::Making), "no hold yet");
            // step 4: the hold is taken, the lock let go
            let hold = eitri::claim::take(b, &t.path().join(rel).join("hold")).unwrap();
            drop(lock);
            restart(b, &mut reg);
            assert_eq!(reg.state(id), Some(ItemState::Making), "the hold stands");
            drop(hold);
            restart(b, &mut reg);
            assert_eq!(reg.state(id), None, "no live maker: it goes");
        })
        .unwrap();
    }

    // [D] tmpfs root, real flock (test 23; 2.3) A restart leaves a staging item that another serve's copy holds (its claim
    // is held), and releases it when no claim is.
    #[test]
    fn restart_keeps_an_export_another_serve_holds() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let mut reg = Register::open(b, t.path()).unwrap();
            let (id, rel) = staging(b, &mut reg, "b");
            reg.transition(b, &id, Change::State(Event::Hold("copy c1".into())), NOW)
                .unwrap();
            let claim = eitri::claim::take(b, &t.path().join(&rel).join("claim")).unwrap();
            restart(b, &mut reg);
            assert!(
                matches!(
                    reg.state(&id),
                    Some(forseti::disk::state::ItemState::Held { .. })
                ),
                "another serve's copy lost its hold: {:?}",
                reg.state(&id)
            );
            drop(claim);
            restart(b, &mut reg);
            assert!(matches!(
                reg.state(&id),
                Some(forseti::disk::state::ItemState::Kept { .. })
            ));
        })
        .unwrap();
    }

    // [D] tmpfs root, real flocks (spec §6.1): a slot's checkout, git dir and build dir go into one trash folder, its
    // build dir's item with it
    #[test]
    fn a_slot_and_its_git_and_build_dirs_go_together() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let root = t.path();
            let mut reg = Register::open(b, root).unwrap();
            for d in ["slots", "slots-git", "slots-target"] {
                eitri::fs::create_dir_all(b, root.join(d).join("s1").join("x")).unwrap();
            }
            reg.add(
                b,
                item("slot:s1", ItemKind::Slot, 4 * DAY),
                Path::new("slots/s1"),
            )
            .unwrap();
            reg.add(
                b,
                item("build:s1", ItemKind::BuildDir, 4 * DAY),
                Path::new("slots-target/s1"),
            )
            .unwrap();
            // a job reads the slot: nothing moves
            let reader = Locks::of(&slot_paths(root, "s1").unwrap()).read(b).unwrap();
            assert!(trash(b, &mut reg, "slot:s1", &evict("slot:s1", 3)).is_err());
            assert!(eitri::fs::present(b, root.join("slots/s1/x")));
            drop(reader);
            let tr = trash(b, &mut reg, "slot:s1", &evict("slot:s1", 3)).unwrap();
            for d in ["slots", "slots-git", "slots-target"] {
                assert!(!eitri::fs::present(b, root.join(d).join("s1")), "{d}");
            }
            let moved: Vec<bool> = (0..3)
                .map(|i| eitri::fs::present(b, root.join(&tr).join(i.to_string()).join("x")))
                .collect();
            assert_eq!(moved, [true, true, true]);
            empty(b, &mut reg, "slot:s1").unwrap();
            assert!(reg.get("slot:s1").is_none());
            assert!(reg.get("build:s1").is_none());
            assert!(!eitri::fs::present(b, root.join(&tr)));
        })
        .unwrap();
    }

    // [D] tmpfs root, real flocks (spec §6.1): a pool folder may go now, under its partition's lock: a borrow that holds
    // the lock, or a job that holds the folder, keeps it
    #[test]
    fn a_pool_folder_goes_under_its_partition_lock() {
        saman::entry(|b| {
            use crate::sync::outputs::{Pool, PoolSlot};
            let t = tempfile::tempdir().unwrap();
            let root = t.path();
            let mut pool = Pool::open(b, root, 2, 80 * GB).unwrap();
            let k = PoolSlot {
                project: "p".into(),
                trust: JobTrust::Private,
                role: forseti::Role::Author,
                toolchain: "tc".into(),
                output: "target".into(),
                lock: None,
            };
            let decl = forseti::OutputDecl {
                name: "target".into(),
                path: "target".into(),
                point: forseti::Point::Env("OUT".into()),
                mtime: false,
                reuse: forseti::Reuse::Always,
                trim: Default::default(),
            };
            let src = tempfile::tempdir().unwrap();
            let lease = pool.borrow(b, &k, &decl, src.path(), "w", &[]).unwrap();
            let id = lease.id.clone();
            let dir = lease.path.parent().unwrap().to_path_buf();
            // held by a job: kept
            let mut reg = Register::open(b, root).unwrap();
            assert!(trash(b, &mut reg, &id, &evict(&id, 3)).is_err());
            assert!(eitri::fs::present(b, &dir));
            pool.release(b, lease, "w", &[]).unwrap();
            // a borrow holds the partition: kept
            let gate = eitri::open_lock(b, &dir.parent().unwrap().join("lock"), 0o600).unwrap();
            rustix::fs::flock(&gate, rustix::fs::FlockOperation::LockExclusive).unwrap();
            let mut reg = Register::open(b, root).unwrap();
            assert!(trash(b, &mut reg, &id, &evict(&id, 3)).is_err());
            assert!(eitri::fs::present(b, &dir));
            drop(gate);
            let tr = trash(b, &mut reg, &id, &evict(&id, 3)).unwrap();
            assert!(!eitri::fs::present(b, &dir));
            empty(b, &mut reg, &id).unwrap();
            assert!(!eitri::fs::present(b, root.join(&tr)));
            assert!(reg.get(&id).is_none());
        })
        .unwrap();
    }

    // [D] tmpfs root, real flocks (C10 of the concurrency audit): a folder the guard moved to the trash keeps its number
    // until its removal ends. A borrow between the move and the end takes a new number, so the entry of the folder in the
    // trash and the entry of the folder a job holds are two, and the end of the removal drops only its own.
    #[test]
    fn a_number_in_the_trash_is_not_borrowed_before_its_removal_ends() {
        saman::entry(|b| {
            use crate::sync::outputs::{Pool, PoolSlot};
            let t = tempfile::tempdir().unwrap();
            let root = t.path();
            let mut pool = Pool::open(b, root, 2, 80 * GB).unwrap();
            let k = PoolSlot {
                project: "p".into(),
                trust: JobTrust::Private,
                role: forseti::Role::Author,
                toolchain: "tc".into(),
                output: "target".into(),
                lock: None,
            };
            let decl = forseti::OutputDecl {
                name: "target".into(),
                path: "target".into(),
                point: forseti::Point::Env("OUT".into()),
                mtime: false,
                reuse: forseti::Reuse::Always,
                trim: Default::default(),
            };
            let src = tempfile::tempdir().unwrap();
            let first = pool.borrow(b, &k, &decl, src.path(), "w", &[]).unwrap();
            let id = first.id.clone();
            pool.release(b, first, "w", &[]).unwrap();
            let mut reg = Register::open(b, root).unwrap();
            let tr = trash(b, &mut reg, &id, &evict(&id, 3)).unwrap();
            // a job borrows while the removal's slices still run
            let second = pool.borrow(b, &k, &decl, src.path(), "w", &[]).unwrap();
            assert_ne!(second.id, id, "the number in the trash is taken again");
            empty(b, &mut reg, &id).unwrap();
            assert!(!eitri::fs::present(b, root.join(&tr)));
            let reg = Register::open(b, root).unwrap();
            assert!(
                reg.get(&second.id).is_some(),
                "the folder a job holds is still registered after the other's removal ended"
            );
            pool.release(b, second, "w", &[]).unwrap();
        })
        .unwrap();
    }

    /// A removal the hub ordered (no floor: carried out whatever the free space).
    fn ordered(id: &str) -> fplan::Evict {
        fplan::Evict {
            id: id.into(),
            step: 0,
            why: fplan::Why::Ordered("test".into()),
            score: None,
            rule: "reclaim".into(),
        }
    }

    // [D] tmpfs root, real flocks (RF1)
    #[test]
    fn a_held_slot_is_never_evicted_even_when_ordered() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let root = t.path();
            let mut reg = Register::open(b, root).unwrap();
            for sid in ["read", "built", "live", "free"] {
                for d in ["slots", "slots-git", "slots-target"] {
                    eitri::fs::create_dir_all(b, root.join(d).join(sid).join("x")).unwrap();
                }
                reg.add(
                    b,
                    item(&format!("slot:{sid}"), ItemKind::Slot, 9 * DAY),
                    &Path::new("slots").join(sid),
                )
                .unwrap();
                reg.add(
                    b,
                    item(&format!("build:{sid}"), ItemKind::BuildDir, 9 * DAY),
                    &Path::new("slots-target").join(sid),
                )
                .unwrap();
            }
            let p = |sid: &str| slot_paths(root, sid).unwrap();
            let reader = Locks::of(&p("read")).read(b).unwrap();
            let builder = Locks::of(&p("built")).target(b).unwrap();
            let order: Vec<fplan::Evict> = ["read", "built", "live", "free"]
                .iter()
                .flat_map(|sid| {
                    [
                        ordered(&format!("build:{sid}")),
                        ordered(&format!("slot:{sid}")),
                    ]
                })
                .collect();
            let mut logged = Vec::new();
            let done = carry_out(
                b,
                &mut reg,
                &order,
                &|id| id.ends_with(":live"),
                &mut Means {
                    b,
                    df: &mut || Ok(low()),
                    io_full10: &mut calm,
                    policy: &pol(),
                    log: &mut |e| logged.push(e.clone()),
                },
            );
            drop((reader, builder));
            assert_eq!(done, logged, "every outcome is logged");
            let kept: Vec<&str> = done
                .iter()
                .filter(|e| e.refused.is_some())
                .map(|e| e.id.as_str())
                .collect();
            assert_eq!(
                kept,
                [
                    "build:read",
                    "slot:read",
                    "build:built",
                    "slot:built",
                    "build:live",
                    "slot:live"
                ]
            );
            for sid in ["read", "built", "live"] {
                for d in ["slots", "slots-git", "slots-target"] {
                    assert!(
                        eitri::fs::present(b, root.join(d).join(sid).join("x")),
                        "{d}/{sid}"
                    );
                }
            }
            for d in ["slots", "slots-git", "slots-target"] {
                assert!(
                    !eitri::fs::present(b, root.join(d).join("free")),
                    "{d}/free"
                );
            }
            assert!(reg.get("slot:free").is_none() && reg.get("build:free").is_none());
            assert!(reg.get("slot:read").is_some());
        })
        .unwrap();
    }

    // [D] tmpfs root
    #[test]
    fn an_item_behind_a_symlink_or_outside_the_root_is_never_removed() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let root = t.path().join("runner");
            let outside = t.path().join("outside");
            eitri::fs::create_dir_all(b, outside.join("x")).unwrap();
            eitri::replace_file(
                b,
                std::path::Path::new(&outside.join("sentinel")),
                "keep\n".as_bytes(),
            )
            .unwrap();
            eitri::replace_file(
                b,
                std::path::Path::new(&outside.join("x/sentinel")),
                "keep\n".as_bytes(),
            )
            .unwrap();
            eitri::fs::create_dir_all(b, root.join("jobs/a.1")).unwrap();
            // links a job could leave in its folder: removed as links, never followed
            eitri::fs::symlink(b, &outside, root.join("jobs/a.1/dir-link")).unwrap();
            eitri::fs::symlink(b, outside.join("sentinel"), root.join("jobs/a.1/file-link"))
                .unwrap();
            // a link where the runner's own folder belongs
            eitri::fs::symlink(b, &outside, root.join("artifacts")).unwrap();
            let mut reg = Register::open(b, &root).unwrap();
            reg.add(
                b,
                item("jobs/a.1", ItemKind::JobFolder, 9 * DAY),
                Path::new("jobs/a.1"),
            )
            .unwrap();
            reg.add(
                b,
                item("artifacts/x", ItemKind::Artifact, 9 * DAY),
                Path::new("artifacts/x"),
            )
            .unwrap();
            reg.add(
                b,
                item("slot:x", ItemKind::Slot, 9 * DAY),
                Path::new("slots/x"),
            )
            .unwrap();
            // a register edited by hand to name paths outside the folder: the guard refuses them as it finds them
            let text = eitri::read_string(
                b,
                std::path::Path::new(&root.join(super::super::register::FILE)),
                eitri::SMALL_FILE,
            )
            .unwrap();
            let text = text.replacen("\"slots/x\"", "\"../outside/x\"", 1);
            eitri::replace_file(
                b,
                std::path::Path::new(&root.join(super::super::register::FILE)),
                AsRef::<[u8]>::as_ref(&text),
            )
            .unwrap();
            let mut reg = Register::open(b, &root).unwrap();
            let mut hand = reg.get("slot:x").unwrap().0;
            hand.id = "abs".into();
            hand.kind = ItemKind::Output;
            let text = eitri::read_string(
                b,
                std::path::Path::new(&root.join(super::super::register::FILE)),
                eitri::SMALL_FILE,
            )
            .unwrap();
            let entry = serde_json::json!({"item": hand, "rel": outside.join("x")});
            let mut v: serde_json::Value = serde_json::from_str(&text).unwrap();
            v["items"].as_array_mut().unwrap().push(entry);
            eitri::replace_file(
                b,
                std::path::Path::new(&root.join(super::super::register::FILE)),
                AsRef::<[u8]>::as_ref(&v.to_string()),
            )
            .unwrap();
            reg = Register::open(b, &root).unwrap();

            let order: Vec<fplan::Evict> = ["jobs/a.1", "artifacts/x", "slot:x", "abs"]
                .iter()
                .map(|id| ordered(id))
                .collect();
            let done = carry_out(
                b,
                &mut reg,
                &order,
                &|_| false,
                &mut Means {
                    b,
                    df: &mut || Ok(low()),
                    io_full10: &mut calm,
                    policy: &pol(),
                    log: &mut |_| {},
                },
            );
            let refused: Vec<&str> = done
                .iter()
                .filter(|e| e.refused.is_some())
                .map(|e| e.id.as_str())
                .collect();
            assert_eq!(refused, ["artifacts/x", "slot:x", "abs"], "{done:?}");
            assert!(
                !eitri::fs::present(b, root.join("jobs/a.1")),
                "the job folder goes"
            );
            assert_eq!(
                eitri::read_string(
                    b,
                    std::path::Path::new(&outside.join("sentinel")),
                    eitri::SMALL_FILE
                )
                .unwrap(),
                "keep\n"
            );
            assert_eq!(
                eitri::read_string(
                    b,
                    std::path::Path::new(&outside.join("x/sentinel")),
                    eitri::SMALL_FILE
                )
                .unwrap(),
                "keep\n"
            );
            assert_eq!(eitri::fs::read_dir(b, &outside).unwrap().count(), 2);
        })
        .unwrap();
    }

    /// A clock whose sleeps pass at once and move it by their length.
    struct Fast(AtomicU64);

    impl stund::Provider for Fast {
        fn sleep(
            &self,
            d: Duration,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
            self.0.fetch_add(d.as_millis() as u64, Ordering::SeqCst);
            Box::pin(std::future::ready(()))
        }
        fn now(&self) -> Duration {
            Duration::from_millis(self.0.load(Ordering::SeqCst))
        }
    }

    // [D] tmpfs root, a fixture PSI, a test clock: a removal over the quota (step 2) waits on IO pressure as the
    // ones of steps 4 to 6 do; one for the stop floor (step 1) does not
    #[test]
    fn a_removal_over_the_quota_waits_on_io_pressure() {
        saman::entry(|b| {
            let clock = Arc::new(Fast(AtomicU64::new(0)));
            let _c = stund::on_this_thread(clock.clone());
            let items = [
                item("jobs/a.1", ItemKind::JobFolder, 9 * DAY),
                item("jobs/b.1", ItemKind::JobFolder, 9 * DAY),
            ];
            let (_t, mut reg) = folder(b, &items);
            let mut run = |id: &str, step: u8| {
                carry_out(
                    b,
                    &mut reg,
                    &[evict(id, step)],
                    &|_| false,
                    &mut Means {
                        b,
                        df: &mut || Ok(low()),
                        io_full10: &mut || 90.0,
                        policy: &pol(),
                        log: &mut |_| {},
                    },
                )
            };
            run("jobs/b.1", 1);
            assert_eq!(stund::now(), Duration::ZERO);
            run("jobs/a.1", 2);
            assert_eq!(stund::now(), Duration::from_secs(60));
        })
        .unwrap();
    }

    // [D] tmpfs root, a fixture PSI, a test clock
    #[test]
    fn removal_waits_on_io_pressure_at_most_60s() {
        saman::entry(|b| {
            let clock = Arc::new(Fast(AtomicU64::new(0)));
            let _c = stund::on_this_thread(clock.clone());
            let items = [
                item("jobs/a.1", ItemKind::JobFolder, 9 * DAY),
                item("jobs/b.1", ItemKind::JobFolder, 9 * DAY),
            ];
            let (t, mut reg) = folder(b, &items);
            // IO stays at 90 %: the removal waits 60 s, then goes
            let reads = Cell::new(0);
            let mut hot = || {
                reads.set(reads.get() + 1);
                90.0
            };
            // a removal of step 4 (between jobs) is paced; one for free space is not
            let p = [evict("jobs/a.1", 4)];
            let done = carry_out(
                b,
                &mut reg,
                &p,
                &|_| false,
                &mut Means {
                    b,
                    df: &mut || Ok(low()),
                    io_full10: &mut hot,
                    policy: &pol(),
                    log: &mut |_| {},
                },
            );
            assert_eq!(done[0].refused, None);
            assert_eq!(stund::now(), Duration::from_secs(60));
            assert_eq!(reads.get(), 61);
            assert!(!eitri::fs::present(b, t.path().join("jobs/jobs_a.1")));
            // IO calms after 3 s: the removal goes then
            let mut io = [10.0, 30.0, 30.0, 30.0].to_vec();
            let p = [evict("jobs/b.1", 4)];
            carry_out(
                b,
                &mut reg,
                &p,
                &|_| false,
                &mut Means {
                    b,
                    df: &mut || Ok(low()),
                    io_full10: &mut || io.pop().unwrap(),
                    policy: &pol(),
                    log: &mut |_| {},
                },
            );
            assert_eq!(stund::now(), Duration::from_secs(63));
            assert!(!eitri::fs::present(b, t.path().join("jobs/jobs_b.1")));
        })
        .unwrap();
    }

    // [D] tmpfs root (C22 7c: one tree removal ran whole, and the wait for IO pressure was only between items) A tree
    // larger than the policy's slice is removed in slices, and the wait for a quiet disk runs between them, so one big
    // folder never holds the pass for as long as its removal takes; one under the floor goes without a wait
    #[test]
    fn a_tree_larger_than_a_slice_is_removed_in_slices_with_the_io_wait_between_them() {
        saman::entry(|b| {
            let (t, mut reg) = folder(b, &[item("jobs/a.1", ItemKind::JobFolder, 9 * DAY)]);
            for f in 0..6 {
                eitri::fs::write(
                    b,
                    t.path().join(format!("jobs/jobs_a.1/x/f{f}")),
                    vec![1u8; 16 * 1024],
                )
                .unwrap();
            }
            let mut policy = pol();
            policy.slice_bytes = 32 * 1024;
            let reads = Cell::new(0);
            let mut calm_counted = || {
                reads.set(reads.get() + 1);
                0.0
            };
            let done = carry_out(
                b,
                &mut reg,
                &[evict("jobs/a.1", 4)],
                &|_| false,
                &mut Means {
                    b,
                    df: &mut || Ok(low()),
                    io_full10: &mut calm_counted,
                    policy: &policy,
                    log: &mut |_| {},
                },
            );
            assert_eq!(done[0].refused, None);
            assert!(!eitri::fs::present(b, t.path().join("jobs/jobs_a.1")));
            // one read before the item, then one after each slice but the last: 6 files of 16 KiB in slices of 32 KiB
            assert!(
                (3..=8).contains(&reads.get()),
                "the IO pressure was read {} times",
                reads.get()
            );
        })
        .unwrap();
    }

    // [D] tmpfs root
    #[test]
    fn an_unknown_item_is_never_removed_even_when_ordered() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            eitri::fs::create_dir_all(b, t.path().join("jobs/stray/x")).unwrap();
            let mut reg = Register::open(b, t.path()).unwrap();
            assert_eq!(reg.reconcile(b).len(), 1);
            let done = carry_out(
                b,
                &mut reg,
                &[ordered("unknown:jobs/stray")],
                &|_| false,
                &mut Means {
                    b,
                    df: &mut || Ok(low()),
                    io_full10: &mut calm,
                    policy: &pol(),
                    log: &mut |_| {},
                },
            );
            assert!(done[0].refused.is_some());
            assert!(eitri::fs::present(b, t.path().join("jobs/stray/x")));
            // no free space, a zero quota, every age past: still never planned
            let quota = DiskPolicy {
                quota: Some(0),
                ..pol()
            };
            let pass = Pass {
                now: NOW + 99 * DAY,
                ..pass_at(0, true)
            };
            assert!(plan_pass(&reg, &quota, &pass, &PlanPins::default()).is_empty());
        })
        .unwrap();
    }

    // [D] pure: an image artifact's pull of a digest the project's list lacks is refused, naming the list
    #[test]
    fn a_pull_outside_the_allow_list_is_refused() {
        let d = "b".repeat(64);
        let e = check_pull(
            &format!("good.example/x@sha256:{d}"),
            None,
            &[format!("sha256:{}", "c".repeat(64))],
        )
        .unwrap_err();
        assert!(e.to_string().contains("allow-list"), "{e}");
        assert!(
            check_pull(&format!("good.example/x@sha256:{d}"), None, &[]).is_err(),
            "an empty list allows nothing"
        );
    }

    // [D] pure (runners batch 2): the runner reads the hub's own `image` list, digests, as the hub does: a pull is
    // allowed by its digest on the list, or by the index that lists it; a list of repositories (the old runner-side
    // format) allows nothing
    #[test]
    fn a_pull_is_allowed_by_its_digest_or_its_index_on_the_hubs_list() {
        let d = "a".repeat(64);
        let idx = format!("sha256:{}", "e".repeat(64));
        let reference = format!("registry.example/img@sha256:{d}");
        check_pull(&reference, None, &[format!("sha256:{d}")]).unwrap();
        check_pull(&reference, Some(&idx), std::slice::from_ref(&idx)).unwrap();
        assert!(check_pull(&reference, None, std::slice::from_ref(&idx)).is_err());
        assert!(
            check_pull(&reference, None, &["registry.example/img".to_string()]).is_err(),
            "a repository is not an entry"
        );
    }

    // [D] pure
    #[test]
    fn pulls_take_digests_from_the_allow_list_only() {
        let d = "a".repeat(64);
        let allow = vec![format!("sha256:{d}")];
        check_pull(
            &format!("registry.fedoraproject.org/fedora@sha256:{d}"),
            None,
            &allow,
        )
        .unwrap();
        for bad in [
            "registry.fedoraproject.org/fedora:45".to_string(),
            "registry.fedoraproject.org/fedora".to_string(),
            format!(
                "registry.fedoraproject.org/fedora@sha256:{}",
                "a".repeat(63)
            ),
            format!("-registry.fedoraproject.org/fedora@sha256:{d}"),
        ] {
            assert!(check_pull(&bad, None, &allow).is_err(), "{bad}");
        }
        let i = image_item("ab12", &format!("q.io/x@sha256:{d}"), "p", 5);
        assert_eq!(
            (i.id.as_str(), i.name.as_deref()),
            ("image:ab12", Some("q.io/x"))
        );
    }

    /// A `df` that reads from SEQ, last element first, then keeps the first read.
    fn seq(mut reads: Vec<Df>) -> impl FnMut() -> villa::Result<Df> {
        move || {
            Ok(if reads.len() > 1 {
                reads.pop().unwrap()
            } else {
                reads[0]
            })
        }
    }

    // [D] tmpfs root, a fixture df
    #[test]
    fn freed_is_the_statvfs_delta() {
        saman::entry(|b| {
            let items = [item("jobs/a.1", ItemKind::JobFolder, 4 * DAY)];
            let (_t, mut reg) = folder(b, &items);
            let p = [ordered("jobs/a.1")];
            // the folder measured 1 GB; the filesystem gave back 4 GB around the removal (shared extents, say)
            let after = Df {
                total: 500 * GB,
                avail: 14 * GB,
            };
            let mut df = seq(vec![after, low()]);
            let done = carry_out(
                b,
                &mut reg,
                &p,
                &|_| false,
                &mut Means {
                    b,
                    df: &mut df,
                    io_full10: &mut calm,
                    policy: &pol(),
                    log: &mut |_| {},
                },
            );
            assert_eq!(done.len(), 1);
            assert_eq!((done[0].bytes, done[0].freed), (GB, Some(4 * GB)));
            // a refusal frees nothing and reads nothing
            let (_t2, mut reg2) = folder(b, &items);
            let kept = carry_out(
                b,
                &mut reg2,
                &p,
                &|_| true,
                &mut Means {
                    b,
                    df: &mut seq(vec![low()]),
                    io_full10: &mut calm,
                    policy: &pol(),
                    log: &mut |_| {},
                },
            );
            assert_eq!((kept[0].refused.is_some(), kept[0].freed), (true, None));
            // a failing statvfs leaves it unread, and the removal stands
            let (_t3, mut reg3) = folder(b, &items);
            let unread = carry_out(
                b,
                &mut reg3,
                &p,
                &|_| false,
                &mut Means {
                    b,
                    df: &mut || Err(villa::Error::io("statvfs")),
                    io_full10: &mut calm,
                    policy: &pol(),
                    log: &mut |_| {},
                },
            );
            assert_eq!(
                (unread[0].refused.as_deref(), unread[0].freed),
                (None, None)
            );
        })
        .unwrap();
    }

    // [D] tmpfs root
    #[test]
    fn a_read_only_tree_is_removed() {
        saman::entry(|b| {
            use std::os::unix::fs::PermissionsExt;
            let t = tempfile::tempdir().unwrap();
            let root = t.path();
            // an elpa-like tree: files and folders without write permission, one folder without any
            let tree = root.join("slots-target/s1/pkg/sub");
            eitri::fs::create_dir_all(b, &tree).unwrap();
            eitri::replace_file(b, std::path::Path::new(&tree.join("a.el")), "x".as_bytes())
                .unwrap();
            eitri::replace_file(
                b,
                std::path::Path::new(&root.join("slots-target/s1/pkg/b.el")),
                "y".as_bytes(),
            )
            .unwrap();
            let mode = |p: &Path, m| {
                eitri::fs::set_permissions(b, p, fs::Permissions::from_mode(m)).unwrap()
            };
            mode(&tree.join("a.el"), 0o444);
            mode(&tree, 0o555);
            let closed = root.join("slots-target/s1/pkg/closed");
            eitri::fs::create_dir_all(b, closed.join("in")).unwrap();
            mode(&closed.join("in"), 0o500);
            mode(&closed, 0o000);
            mode(&root.join("slots-target/s1/pkg"), 0o555);
            remove_beneath(b, root, Path::new("slots-target/s1")).expect("a read-only tree goes");
            assert!(!eitri::fs::present(b, root.join("slots-target/s1")));
            // a link is still removed as a link, and what it pointed at stays
            let keep = root.join("keep");
            eitri::fs::create_dir_all(b, &keep).unwrap();
            eitri::fs::create_dir_all(b, root.join("slots-target/s2")).unwrap();
            eitri::fs::symlink(b, &keep, root.join("slots-target/s2/l")).unwrap();
            remove_beneath(b, root, Path::new("slots-target/s2")).unwrap();
            assert!(eitri::fs::present(b, &keep));
        })
        .unwrap();
    }

    // [D] a tree another uid of the user's range owns is removed in the user's namespace, one file system only
    #[test]
    fn a_tree_of_another_uid_is_removed_through_podman_unshare() {
        assert_eq!(
            unshare_rm_args("/r/jobs/x1.1"),
            [
                "unshare",
                "rm",
                "-rf",
                "--one-file-system",
                "--",
                "/r/jobs/x1.1"
            ]
        );
    }
}
