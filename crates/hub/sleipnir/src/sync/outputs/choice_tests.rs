//! test-pattern: sandbox (D): a pool in a temp folder (`saman::entry`); both kinds of lease meet a folder of their share in
//! each state of the choice's table (docs/develop/sleipnir.md, "The output pool"): one that a job writes in, one with open
//! or closed layers, one that merges, is pruned or owes its walk, one with nothing known in it (desktop, 2026-12-22: 6 of
//! 18 conformance shards met `build`'s folder in its merge or its walk, started empty and compiled 701 to 1,114 crates).

use super::tests::{done, key, pool, source, staged, target, write};
use super::{Borrow, BorrowError, Lease, LeaseKind, Pool, Role};
use crate::sync::register::Register;
use forseti::WaitReason;
use forseti::disk::folder::{Event as Ev, LayerState};
use forseti::share::Method;
use std::path::Path;

const KINDS: [LeaseKind; 2] = [LeaseKind::Keep, LeaseKind::Scratch];

/// The borrow of KIND by the stage `suite` (share `objects`) at the tree where a.rs has the content A.
fn ask(b: &saman::Blocking, p: &mut Pool, kind: LeaseKind, a: &str) -> Result<Lease, BorrowError> {
    let (src, tree) = source(b, &[("a.rs", a)]);
    p.borrow_all_as(
        b,
        &[(key(Role::Author, None), target())],
        src.path(),
        ("w", "suite", "objects"),
        kind,
        &tree,
    )
    .map(|mut l| l.remove(0))
}

/// The folders that R waits for; none: it got a folder, or another answer.
fn waits_for(r: &Result<Lease, BorrowError>) -> Vec<String> {
    match r {
        Err(BorrowError::Busy(WaitReason::MergeWaiting { folders, .. })) => folders.clone(),
        _ => vec![],
    }
}

/// What R got: the folder, the files touched and warm or cold; or its error.
fn got(r: &Result<Lease, BorrowError>) -> String {
    match r {
        Ok(l) => format!("{} touched {} {:?}", l.id, l.touched, l.borrow),
        Err(e) => format!("{e:?}"),
    }
}

/// A pool whose folders overlay and stack PROBE deep, where `compile` built the tree 1 in a folder that is free. Its id.
fn built(b: &saman::Blocking, root: &Path, probe: u32) -> (Pool, String) {
    let mut p = pool(b, root, 6);
    p.plain_seed = true;
    let l = staged(b, &mut p, &key(Role::Author, None), "w", "compile");
    let id = l.id.clone();
    done(b, &mut p, l, "w");
    p.way = Some(Method::Overlay);
    p.stack_probe = Some(probe);
    (p, id)
}

/// A borrow of `compile` at the tree A: a layer over its folder.
fn compile(b: &saman::Blocking, p: &mut Pool, a: &str) -> Lease {
    let (src, tree) = source(b, &[("a.rs", a)]);
    p.borrow_all(
        b,
        &[(key(Role::Author, None), target())],
        src.path(),
        ("w", "compile", "objects"),
        &tree,
    )
    .unwrap()
    .remove(0)
}

/// L (a layer) ended at the tree A: well, with a file built in it, or not (GOOD false).
fn ended(b: &saman::Blocking, p: &mut Pool, l: Lease, a: &str, good: bool) {
    let (_src, tree) = source(b, &[("a.rs", a)]);
    write(b, &l.layer.clone().expect("a layer").upper, "built", a);
    p.release_layer(b, l, &tree, (good, None)).unwrap();
}

/// `compile` built the tree 2 in a layer of its folder, and the merge of that layer is owed.
fn merge_owed(b: &saman::Blocking, root: &Path, probe: u32) -> (Pool, String) {
    let (mut p, id) = built(b, root, probe);
    let l = compile(b, &mut p, "2");
    assert_eq!(l.id, id, "the build runs over its own folder");
    ended(b, &mut p, l, "2", true);
    (p, id)
}

fn event(b: &saman::Blocking, root: &Path, id: &str, e: Ev) {
    let mut reg = Register::open(b, root).unwrap();
    reg.folder_event(b, id, None, |_| e).unwrap();
}

