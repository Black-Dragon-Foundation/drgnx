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

use forseti::disk::folder::{Event as FolderEvent, Phase};
use forseti::disk::pace as fpace;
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
// fixed: unit — bytes in a decimal gigabyte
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

/// [`plan_pass`], and the first [`fplan::Shortfall`]: a budget (the quota, a kind's `max`, `total`) that the items that
/// may go cannot meet (the plan then takes no live item for it).
pub fn plan_pass_noted(
    reg: &Register,
    policy: &DiskPolicy,
    pass: &Pass,
    pins: &PlanPins,
) -> (Vec<fplan::Evict>, Option<fplan::Shortfall>) {
    let items = reg.kept();
    let (mut out, short) = fplan::plan_noted(pass, &items, pins, policy);
    let short = short.into_iter().next();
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
/// work), DF (the disk's free space, read again at each removal), LOOK (the IO pressure of the runner's one look), the
/// POLICY, and LOG, which takes each outcome. A function at the argument limit carries the token in its context.
pub struct Means<'a> {
    pub b: &'a saman::Blocking,
    pub df: &'a mut dyn FnMut() -> villa::Result<Df>,
    /// The IO full share of `serve`'s one look, percent (none: the machine gives no IO pressure). `None` asks for the last
    /// closed window at once; `Some(d)` waits at most D for the next window to close, and at D asks the look for one more
    /// read (a pressure that falls sends no event) and gives the last value it knows. The guard never reads a pressure
    /// file itself.
    pub look: &'a mut dyn FnMut(Option<Duration>) -> Option<f64>,
    pub policy: &'a DiskPolicy,
    pub log: &'a mut dyn FnMut(&Evicted),
}

