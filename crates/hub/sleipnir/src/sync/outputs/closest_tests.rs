//! test-pattern: sandbox (D): a pool in a temp folder (`saman::entry`) whose folders overlay; a job of a stage starts from
//! the closest output of its share, also when that output is a closed layer whose merge waits (desktop, 2026-12-22:
//! `nextest` took an older free folder, 281 files away, and compiled again what `build` had just compiled in its layer).

use super::tests::{done, key, pool, source, staged, target, write};
use super::{BorrowError, Lease, Pool, Role};
use crate::sync::register::Register;
use forseti::WaitReason;
use forseti::disk::folder::LayerState;
use forseti::share::Method;
use std::path::Path;

/// The borrow of STAGE (share `objects`) at the tree where a.rs has the content A.
fn borrow(b: &saman::Blocking, p: &mut Pool, stage: &str, a: &str) -> Result<Lease, BorrowError> {
    let (src, tree) = source(b, &[("a.rs", a)]);
    p.borrow_all(
        b,
        &[(key(Role::Author, None), target())],
        src.path(),
        ("w", stage, "objects"),
        &tree,
    )
    .map(|mut l| l.remove(0))
}

/// L ended well at the tree where a.rs has the content A, with one file built in its layer: the layer is closed and its
/// merge waits.
fn built(b: &saman::Blocking, p: &mut Pool, l: Lease, a: &str) {
    let (_src, tree) = source(b, &[("a.rs", a)]);
    let upper = l.layer.clone().expect("a layer").upper;
    write(b, &upper, "built", a);
    p.release_layer(b, l, &tree, (true, None)).unwrap();
}

/// The layers of folder ID that are open, each with the layer it stacks on.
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

/// A pool that stacks PROBE deep (none: its probe failed), where `compile` just built the tree 2 in a layer of its folder
/// (its merge waits), and `suite` has an older free folder of the tree 1. The ids of the two folders.
fn just_built(b: &saman::Blocking, root: &Path, probe: Option<u32>) -> (Pool, String, String) {
    let mut p = pool(b, root, 6);
    p.plain_seed = true;
    let k = key(Role::Author, None);
    let compile = staged(b, &mut p, &k, "w", "compile");
    let build = compile.id.clone();
    done(b, &mut p, compile, "w");
    let suite = staged(b, &mut p, &k, "w", "suite");
    let old = suite.id.clone();
    done(b, &mut p, suite, "w");
    assert_ne!(build, old, "each stage has its folder");
    p.way = Some(Method::Overlay);
    p.stack_probe = probe;
    let l = borrow(b, &mut p, "compile", "2").unwrap();
    assert_eq!(l.id, build, "the build runs over its own folder");
    built(b, &mut p, l, "2");
    (p, build, old)
}

// [D] The build of the job's tree is a closed layer whose merge waits, and the stage has an older free folder of another
// tree: the job stacks on the layer, and no file of its source counts as changed.
#[test]
fn a_job_stacks_on_the_build_of_its_tree_before_its_own_older_free_folder() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, build, _) = just_built(b, root.path(), Some(8));
        let l = borrow(b, &mut p, "suite", "2").unwrap();
        assert_eq!(l.id, build, "the folder that holds the build of this tree");
        assert_eq!(
            open_over(b, root.path(), &build),
            [Some("l1".to_string())],
            "stacked on the build's layer"
        );
        assert_eq!(l.touched, 0, "nothing is compiled again");
    })
    .unwrap();
}

// [D] The stage's own newer chain is of another tree: the closest layer wins, not the newest one of the stage.
#[test]
fn a_job_stacks_on_the_closest_chain_and_not_on_its_stages_newest() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, build, old) = just_built(b, root.path(), Some(8));
        let other = borrow(b, &mut p, "suite", "3").unwrap();
        assert_eq!(other.id, old, "as far from both: the free folder is taken");
        built(b, &mut p, other, "3");
        let l = borrow(b, &mut p, "suite", "2").unwrap();
        assert_eq!(l.id, build, "the closest layer, not the stage's newest");
        assert_eq!(l.touched, 0, "nothing is compiled again");
    })
    .unwrap();
}

