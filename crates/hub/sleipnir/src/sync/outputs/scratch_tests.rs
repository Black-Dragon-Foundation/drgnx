//! test-pattern: sandbox (D) with a property (P): a pool in a temp folder (`saman::entry`); the way to make the view is the
//! test's (`Pool::way`), the copy is by bytes (`plain_seed`), and a crash is a lease that is dropped with no release.

use super::scratch::MARK;
use super::tests::{done, key, pool, source, staged, target};
use super::{Borrow, BorrowError, Lease, LeaseKind, Pool, PoolSlot, Role};
use crate::sync::guard::restart;
use crate::sync::register::Register;
use forseti::share::Method;
use proptest::prelude::*;
use std::path::Path;

const WAYS: [Method; 3] = [Method::Overlay, Method::Reflink, Method::Copy];

/// What a scratch must leave as it was: the folders of the partition, the register's items (id, bytes and shared bytes: a
/// clone joins its seed's family while it lives, and the size of the family's members is read again), the producer folder's
/// record, its files and the names of the layers over it.
#[derive(Debug, PartialEq)]
struct Snap {
    folders: Vec<String>,
    items: Vec<(String, u64, u64)>,
    meta: String,
    built: String,
    layers: Vec<String>,
}

fn names(b: &saman::Blocking, dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = eitri::fs::read_dir(b, dir)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

fn snap(b: &saman::Blocking, root: &Path, lower: &Path) -> Snap {
    let text =
        |p: std::path::PathBuf| eitri::read_string(b, &p, eitri::SMALL_FILE).unwrap_or_default();
    let mut reg = Register::open(b, root).unwrap();
    reg.measure(b, std::time::Duration::from_secs(5));
    Snap {
        folders: names(b, lower.parent().unwrap()),
        items: reg
            .items()
            .into_iter()
            .map(|i| (i.id, i.bytes, i.shared))
            .collect(),
        meta: format!(
            "{:?}",
            reg.folder(&format!(
                "output:{}",
                lower.strip_prefix(root.join("pool")).unwrap().display()
            ))
        ),
        built: text(lower.join("data").join("built")),
        layers: names(b, &lower.join("layers")),
    }
}

/// The follower's borrow (`nextest`: stage `suite`, share `objects`) as a scratch lease.
fn follower(b: &saman::Blocking, p: &mut Pool, k: &PoolSlot) -> Result<Lease, BorrowError> {
    let (src, tree) = source(b, &[("a.rs", "1")]);
    p.borrow_all_as(
        b,
        &[(k.clone(), target())],
        src.path(),
        ("w", "suite", "objects"),
        LeaseKind::Scratch,
        &tree,
    )
    .map(|mut l| l.remove(0))
}

/// A pool whose `build` stage (share `objects`) released its folder, by WAY; the folder's path.
fn producer(b: &saman::Blocking, root: &Path, way: Method) -> (Pool, PoolSlot, std::path::PathBuf) {
    let mut p = pool(b, root, 4);
    (p.plain_seed, p.way) = (true, Some(way));
    let k = key(Role::Author, None);
    let build = staged(b, &mut p, &k, "w", "compile");
    let lower = build.dir.clone();
    done(b, &mut p, build, "w");
    (p, k, lower)
}

// [D] The cleanup of ended scratch folders runs also while leases start (at a settle look), so a folder must never look ended
// before its job had it: the cleanup runs at the moment when the mark of a new folder is there and nothing after it ran. It
// takes no folder, and the lease has its own.
#[test]
fn the_cleanup_takes_no_scratch_folder_that_a_lease_just_made() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let mut p = pool(b, root.path(), 4);
        // how many folders the cleanup took each time it ran
        let taken = std::sync::Arc::new(std::sync::Mutex::new(vec![]));
        let (at, seen) = (root.path().to_path_buf(), taken.clone());
        p.on_mark = Some(std::sync::Arc::new(move |b, _| {
            let mut reg = Register::open(b, &at)?;
            saman::lock(&seen).push(super::trash_unfinished(b, &mut reg));
            Ok(())
        }));
        let l = follower(b, &mut p, &key(Role::Author, None)).unwrap();
        assert_eq!(
            *saman::lock(&taken),
            [0],
            "a lease that starts is not an end"
        );
        assert!(eitri::fs::present(b, l.dir.join(MARK)));
        // the same folder with no lock is an ended one
        let dir = l.dir.clone();
        drop(l);
        let mut reg = Register::open(b, root.path()).unwrap();
        assert_eq!(super::trash_unfinished(b, &mut reg), 1);
        assert!(!eitri::fs::present(b, &dir));
    })
    .unwrap();
}