/// The layer that each open layer of folder ID stacks on.
fn open_over(b: &saman::Blocking, root: &Path, id: &str) -> Vec<Option<String>> {
    let rec = Register::open(b, root).unwrap().folder(id).unwrap();
    rec.layers
        .iter()
        .filter_map(|l| match &l.state {
            LayerState::Open { over, .. } => Some(over.clone()),
            LayerState::Closed { .. } => None,
        })
        .collect()
}

/// A job of KIND at the tree A waits for folder ID, and after END (the merge, the walk) it starts from it with nothing
/// touched.
fn waits_then_starts(
    b: &saman::Blocking,
    p: &mut Pool,
    (kind, id, a): (LeaseKind, &str, &str),
    end: impl FnOnce(&mut Pool),
) {
    let r = ask(b, p, kind, a);
    assert_eq!(waits_for(&r), [id], "{kind:?} got {}", got(&r));
    end(p);
    let r = ask(b, p, kind, a);
    assert!(
        r.as_ref()
            .is_ok_and(|l| l.id == id && l.touched == 0 && l.borrow == Borrow::Warm),
        "{kind:?} after the wait: {}",
        got(&r)
    );
}

// [D] (N1) No overlay: a folder that a job writes in is no source for either kind, whatever its record said before.
#[test]
fn a_folder_that_a_job_writes_in_is_no_source() {
    saman::entry(|b| {
        for kind in KINDS {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b, root.path(), 6);
            p.plain_seed = true;
            let k = key(Role::Author, None);
            let first = staged(b, &mut p, &k, "w", "compile");
            done(b, &mut p, first, "w");
            let writes = staged(b, &mut p, &k, "w", "compile");
            let l = ask(b, &mut p, kind, "1").unwrap();
            assert_ne!(l.id, writes.id, "{kind:?}");
            assert_eq!(
                (l.seeded_from.as_deref(), l.borrow),
                (None, Borrow::Cold),
                "{kind:?}"
            );
        }
    })
    .unwrap();
}

// [D] (N2) A folder with an open layer keeps its files: both kinds take a layer over them. Neither takes a folder of another
// share.
#[test]
fn a_folder_with_an_open_layer_is_a_source_and_one_of_another_share_is_not() {
    saman::entry(|b| {
        for kind in KINDS {
            let root = tempfile::tempdir().unwrap();
            let (mut p, id) = built(b, root.path(), 8);
            let _runs = compile(b, &mut p, "2");
            let l = ask(b, &mut p, kind, "1").unwrap();
            assert_eq!((&l.id, l.touched), (&id, 0), "{kind:?}");
            assert_eq!(open_over(b, root.path(), &id), [None, None], "{kind:?}");

            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b, root.path(), 6);
            p.plain_seed = true;
            let lint = staged(b, &mut p, &key(Role::Author, None), "w", "lint");
            let other = lint.id.clone();
            done(b, &mut p, lint, "w");
            p.way = Some(Method::Overlay);
            let l = ask(b, &mut p, kind, "1").unwrap();
            assert_ne!(l.id, other, "{kind:?}");
            assert_eq!(l.borrow, Borrow::Cold, "{kind:?}: another share's output");
        }
    })
    .unwrap();
}

// [D] (N3) A job stacks on the closest closed layer: not on the newest one, which another tree built, and not on one that is
// not good.
#[test]
fn both_kinds_stack_on_the_closest_good_layer_and_not_on_the_newest() {
    saman::entry(|b| {
        for kind in KINDS {
            let root = tempfile::tempdir().unwrap();
            let (mut p, id) = built(b, root.path(), 8);
            let ours = compile(b, &mut p, "2");
            let other = compile(b, &mut p, "3");
            let bad = compile(b, &mut p, "2");
            ended(b, &mut p, ours, "2", true);
            ended(b, &mut p, other, "3", true);
            ended(b, &mut p, bad, "2", false);
            let l = ask(b, &mut p, kind, "2").unwrap();
            assert_eq!((&l.id, l.touched), (&id, 0), "{kind:?}");
            assert_eq!(
                open_over(b, root.path(), &id),
                [Some("l1".to_string())],
                "{kind:?}: the layer of this tree"
            );
        }
    })
    .unwrap();
}

