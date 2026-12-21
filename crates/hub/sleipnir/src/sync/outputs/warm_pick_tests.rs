//! test-pattern: sandbox (D): a pool in a temp folder (`saman::entry`); a stage whose share has a folder that settles or
//! merges waits for it (desktop, 2026-12-21: two `nextest` jobs built 700 crates cold, some 15 GB of writes each, while
//! the only folders of their share `compiled` settled and merged).

use super::tests::{done, key, pool, source, staged, target, write};
use super::{Borrow, BorrowError, Pool, PoolSlot, Role};
use forseti::WaitReason;
use forseti::share::Method;

/// The borrow of the `suite` stage (share `objects`) at the tree a.rs = 1.
fn suite(b: &saman::Blocking, p: &mut Pool, k: &PoolSlot) -> Result<super::Lease, BorrowError> {
    let (src, tree) = source(b, &[("a.rs", "1")]);
    p.borrow_all(
        b,
        &[(k.clone(), target())],
        src.path(),
        ("w", "suite", "objects"),
        &tree,
    )
    .map(|mut l| l.remove(0))
}

fn merge_waiting(r: &Result<super::Lease, BorrowError>) -> bool {
    matches!(r, Err(BorrowError::Busy(WaitReason::MergeWaiting { .. })))
}

// [D] The only folder of the share owes its walk (`Settling`): a stage of that share with room waits (`MergeWaiting`), and
// the offer's check says busy too, so the runner refuses the job and builds nothing cold. The walk's end makes the folder
// lendable: the stage then starts from it (a copy of it, warm).
#[test]
fn a_stage_waits_for_its_shares_folder_that_settles_and_then_starts_from_it() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let mut p = pool(b, root.path(), 6);
        p.plain_seed = true;
        let k = key(Role::Author, None);
        let build = staged(b, &mut p, &k, "w", "compile");
        let (id, n) = (build.id.clone(), build.n);
        done(b, &mut p, build, "w");
        p.owe_writable(b, &id).unwrap();
        let r = suite(b, &mut p, &k);
        assert!(merge_waiting(&r), "{:?}", r.as_ref().map(|l| l.n));
        assert!(
            p.busy(b, &k, "suite", "objects").unwrap(),
            "the offer's check waits as the borrow does"
        );
        assert!(
            !p.busy(b, &k, "tool", "tool").unwrap(),
            "a stage of another share does not wait for it"
        );
        assert_eq!(p.settle_writable(b).len(), 1);
        assert!(
            !p.busy(b, &k, "suite", "objects").unwrap(),
            "the walk ended"
        );
        let l = suite(b, &mut p, &k).unwrap();
        assert_eq!(
            l.seeded_from,
            Some(format!("o{n}")),
            "a copy of the share's folder"
        );
        assert_eq!(l.borrow, Borrow::Warm);
    })
    .unwrap();
}

// [D] The only folder of the share has a good layer closed whose merge is owed (overlay pool): a stage of that share with
// room waits (`MergeWaiting`) and does not start an empty folder; the merge and the walk end it, and the stage takes a
// layer over the merged folder (warm).
#[test]
fn a_stage_waits_for_its_shares_folder_that_merges_and_then_layers_over_it() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let mut p = pool(b, root.path(), 6);
        p.plain_seed = true;
        let k = key(Role::Author, None);
        let build = staged(b, &mut p, &k, "w", "compile");
        let n = build.n;
        done(b, &mut p, build, "w");
        p.way = Some(Method::Overlay);
        let (src, tree) = source(b, &[("a.rs", "2")]);
        let layer = p
            .borrow_all(
                b,
                &[(k.clone(), target())],
                src.path(),
                ("w", "compile", "objects"),
                &tree,
            )
            .unwrap()
            .remove(0);
        assert_eq!(layer.n, n);
        // the build wrote in its layer: the layer closes good, and its merge is owed
        write(b, &layer.layer.clone().unwrap().upper, "one", "1");
        p.release_layer(b, layer, &tree, (true, None)).unwrap();
        let r = suite(b, &mut p, &k);
        assert!(merge_waiting(&r), "{:?}", r.as_ref().map(|l| l.n));
        assert!(p.busy(b, &k, "suite", "objects").unwrap());
        assert_eq!(p.settle_layers(b).len(), 1, "the merge runs");
        p.settle_writable(b);
        let l = suite(b, &mut p, &k).unwrap();
        assert_eq!(l.n, n, "a layer over the share's folder");
        assert_eq!(l.borrow, Borrow::Warm);
    })
    .unwrap();
}