// [D] A runner that dies after it took the lock of a new scratch folder and before it wrote the mark leaves an empty folder
// that no stage claimed and no job holds. The cleanup does not know it as a scratch, and it is not lost: the next job that
// keeps its folder and starts empty takes it, also with room for a new one.
#[test]
fn a_scratch_folder_with_no_mark_yet_is_taken_by_the_next_cold_start() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let mut p = pool(b, root.path(), 4);
        let k = key(Role::Author, None);
        let l = follower(b, &mut p, &k).unwrap();
        let (id, dir) = (l.id.clone(), l.dir.clone());
        drop(l);
        eitri::fs::remove_file(b, dir.join(MARK)).unwrap();
        let mut reg = Register::open(b, root.path()).unwrap();
        assert_eq!(super::trash_unfinished(b, &mut reg), 0);
        drop(reg);
        let next = staged(b, &mut p, &k, "w", "compile");
        assert_eq!((next.id, next.borrow), (id, Borrow::Cold));
    })
    .unwrap();
}

/// Where a job writes in L: the layer's upper, or the folder.
fn out_of(l: &Lease) -> std::path::PathBuf {
    l.layer.as_ref().map_or(l.path.clone(), |y| y.upper.clone())
}

// [D] (cache design P3, test a) A scratch job that wrote files ends, and the partition holds the same folders, the register
// the same items, the folder it viewed the same record, files and layers: the view is gone whatever the job's verdict (the
// runner calls `release_scratch` for a pass, a red and any other end).
#[test]
fn a_scratch_lease_leaves_the_partition_and_the_register_as_they_were() {
    for way in WAYS {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let (mut p, k, lower) = producer(b, root.path(), way);
            let before = snap(b, root.path(), &lower);
            let l = follower(b, &mut p, &k).unwrap();
            assert_eq!(l.kind, LeaseKind::Scratch, "{way:?}");
            assert_eq!(
                l.borrow,
                Borrow::Warm,
                "{way:?}: it starts as the share's folder"
            );
            assert!(eitri::fs::present(b, l.path.join("built")), "{way:?}");
            assert_eq!(l.layer.is_some(), way == Method::Overlay, "{way:?}");
            let out = out_of(&l).join("out");
            eitri::replace_file(b, &out, b"x").unwrap();
            p.release_scratch(b, l).unwrap();
            // the settle after the result drops the view's layer (P6 step A): it renames it `gone-*`, and `serve`'s
            // `gone` call removes it once the folder is free
            assert!(
                p.settle_layers(b).is_empty(),
                "{way:?}: a view merges nothing"
            );
            p.remove_gone(b);
            assert_eq!(snap(b, root.path(), &lower), before, "{way:?}");
            assert!(
                !eitri::fs::present(b, lower.join("data").join("out")),
                "{way:?}"
            );
        })
        .unwrap();
    }
}