// [D] Two builds ran at once in layers over one folder, and the one of another tree closed last (a merge would take that one
// and drop the job's): the job stacks on the older layer, which holds the build of its tree.
#[test]
fn a_job_stacks_on_the_older_layer_of_its_tree_and_not_on_the_folders_newest() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let mut p = pool(b, root.path(), 6);
        p.plain_seed = true;
        let first = staged(b, &mut p, &key(Role::Author, None), "w", "compile");
        let id = first.id.clone();
        done(b, &mut p, first, "w");
        p.way = Some(Method::Overlay);
        p.stack_probe = Some(8);
        let ours = borrow(b, &mut p, "compile", "2").unwrap();
        let other = borrow(b, &mut p, "compile", "3").unwrap();
        assert_eq!((&ours.id, &other.id), (&id, &id), "both over one folder");
        built(b, &mut p, ours, "2");
        built(b, &mut p, other, "3");
        let l = borrow(b, &mut p, "suite", "2").unwrap();
        assert_eq!((&l.id, l.touched), (&id, 0), "nothing is compiled again");
        assert_eq!(open_over(b, root.path(), &id), [Some("l1".to_string())]);
    })
    .unwrap();
}

// [D] Where no stack stands, the job waits for the merge of the build of its tree, names that folder only and marks the
// wait on its record; the merge and the walk end the wait, and the job starts from the merged build.
#[test]
fn a_job_that_cannot_stack_waits_for_the_merge_of_the_build_of_its_tree() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, build, _) = just_built(b, root.path(), Some(0));
        let r = borrow(b, &mut p, "suite", "2");
        let Err(BorrowError::Busy(WaitReason::MergeWaiting { folders, .. })) = r else {
            panic!(
                "the job took another folder: {:?}",
                r.map(|l| (l.id, l.touched))
            );
        };
        assert_eq!(folders, std::slice::from_ref(&build));
        let rec = Register::open(b, root.path()).unwrap().folder(&build);
        assert!(
            rec.is_some_and(|f| f.writer_waits),
            "the wait is on its record"
        );
        assert_eq!(p.settle_layers(b).len(), 1, "the merge runs");
        p.settle_writable(b);
        let l = borrow(b, &mut p, "suite", "2").unwrap();
        assert_eq!((l.id, l.touched), (build, 0), "from the merged build");
    })
    .unwrap();
}

// [D] (desktop, 2026-12-22: a probe that failed read as "stacks nothing") A closed layer is proof that the pool mounts
// overlays: with a failed probe the job still tries the stack, and the mount itself is the answer.
#[test]
fn a_failed_probe_stops_no_stack() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, build, _) = just_built(b, root.path(), None);
        let l = borrow(b, &mut p, "suite", "2").unwrap();
        assert_eq!(l.id, build, "the folder that holds the build of this tree");
        assert_eq!(open_over(b, root.path(), &build), [Some("l1".to_string())]);
    })
    .unwrap();
}

// [D] A stack that does not mount leaves the choice as it was, with the stack ruled out: the job waits for that merge and
// builds nothing again.
#[test]
fn a_stack_that_does_not_mount_waits_for_the_merge() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, build, _) = just_built(b, root.path(), None);
        super::stack::fail_mounts_here(true);
        let r = borrow(b, &mut p, "suite", "2");
        super::stack::fail_mounts_here(false);
        let Err(BorrowError::Busy(WaitReason::MergeWaiting { folders, .. })) = r else {
            panic!("the job took another folder: {:?}", r.map(|l| l.id));
        };
        assert_eq!(folders, [build]);
        assert!(open_over(b, root.path(), &folders[0]).is_empty());
    })
    .unwrap();
}