// [D] (N4, a merge that is owed) Where no stack stands, both kinds wait for the folder that holds the build of their tree, and
// start from it when its merge and its walk ended. A scratch reads no older files instead.
#[test]
fn both_kinds_wait_for_an_owed_merge_that_takes_no_stack() {
    saman::entry(|b| {
        for kind in KINDS {
            let root = tempfile::tempdir().unwrap();
            let (mut p, id) = merge_owed(b, root.path(), 0);
            waits_then_starts(b, &mut p, (kind, &id, "2"), |p| {
                assert_eq!(p.settle_layers(b).len(), 1, "the merge runs");
                p.settle_writable(b);
            });
        }
    })
    .unwrap();
}

// [D] (N4, a merge that runs: the shards of the c56 and c57 gates) The build of the job's tree merges: both kinds wait for it.
// A scratch gets no empty folder.
#[test]
fn both_kinds_wait_for_the_merge_of_the_build_of_their_tree() {
    saman::entry(|b| {
        for kind in KINDS {
            let root = tempfile::tempdir().unwrap();
            let (mut p, id) = merge_owed(b, root.path(), 8);
            event(b, root.path(), &id, Ev::MergeBegin { id: "l1".into() });
            waits_then_starts(b, &mut p, (kind, &id, "2"), |p| {
                assert_eq!(p.settle_layers(b).len(), 1, "the merge ends");
                p.settle_writable(b);
            });
        }
    })
    .unwrap();
}

// [D] (N4, a walk that is owed) The merge ended and the folder owes its walk: both kinds wait for the walk's end.
#[test]
fn both_kinds_wait_for_the_walk_of_the_build_of_their_tree() {
    saman::entry(|b| {
        for kind in KINDS {
            let root = tempfile::tempdir().unwrap();
            let (mut p, id) = merge_owed(b, root.path(), 8);
            assert_eq!(p.settle_layers(b).len(), 1, "the merge runs");
            waits_then_starts(b, &mut p, (kind, &id, "2"), |p| {
                assert_eq!(p.settle_writable(b).len(), 1, "the walk runs");
            });
        }
    })
    .unwrap();
}

// [D] (N5) A prune changes the files of the build: both kinds wait for its end, and start from the folder then.
#[test]
fn both_kinds_wait_for_a_prune_of_the_build_of_their_tree() {
    saman::entry(|b| {
        for kind in KINDS {
            let root = tempfile::tempdir().unwrap();
            let (mut p, id) = built(b, root.path(), 8);
            event(b, root.path(), &id, Ev::PruneBegin);
            waits_then_starts(b, &mut p, (kind, &id, "1"), |_| {
                event(b, root.path(), &id, Ev::PruneEnd);
            });
        }
    })
    .unwrap();
}

// [D] (N5) The release of a job that prunes: its folder is free in the record and its lease still holds it. Both kinds wait
// for it, and neither starts empty beside it.
#[test]
fn both_kinds_wait_for_a_folder_whose_release_did_not_end() {
    saman::entry(|b| {
        for kind in KINDS {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b, root.path(), 6);
            p.plain_seed = true;
            let first = staged(b, &mut p, &key(Role::Author, None), "w", "compile");
            let (id, dir) = (first.id.clone(), first.dir.clone());
            done(b, &mut p, first, "w");
            let hold = eitri::open_lock(b, &dir.join("hold"), 0o600).unwrap();
            rustix::fs::flock(&hold, rustix::fs::FlockOperation::LockShared).unwrap();
            let r = ask(b, &mut p, kind, "1");
            assert_eq!(waits_for(&r), [id], "{kind:?} got {}", got(&r));
        }
    })
    .unwrap();
}

// [D] (N6) A folder of the share with files and no known source is no source: no job of either kind views it.
#[test]
fn a_folder_with_no_known_source_is_viewed_by_no_job() {
    saman::entry(|b| {
        for kind in KINDS {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b, root.path(), 6);
            p.plain_seed = true;
            let half = staged(b, &mut p, &key(Role::Author, None), "w", "compile");
            let id = half.id.clone();
            p.release_unfinished(b, half, "w").unwrap();
            p.way = Some(Method::Overlay);
            let l = ask(b, &mut p, kind, "1").unwrap();
            assert_ne!(l.id, id, "{kind:?}");
            assert_eq!(l.borrow, Borrow::Cold, "{kind:?}");
        }
    })
    .unwrap();
}