// [D] (test b) A crash between the borrow and the release leaves what the restart removes: after it the partition, the
// register and the viewed folder are as they were, and a second restart finds nothing.
#[test]
fn a_crash_between_borrow_and_release_leaves_nothing_after_restart() {
    for way in WAYS {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let (mut p, k, lower) = producer(b, root.path(), way);
            let before = snap(b, root.path(), &lower);
            let l = follower(b, &mut p, &k).unwrap();
            eitri::replace_file(b, &out_of(&l).join("out"), b"x").unwrap();
            // the process ends: its locks go, nothing is released
            drop(l);
            let acted = restart(b, &mut Register::open(b, root.path()).unwrap());
            assert!(acted >= 1, "{way:?}: the restart found the scratch");
            assert_eq!(snap(b, root.path(), &lower), before, "{way:?}");
            assert_eq!(
                restart(b, &mut Register::open(b, root.path()).unwrap()),
                0,
                "{way:?}: a restart run twice is one run"
            );
        })
        .unwrap();
    }
}

// [D] A lease that a live job still holds is not a crash: a restart (another serve's) leaves its folder and its layer.
#[test]
fn a_restart_leaves_the_scratch_of_a_job_that_is_alive() {
    for way in WAYS {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let (mut p, k, lower) = producer(b, root.path(), way);
            let l = follower(b, &mut p, &k).unwrap();
            let live = snap(b, root.path(), &lower);
            restart(b, &mut Register::open(b, root.path()).unwrap());
            assert_eq!(
                snap(b, root.path(), &lower),
                live,
                "{way:?}: a live job's view stays"
            );
            assert!(eitri::fs::present(b, l.path.join("built")), "{way:?}");
            p.release_scratch(b, l).unwrap();
        })
        .unwrap();
    }
}

// [D] An ended scratch folder that someone holds, by whichever of its two locks, stays and is named with that lock: its
// caller waits for it. One that nobody named would stay until a look that no event owes.
#[test]
fn an_ended_scratch_folder_that_stays_is_named_with_the_lock_that_is_held() {
    saman::entry(|b| {
        for lock in ["hold", "seed"] {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b, root.path(), 4);
            let l = follower(b, &mut p, &key(Role::Author, None)).unwrap();
            let (id, dir) = (l.id.clone(), l.dir.clone());
            drop(l);
            let held = eitri::open_lock(b, &dir.join(lock), 0o600).unwrap();
            held.try_lock_shared().unwrap();
            let mut reg = Register::open(b, root.path()).unwrap();
            assert_eq!(
                super::end_scratches(b, &mut reg),
                (0, vec![(id, dir.join(lock))]),
                "{lock}"
            );
            drop(held);
            assert_eq!(super::end_scratches(b, &mut reg), (1, vec![]), "{lock}");
            assert!(!eitri::fs::present(b, &dir), "{lock}");
        }
    })
    .unwrap();
}

// [D] (test c) Ten follower runs leave the register as one run does: the same items, the same partition.
#[test]
fn ten_follower_runs_leave_the_registers_items_unchanged() {
    for way in WAYS {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let (mut p, k, lower) = producer(b, root.path(), way);
            let before = snap(b, root.path(), &lower);
            for n in 0..10 {
                let l = follower(b, &mut p, &k).unwrap();
                eitri::replace_file(b, &out_of(&l).join(format!("out{n}")), b"x").unwrap();
                p.release_scratch(b, l).unwrap();
                // the settle after each result drops the view's layer (P6 step A), and the `gone` call removes it
                assert!(
                    p.settle_layers(b).is_empty(),
                    "{way:?}: a view merges nothing"
                );
                p.remove_gone(b);
            }
            assert_eq!(snap(b, root.path(), &lower), before, "{way:?}");
        })
        .unwrap();
    }
}

// [D] A share with no folder yet: the follower builds cold in a scratch, and says so; nothing stays.
#[test]
fn a_scratch_with_no_folder_of_its_share_is_cold_and_leaves_nothing() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let mut p = pool(b, root.path(), 4);
        p.plain_seed = true;
        let k = key(Role::Author, None);
        let l = follower(b, &mut p, &k).unwrap();
        assert_eq!(
            (l.kind, l.borrow, l.seeded_from.clone()),
            (LeaseKind::Scratch, Borrow::Cold, None)
        );
        let part = l.dir.parent().unwrap().to_path_buf();
        eitri::replace_file(b, &l.path.join("out"), b"x").unwrap();
        p.release_scratch(b, l).unwrap();
        assert!(
            names(b, &part).iter().all(|n| !n.starts_with('o')),
            "{:?}",
            names(b, &part)
        );
        assert!(Register::open(b, root.path()).unwrap().items().is_empty());
    })
    .unwrap();
}