/// Carries out PLAN on REG's runner folder with M (runner disk spec §6.1). Steps 1 and 3 re-read M's `df` (plus the
/// trash not yet emptied) before each removal and stop once their floor is met; before each removal of steps 2 to 6 and
/// between its slices, the pace ([`forseti::disk::pace::step`]) decides on M's `look` whether the slice goes or waits for
/// the next closed window, `pace-max` at most. Each item is re-checked first: one not in the register, an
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
                    pace(m.look, policy);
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
                            pace(m.look, policy);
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
    // a part of a result: a job that needs the result keeps it
    if let Err(e) = super::results::let_go(b, reg, id) {
        refuse(b, reg, id, evict, &e.to_string());
        return Err(io::Error::other(e));
    }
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
    } else if super::results::part_of(&item.id).is_some() {
        Some(rel.join(super::results::LOCK))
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
#[cfg(feature = "runner")]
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
pub(crate) fn claim_live(b: &saman::Blocking, reg: &Register, id: &str) -> bool {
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
    _files: Vec<eitri::LockFile>,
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
/// at a path or in its parents is refused (`eitri::rename_dir`, `rename_file`), so nothing outside the folder moves. A
/// `<i>` that is taken (a trash name a register from before the fix gave twice: another removal's files are there) gives
/// `<i>-<k>`: the whole trash folder is emptied, whatever its names.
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
        let to = std::iter::once(i.to_string())
            .chain((1u32..).map(|k| format!("{i}-{k}")))
            .map(|n| into.join(n))
            .find(|p| !eitri::fs::present(b, p))
            .unwrap_or_else(|| into.join(i.to_string()));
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
/// does), so a big tree of that kind is not cut. Gone already counts as removed. It runs at the idle I/O class, so the
/// jobs' reads and writes go first (`draugr::ioclass`; no effect under the block scheduler `none`).
fn remove_tree_sliced(
    b: &saman::Blocking,
    root: &Path,
    rel: &Path,
    slicing: &mut Slicing<'_>,
) -> io::Result<()> {
    let _idle = match draugr::ioclass::IoIdle::enter() {
        Ok(g) => Some(g),
        Err(e) => {
            tracing::warn!(error = %e, "the disk guard: the idle I/O class");
            None
        }
    };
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
/// holder was this runner's, which stopped). A folder set aside keeps its files until the first look ([`empty_aside`]).
/// Returns how many items it acted on.
pub fn restart(b: &saman::Blocking, reg: &mut Register) -> usize {
    let boot = reg.boot().to_string();
    restart_on_boot(b, reg, &boot)
}

/// [`restart`] on the machine whose boot id is BOOT now. A boot id other than the one the register saw last (none:
/// the first start) is a reboot: each folder's record takes it (the reboot rule: a folder whose own files no sync covered
/// goes, and a layer that no sync covered leaves its folder, docs/develop/sleipnir.md "Known durable"), free folders too.
/// The register keeps BOOT after the pass.
pub fn restart_on_boot(b: &saman::Blocking, reg: &mut Register, boot: &str) -> usize {
    restart_while(b, reg, boot, &mut |_| true).unwrap_or(0)
}

/// [`restart_on_boot`], as long as STEP, which hears each item before the pass comes to it, says that it goes on. None: the
/// pass stopped between two items. The register then keeps the boot id it had, so the next pass sees the same reboot for
/// the items that are left; what this one did stands, and the next one finds nothing to do there.
pub fn restart_while(
    b: &saman::Blocking,
    reg: &mut Register,
    boot: &str,
    step: &mut dyn FnMut(&str) -> bool,
) -> Option<usize> {
    if let Err(e) = super::results::restart(b, reg, boot) {
        tracing::warn!(error = %e, "the disk guard: the results of the builds could not be restarted");
    }
    let rebooted = !reg.boot().is_empty() && reg.boot() != boot;
    let acted = restart_pass(b, reg, rebooted, step)?;
    if reg.boot() != boot
        && let Err(e) = reg.set_boot(b, boot)
    {
        tracing::warn!(error = %e, "the disk guard: the boot id was not kept");
    }
    Some(acted)
}

/// The pass of [`restart_while`] over the register's folders and items, then the sweeps of the runner folder.
fn restart_pass(
    b: &saman::Blocking,
    reg: &mut Register,
    rebooted: bool,
    step: &mut dyn FnMut(&str) -> bool,
) -> Option<usize> {
    let mut acted = 0;
    let now = epoch_s();
    // a pool folder's record first (output-folder review 6.6): a lent folder that no `job-exec` holds crashed, a change
    // that did not end is interrupted, except a merge, which resumes from its record (each entry is in one place after
    // each rename). The item state is set in the same transition, so the item pass below finds `Held` only for a job that
    // is alive.
    let ids: Vec<String> = reg.states().into_iter().map(|(id, _)| id).collect();
    for id in ids {
        let Some(folder) = reg.folder(&id) else {
            continue;
        };
        // after a reboot a free folder takes the restart too: what it holds may not be on the disk
        if folder.phase == Phase::Free && !(rebooted && folder.lost_to_reboot()) {
            continue;
        }
        if !step(&format!("the disk register: {id}")) {
            return None;
        }
        let hold_live = claim_live(b, reg, &id);
        // a layer is live while its lock is held: the record closes the others (10.3)
        let live_layers = super::outputs::live_layers(b, reg.root(), &id, &folder);
        // the stacks of the views it closes, by the record, before it closes them (P6 B)
        super::outputs::stack::unmount_dead_views(b, reg.root(), &id, &folder, &live_layers);
        if let Err(e) = reg.folder_event(b, &id, None, |_| FolderEvent::Restart {
            hold_live,
            live_layers,
            rebooted,
        }) {
            tracing::warn!(id, error = %e, "the disk guard: a folder's record could not be restarted");
            continue;
        }
        acted += 1;
        if let Some(words) = reg.folder(&id).and_then(|now| folder.dropped(&now)) {
            annall::eline!("sleipnir serve: the restart: {id}: {words}");
        }
        // a job that died with the runner had no release, so its folder is owed the walk that a release owes (its tool may
        // have copied a read-only input, over which the next job cannot write)
        if folder.phase == Phase::Lent
            && reg
                .folder(&id)
                .is_some_and(|f| f.phase == Phase::Free && !f.is_lost())
            && let Err(e) = reg.folder_event(b, &id, None, |_| FolderEvent::SettleBegin)
        {
            tracing::warn!(id, error = %e, "the disk guard: a folder's walk could not be recorded");
        }
        // a merge that did not end stays `Changing(Merge)` and resumes (the settle scheduler's resumable merges): the
        // layers the record no longer names (merged by a `MergeStep`) go like any other
        if let Some(now) = reg.folder(&id) {
            super::outputs::sweep_layers(b, reg.root(), &id, &now);
        }
    }
    for (id, state) in reg.states() {
        let todo = on_restart(&state);
        if !matches!(todo, RestartStep::Stay) && !step(&format!("the disk register: {id}")) {
            return None;
        }
        let r = match todo {
            RestartStep::Stay => continue,
            // its files go after the start, by the guard's class ([`empty_aside`])
            RestartStep::CheckMaker if is_aside(b, reg, &id) => continue,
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
            RestartStep::CheckMaker => drop_made(b, reg, &id, "unfinished at a restart", "restart"),
            RestartStep::FinishRemoval(_) => finish(b, reg, &id),
        };
        acted += 1;
        if let Err(e) = r {
            tracing::warn!(id, error = %e, "the disk guard: an item's restart step failed");
        }
    }
    if !step("the folders that a reboot lost") {
        return None;
    }
    set_lost_aside(b, reg);
    // a crash between a commit's link and its record leaves blobs that no copy holds
    if !step("the blobs that no copy holds") {
        return None;
    }
    sweep_blobs(b, reg.root());
    if !step("the temporary files") {
        return None;
    }
    sweep_temporaries(b, reg.root());
    // a merge or a scratch that did not end: trashed whole
    if !step("the scratches that did not end") {
        return None;
    }
    Some(acted + super::outputs::trash_unfinished(b, reg))
}

/// What a process that was ended in a write or in a probe left in the runner folder ROOT, removed: each temporary file and
/// each probe folder whose lock no live process holds.
fn sweep_temporaries(b: &saman::Blocking, root: &Path) {
    let files = eitri::sweep_temps(b, root).unwrap_or_else(|e| {
        tracing::warn!(error = %e, "the disk guard: the temporary files were not swept");
        0
    });
    let probes = super::share::sweep_probes(b, root);
    if files + probes > 0 {
        annall::eline!(
            "sleipnir serve: {files} temporary file(s) and {probes} probe folder(s) of ended processes removed"
        );
    }
}

/// Item ID, `Making` with no live maker, goes with its files, for WHY by RULE.
fn drop_made(
    b: &saman::Blocking,
    reg: &mut Register,
    id: &str,
    why: &str,
    rule: &str,
) -> io::Result<()> {
    let evict = fplan::Evict {
        id: id.to_string(),
        step: 0,
        why: fplan::Why::Ordered(why.into()),
        score: None,
        rule: rule.into(),
    };
    let trash = reg.next_trash(b).map_err(io::Error::other)?;
    reg.transition(
        b,
        id,
        Change::State(Event::MakeFailed { evict, trash }),
        epoch_s(),
    )
    .map_err(io::Error::other)?;
    finish(b, reg, id)
}

/// The folder of item ID set aside: one rename to a trash folder of its own frees its name at once, and its files go later
/// ([`empty_aside`]), so a thread that starts jobs never removes a tree. The trash folder is an item of its own, `Making`
/// from before the rename: a crash at any point leaves an item that the restart removes.
pub fn set_aside(b: &saman::Blocking, reg: &mut Register, id: &str) -> io::Result<()> {
    let Some((item, rel)) = reg.get(id) else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("{id} is not in the disk register"),
        ));
    };
    movable(b, reg.root(), std::slice::from_ref(&rel))?;
    let aside = reg.next_trash(b).map_err(io::Error::other)?;
    eitri::fs::create_dir_all(b, reg.root().join(super::register::TRASH))?;
    let add = Change::Add {
        item: DiskItem {
            id: aside.clone(),
            ..item
        },
        rel: PathBuf::from(&aside),
        making: true,
    };
    reg.transition(b, &aside, add, epoch_s())
        .map_err(io::Error::other)?;
    if let Err(e) = eitri::rename_dir(b, &reg.root().join(&rel), &reg.root().join(&aside)) {
        reg.remove(b, &aside).map_err(io::Error::other)?;
        return Err(io::Error::from(e));
    }
    reg.remove(b, id).map_err(io::Error::other)
}