// [D] (N6) The stage's own folder with no known source is a place: the stage takes it again, and the lease says cold.
#[test]
fn a_stages_own_folder_with_no_known_source_is_taken_and_cold() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let mut p = pool(b, root.path(), 6);
        p.way = Some(Method::Overlay);
        let own = ask(b, &mut p, LeaseKind::Keep, "1").unwrap();
        let id = own.id.clone();
        write(b, &own.path, "half", "x");
        p.release_unfinished(b, own, "w").unwrap();
        let again = ask(b, &mut p, LeaseKind::Keep, "1").unwrap();
        assert_eq!((&again.id, again.borrow), (&id, Borrow::Cold));
    })
    .unwrap();
}

// [D] (N7) The merge that a job waited for failed: the folder is gone, and the job decides again without it. With no other
// source of its share it starts in a new empty folder.
#[test]
fn after_a_failed_merge_a_job_decides_again_without_the_folder() {
    saman::entry(|b| {
        for kind in KINDS {
            let root = tempfile::tempdir().unwrap();
            let (mut p, id) = merge_owed(b, root.path(), 0);
            let data = p.dir_of(&id).join("data");
            eitri::fs::remove_dir_all(b, &data).unwrap();
            eitri::replace_file(b, &data, b"a file").unwrap();
            let r = ask(b, &mut p, kind, "2");
            assert_eq!(waits_for(&r), [id], "{kind:?} got {}", got(&r));
            assert!(p.settle_layers(b).is_empty(), "the merge failed");
            let l = ask(b, &mut p, kind, "2").unwrap();
            assert_eq!(l.borrow, Borrow::Cold, "{kind:?}");
            assert!(l.layer.is_none(), "{kind:?}: nothing to view");
        }
    })
    .unwrap();
}

// [D] (manager, 2026-12-23) No overlay, and one folder for each stage. A job of `suite` ended badly, so nothing says what is in
// its folder. The next one starts from the build of its share, in the place of that folder: warm, and with no folder more.
#[test]
fn a_stage_with_no_room_starts_from_its_shares_build_in_the_place_of_an_unknown_folder() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let mut p = pool(b, root.path(), 1);
        p.way = Some(Method::Copy);
        let k = key(Role::Author, None);
        let build = staged(b, &mut p, &k, "w", "compile");
        let from = build.id.clone();
        done(b, &mut p, build, "w");
        let l = staged(b, &mut p, &k, "w", "suite");
        write(b, &l.path, "partial", "x");
        let part = l.dir.parent().unwrap().to_path_buf();
        p.release_unfinished(b, l, "w").unwrap();
        let l = ask(b, &mut p, LeaseKind::Keep, "1").unwrap();
        assert_ne!(l.id, from, "the build's own folder stays the build's");
        assert_eq!((l.borrow, l.distance), (Borrow::Warm, Some(0)));
        assert!(
            !eitri::fs::present(b, l.path.join("partial")),
            "nothing of the job that ended badly is in the copy"
        );
        assert_eq!(super::subdirs(b, &part).len(), 2, "no folder more");
        drop(l);
        let mut reg = Register::open(b, root.path()).unwrap();
        crate::sync::guard::empty_aside(b, &mut reg);
        let outputs = reg
            .items()
            .into_iter()
            .filter(|i| i.kind == forseti::disk::ItemKind::Output)
            .count();
        assert_eq!(outputs, 2, "the folder that went left no item");
    })
    .unwrap();
}

// [D] The lend fact says how far the source was that the job got: 0 for the build of its own tree, the count of the files that
// differ for another, and nothing for an empty start.
#[test]
fn the_lend_fact_says_how_far_the_source_was() {
    saman::entry(|b| {
        let fact = |l: Lease| serde_json::to_value(super::Lend::of(&[l])).unwrap();
        for kind in KINDS {
            let root = tempfile::tempdir().unwrap();
            let (mut p, _) = built(b, root.path(), 8);
            for (a, distance) in [("1", 0), ("2", 1)] {
                let f = fact(ask(b, &mut p, kind, a).unwrap());
                assert_eq!(f["folders"][0]["distance"], distance, "{kind:?}: {f}");
            }
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b, root.path(), 6);
            let f = fact(ask(b, &mut p, kind, "1").unwrap());
            assert!(f["folders"][0].get("distance").is_none(), "{kind:?}: {f}");
        }
    })
    .unwrap();
}

