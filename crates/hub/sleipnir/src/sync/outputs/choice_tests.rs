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