/// Each pool folder whose files a reboot lost (`Folder::is_lost`) set aside, one rename each, said with its reason and its
/// size. One that cannot be moved now stays, and no job takes it: the next look or the next start tries again.
fn set_lost_aside(b: &saman::Blocking, reg: &mut Register) {
    for (id, _) in reg.states() {
        let lost = reg
            .folder(&id)
            .is_some_and(|f| f.is_lost() && f.phase == Phase::Free);
        if !lost || claim_live(b, reg, &id) {
            continue;
        }
        let Some((item, rel)) = reg.get(&id) else {
            continue;
        };
        // moved, and the runner stopped before it forgot the name
        if !eitri::fs::present(b, reg.root().join(&rel)) {
            if let Err(e) = reg.remove(b, &id) {
                tracing::warn!(id, error = %e, "the disk guard: a folder that is gone stays on record");
            }
            continue;
        }
        let mib = item.bytes.div_ceil(1 << 20);
        let why = forseti::disk::folder::Why::Reboot.text();
        match set_aside(b, reg, &id) {
            Ok(()) => {
                annall::eline!("sleipnir serve: {id} goes ({mib} MiB at its last measure): {why}")
            }
            Err(e) => annall::eline!(
                "sleipnir serve: {id} must go ({why}) and cannot be moved yet, so no job takes it: {e}"
            ),
        }
    }
}