// [D] (power loss; the desktop's hard stops of 2026-12-23 were power outages) The machine lost its power before a sync covered
// what a folder holds: a file that the kernel did not write yet can be empty or short. No job starts from the folder, neither
// as a source nor as its place: also the stage that built in it finds none of its files. It is so for a folder whose job ended
// (its record names the build) and for one that a job held at that moment, in place and under a layer.
#[test]
fn no_job_meets_the_files_that_no_sync_covered_at_a_power_loss() {
    saman::entry(|b| {
        for way in [Method::Copy, Method::Overlay] {
            for held in [false, true] {
                for stage in ["compile", "suite"] {
                    for kind in KINDS {
                        let case = format!("{way:?}, held {held}, {stage}, {kind:?}");
                        let root = tempfile::tempdir().unwrap();
                        let (mut p, id) = built(b, root.path(), 8);
                        p.way = Some(way);
                        let mut reg = Register::open(b, root.path()).unwrap();
                        crate::sync::guard::restart_on_boot(b, &mut reg, "boot-1");
                        // a job of the folder's stage runs when the power goes: its lease ends with no release
                        if held {
                            drop(compile(b, &mut p, "2"));
                        }
                        drop(p);
                        let mut reg = Register::open(b, root.path()).unwrap();
                        crate::sync::guard::restart_on_boot(b, &mut reg, "boot-2");
                        let mut p = pool(b, root.path(), 6);
                        p.way = Some(way);
                        p.stack_probe = Some(8);
                        p.plain_seed = true;
                        let (src, tree) = source(b, &[("a.rs", "1")]);
                        let l = p
                            .borrow_all_as(
                                b,
                                &[(key(Role::Author, None), target())],
                                src.path(),
                                ("w", stage, "objects"),
                                kind,
                                &tree,
                            )
                            .unwrap()
                            .remove(0);
                        assert_eq!(l.borrow, Borrow::Cold, "{case}");
                        for at in [l.path.join("built"), l.dir.join("data/built")] {
                            assert!(!eitri::fs::present(b, &at), "{case}: {id}: {at:?}");
                        }
                    }
                }
            }
        }
    })
    .unwrap();
}

/// The register of ROOT after the machine started again with the boot id BOOT.
fn booted(b: &saman::Blocking, root: &Path, boot: &str) -> Register {
    let mut reg = Register::open(b, root).unwrap();
    crate::sync::guard::restart_on_boot(b, &mut reg, boot);
    reg
}

// [D] (power loss) What a sync covered stays: the next job starts warm from it. A layer over it that no sync covered (a build
// that ended well: LAYER) goes alone.
#[test]
fn a_folder_that_a_sync_covered_is_a_source_after_a_power_loss() {
    saman::entry(|b| {
        for kind in KINDS {
            for layer in [false, true] {
                let root = tempfile::tempdir().unwrap();
                let (mut p, id) = built(b, root.path(), 8);
                booted(b, root.path(), "boot-1");
                let done = super::durable::sync_durable(b, root.path(), None).unwrap();
                assert_eq!(done.covered.len(), 1);
                if layer {
                    let l = compile(b, &mut p, "2");
                    ended(b, &mut p, l, "2", true);
                }
                let f = booted(b, root.path(), "boot-2").folder(&id).unwrap();
                assert!(f.layers.is_empty(), "{kind:?}: {f:?}");
                let l = ask(b, &mut p, kind, "1").unwrap();
                assert_eq!(
                    (l.borrow, l.distance),
                    (Borrow::Warm, Some(0)),
                    "{kind:?}, a layer {layer}"
                );
            }
        }
    })
    .unwrap();
}