// [D] A scratch is no folder of the stage: the stage's own `Keep` borrow never takes it, and a `Keep` job of the share's
// producer finds its own folder as it was.
#[test]
fn a_scratch_folder_is_never_lent_to_another_job() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, k, lower) = producer(b, root.path(), Method::Copy);
        let l = follower(b, &mut p, &k).unwrap();
        assert!(l.layer.is_none());
        // the job's process ends with no release: its folder is free (no lock) but still marked
        let scratch_dir = l.dir.clone();
        drop(l);
        assert!(eitri::fs::present(b, scratch_dir.join(MARK)));
        let again = staged(b, &mut p, &k, "w", "suite");
        assert_ne!(again.dir, scratch_dir, "the scratch folder is not lent");
        assert_ne!(
            again.dir, lower,
            "and the producer's folder stays the producer's"
        );
        done(b, &mut p, again, "w");
    })
    .unwrap();
}

// [D] A free scratch folder is no free folder of the partition: a job still waits when every folder of its stage is held and
// the stage is at its `max`.
#[test]
fn a_free_scratch_folder_does_not_make_the_partition_free() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, k, _lower) = producer(b, root.path(), Method::Copy);
        let l = follower(b, &mut p, &k).unwrap();
        let scratch_dir = l.dir.clone();
        drop(l);
        assert!(eitri::fs::present(b, scratch_dir.join(MARK)));
        p.max = 1;
        let held = staged(b, &mut p, &k, "w", "compile");
        let (src, tree) = source(b, &[("a.rs", "1")]);
        let r = p
            .borrow_all(
                b,
                &[(k.clone(), target())],
                src.path(),
                ("w", "compile", "objects"),
                &tree,
            )
            .map(|l| l[0].n);
        assert!(
            matches!(
                r,
                Err(BorrowError::Busy(forseti::WaitReason::OutputBusy { .. }))
            ),
            "the scratch folder is not a free one: {r:?}"
        );
        done(b, &mut p, held, "w");
    })
    .unwrap();
}

#[derive(Clone, Debug)]
enum Op {
    Borrow(usize),
    Release,
    Crash,
    Restart,
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        (0..WAYS.len()).prop_map(Op::Borrow),
        Just(Op::Release),
        Just(Op::Crash),
        Just(Op::Restart),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(12))]

    // [P] Whatever the sequence of borrows (by any way), releases, crashes and restarts, once the leases that are left end
    // and the runner restarts, no scratch folder, no layer and no scratch item is left: the partition and the register are
    // as the producer left them.
    #[test]
    fn no_sequence_leaves_a_scratch_item_in_the_register(
        first in (0..WAYS.len()).prop_map(Op::Borrow),
        rest in proptest::collection::vec(op(), 0..9),
    ) {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let (mut p, k, lower) = producer(b, root.path(), Method::Copy);
            let before = snap(b, root.path(), &lower);
            let mut live: Vec<Lease> = vec![];
            for op in std::iter::once(first).chain(rest) {
                match op {
                    Op::Borrow(w) => {
                        p.way = Some(WAYS[w]);
                        live.push(follower(b, &mut p, &k).unwrap());
                    }
                    Op::Release => {
                        if let Some(l) = live.pop() {
                            p.release_scratch(b, l).unwrap();
                        }
                    }
                    Op::Crash => live.clear(),
                    Op::Restart => {
                        restart(b, &mut Register::open(b, root.path()).unwrap());
                    }
                }
            }
            live.clear();
            restart(b, &mut Register::open(b, root.path()).unwrap());
            assert_eq!(snap(b, root.path(), &lower), before);
        })
        .unwrap();
    }
}