/// Whether item ID is a folder that [`set_aside`] moved, whose files are still there.
fn is_aside(b: &saman::Blocking, reg: &Register, id: &str) -> bool {
    Path::new(id).starts_with(super::register::TRASH) && eitri::fs::present(b, reg.root().join(id))
}

/// The files of the folders that [`set_aside`] moved, removed; how many folders. One whose rename did not come yet stays. The
/// folders that a reboot lost and that no rename moved yet are moved first ([`set_lost_aside`]).
pub fn empty_aside(b: &saman::Blocking, reg: &mut Register) -> usize {
    set_lost_aside(b, reg);
    let mut gone = 0;
    for (id, state) in reg.states() {
        if state != ItemState::Making || !is_aside(b, reg, &id) {
            continue;
        }
        match drop_made(b, reg, &id, "a folder set aside", "aside") {
            Ok(()) => gone += 1,
            Err(e) => tracing::warn!(id, error = %e, "the disk guard: a folder set aside stays"),
        }
    }
    gone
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

/// The pace of the next slice (R3 of the control-loops standard): [`fpace::step`] decides on LOOK's last closed window;
/// while it says wait, the pass waits on LOOK for the next window, up to the step's re-read time (POLICY's `pace-io` and
/// `pace-max`). The guard is the loop's owner and its executor: the slice goes when this returns. The reason of a decision
/// that followed a wait goes to the log.
fn pace(look: &mut dyn FnMut(Option<Duration>) -> Option<f64>, policy: &DiskPolicy) {
    use fpace::Words as _;
    let s = fpace::Settings {
        io_pct: policy.pace_io_pct,
        max_ms: policy.pace_max_s.saturating_mul(1000),
        window_ms: forseti::control::WINDOW_MS,
    };
    let now_ms = || stund::now().as_millis() as u64;
    let mut st = fpace::State::default();
    let mut facts = fpace::Facts {
        io_pct: look(None),
        now_ms: now_ms(),
    };
    let mut event = fpace::Event::Slice;
    loop {
        let (next, d) = fpace::step(&st, &facts, &event, &s);
        let waited = st.waiting_since_ms.is_some();
        st = next;
        match *d.action() {
            fpace::Action::Go => {
                if waited {
                    tracing::info!("sleipnir guard: the removal goes: {}", d.reason().words());
                }
                return;
            }
            fpace::Action::Wait { reread_at_ms } => {
                if !waited {
                    tracing::info!("sleipnir guard: {}", d.reason().words());
                }
                let io = look(Some(Duration::from_millis(
                    reread_at_ms.saturating_sub(facts.now_ms),
                )));
                facts = fpace::Facts {
                    io_pct: io,
                    now_ms: now_ms(),
                };
                event = fpace::Event::Look;
            }
        }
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
pub(crate) fn remove_beneath(b: &saman::Blocking, root: &Path, rel: &Path) -> io::Result<()> {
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
fn podman(b: &saman::Blocking, args: &[&str], limit: Duration) -> io::Result<jord::tool::Output> {
    jord::tool::limited(b, Path::new("podman"), args, &[], limit).map_err(io::Error::other)
}

/// At the start of `serve` (design decision 4): each podman image with the label of an artifact (`artifact::LABEL`) that
/// no register entry names, and no job folder's iidfile (a build that ended while `serve` was down is committed by its
/// end), is removed. Returns how many went. A failure of podman is a warning; the next start tries again. STEP hears each
/// image before its removal and says whether the sweep goes on.
pub fn sweep_unowned_images(
    b: &saman::Blocking,
    reg: &Register,
    step: &mut dyn FnMut(&str) -> bool,
) -> usize {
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
        if !step(&format!("the image {id}, which no entry names")) {
            break;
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
#[path = "guard_tests.rs"]
mod tests;