// [D] (power loss) A start whose link ended stops its restart pass between two items, wherever that is: the register keeps
// the boot id it had, so the next start sees the same reboot, and the folder that no sync covered goes then.
#[test]
fn a_restart_pass_that_stops_leaves_the_reboot_to_the_next_one() {
    saman::entry(|b| {
        for steps in 0.. {
            assert!(steps < 100, "the pass never ends");
            let root = tempfile::tempdir().unwrap();
            let (_, id) = built(b, root.path(), 8);
            let dir = root
                .path()
                .join("pool")
                .join(id.strip_prefix("output:").unwrap());
            let mut reg = booted(b, root.path(), "boot-1");
            let mut heard = 0;
            let done = crate::sync::guard::restart_while(b, &mut reg, "boot-2", &mut |_| {
                heard += 1;
                heard <= steps
            });
            assert_eq!(
                done.is_none(),
                heard > steps,
                "a step that says no stops the pass: {steps} went on, {heard} asked"
            );
            assert!(steps > 0 || done.is_none(), "the pass asks no step");
            let kept = Register::open(b, root.path()).unwrap().boot().to_string();
            let expected = if done.is_none() { "boot-1" } else { "boot-2" };
            assert_eq!(kept, expected, "after {steps} steps");
            booted(b, root.path(), "boot-2");
            assert!(
                !eitri::fs::present(b, &dir),
                "after {steps} steps the next start leaves the lost folder"
            );
            if done.is_some() {
                break;
            }
        }
    })
    .unwrap();
}

// [D] (power loss) The folder that went is renamed at the start and its files go later, by the guard's class. A second power
// loss at any point of that ends the same: no folder, no item, nothing in the trash. While the rename cannot be made, no job
// takes the folder, also after one more restart in the same boot, and a later look makes it.
#[test]
fn a_folder_lost_to_a_power_loss_goes_by_a_rename_whatever_stops_the_restart() {
    use forseti::disk::folder::Content;
    #[derive(Clone, Copy, Debug)]
    enum Cut {
        No,
        /// The record says that the files are lost, and the folder is still there.
        Recorded,
        /// The folder is renamed, and its files are still there.
        Renamed,
        /// The rename cannot be made: a file is in the place of the trash.
        NoTrash,
    }
    saman::entry(|b| {
        for cut in [Cut::No, Cut::Recorded, Cut::Renamed, Cut::NoTrash] {
            let root = tempfile::tempdir().unwrap();
            let (_, id) = built(b, root.path(), 8);
            let dir = root
                .path()
                .join("pool")
                .join(id.strip_prefix("output:").unwrap());
            let trash = root.path().join("trash");
            booted(b, root.path(), "boot-1");
            match cut {
                Cut::No => {}
                Cut::Recorded => event(
                    b,
                    root.path(),
                    &id,
                    Ev::Restart {
                        hold_live: false,
                        live_layers: vec![],
                        rebooted: true,
                    },
                ),
                Cut::Renamed => {
                    let mut reg = Register::open(b, root.path()).unwrap();
                    crate::sync::guard::set_aside(b, &mut reg, &id).unwrap();
                }
                Cut::NoTrash => {
                    if eitri::fs::present(b, &trash) {
                        eitri::fs::remove_dir_all(b, &trash).unwrap();
                    }
                    eitri::fs::write(b, &trash, b"x").unwrap();
                }
            }
            let mut reg = booted(b, root.path(), "boot-2");
            if matches!(cut, Cut::NoTrash) {
                reg = booted(b, root.path(), "boot-2");
                assert!(eitri::fs::present(b, dir.join("data/built")));
                assert!(matches!(
                    reg.folder(&id).unwrap().content,
                    Content::Unknown { .. }
                ));
                let mut p = pool(b, root.path(), 6);
                p.way = Some(Method::Copy);
                let l = compile(b, &mut p, "1");
                assert_ne!(l.id, id, "a job takes the lost folder");
                drop(l);
                eitri::fs::remove_file(b, &trash).unwrap();
            } else {
                let held: u64 =
                    eitri::fs::read_dir(b, &trash).map_or(0, |all| all.flatten().count() as u64);
                assert_eq!(held, 1, "{cut:?}: its files go later");
                assert!(
                    !eitri::fs::present(b, &dir),
                    "{cut:?}: renamed at the start"
                );
            }
            crate::sync::guard::empty_aside(b, &mut reg);
            assert!(!eitri::fs::present(b, &dir), "{cut:?}");
            assert!(reg.get(&id).is_none(), "{cut:?}: its item goes");
            let left = eitri::fs::read_dir(b, &trash).map_or(0, |all| all.flatten().count());
            assert_eq!(left, 0, "{cut:?}: the trash is empty");
        }
    })
    .unwrap();
}
