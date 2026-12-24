//! test-pattern: sandbox (D): a pool in a temp folder (`saman::entry`). A merge step whose record cannot be written, or that
//! meets a full or read-only disk, leaves its folder as the record says, and the next try ends with the same folder as a
//! merge that met no error. The record's error is a real one: a folder stands in the place of its lock file.

use super::layer::Finish;
use super::layer_tests::{at_stage, folder_of, layered, phase_of, put};
use super::tests::{key, source, target};
use super::{BorrowError, Pool, Role};
use crate::artifact::store::{Entry, entries};
use crate::sync::register::Register;
use forseti::disk::folder::{Op, Phase};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

/// A folder stands in the place of lock file AT: whoever opens the lock gets an error of the file system.
fn block(b: &saman::Blocking, at: &Path) {
    eitri::fs::remove_file(b, at).unwrap();
    eitri::fs::create_dir(b, at).unwrap();
}

fn unblock(b: &saman::Blocking, at: &Path) {
    eitri::fs::remove_dir(b, at).unwrap();
}

/// Every entry under DIR with its content.
fn tree_of(b: &saman::Blocking, dir: &Path) -> Vec<(String, String)> {
    entries(b, dir)
        .unwrap()
        .into_iter()
        .map(|(rel, path, e)| {
            let what = match e {
                Entry::Dir => "a folder".to_string(),
                Entry::File { .. } => eitri::fs::read_to_string(b, &path).unwrap(),
                Entry::Link(to) => format!("-> {}", to.display()),
            };
            (rel, what)
        })
        .collect()
}

/// The overlay's record that a job deleted REL.
fn whiteout(b: &saman::Blocking, upper: &Path, rel: &str) {
    let p = upper.join(rel);
    eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
    rustix::fs::mknodat(
        rustix::fs::CWD,
        &p,
        rustix::fs::FileType::CharacterDevice,
        rustix::fs::Mode::empty(),
        0,
    )
    .unwrap();
}

// [D] (the desktop, 2026-12-23: a job stacked on a layer 4 s after its close, before the walk of the merged folder, and a
// build script's second copy of a vendored file ended "Permission denied") A good layer closes with its files writable by
// their owner, so a job that stacks on it writes over a file that the layer's job copied read-only. The record of a removed
// file is no file: its mode does not change, and the file stays removed.
#[test]
fn a_job_stacked_on_a_closed_layer_writes_over_its_read_only_file() {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, _) = layered(b, root.path());
        p.stack_probe = Some(8);
        let (first, ty) = at_stage(b, &mut p, &[("a.rs", "2")], "compile");
        let f = folder_of(&p, &first);
        put(b, &f, "data/gone", "g");
        let upper = first.layer.clone().unwrap().upper;
        let copied = upper.join("build/out/copied.txt");
        put(b, &upper, "build/out/copied.txt", "1");
        eitri::fs::set_permissions(b, &copied, std::fs::Permissions::from_mode(0o444)).unwrap();
        whiteout(b, &upper, "gone");
        p.release_layer(b, first, &ty, (true, None)).unwrap();
        let (second, _) = at_stage(b, &mut p, &[("a.rs", "2")], "compile");
        assert!(
            second.layer.as_ref().is_some_and(|l| l.lower.is_some()),
            "the second job stacks on the closed layer"
        );
        let mode = |p: &Path| {
            eitri::fs::symlink_metadata(b, p)
                .unwrap()
                .permissions()
                .mode()
        };
        assert_eq!(mode(&copied) & 0o777, 0o644, "the copied file");
        let gone = eitri::fs::symlink_metadata(b, upper.join("gone")).unwrap();
        assert!(
            gone.file_type().is_char_device(),
            "the record of the removal"
        );
        assert_eq!(gone.permissions().mode() & 0o777, 0, "its mode is its own");
        put(b, &second.layer.clone().unwrap().upper, "two", "2");
        p.release_layer(b, second, &ty, (true, None)).unwrap();
        assert_eq!(p.settle_layers(b).len(), 1, "one merge of the chain");
        assert!(
            !eitri::fs::present(b, f.join("data/gone")),
            "it stays removed"
        );
    })
    .unwrap();
}

/// A build folder with two good closed layers, the second on the first, whose merge is owed: the pool, its id and its path.
/// The first layer replaces, adds and deletes; the second replaces a file of the first and makes a deleted one again.
fn chain(b: &saman::Blocking, root: &Path) -> (Pool, String, PathBuf) {
    let (mut p, _) = layered(b, root);
    p.stack_probe = Some(8);
    let files = [("a.rs", "2")];
    let (first, ty) = at_stage(b, &mut p, &files, "compile");
    let (id, f) = (first.id.clone(), folder_of(&p, &first));
    for rel in ["gone", "back", "deps/a", "deps/b"] {
        put(b, &f.join("data"), rel, "lower");
    }
    let up = first.layer.clone().unwrap().upper;
    for rel in ["built", "one", "deps/a", "new/x"] {
        put(b, &up, rel, "first");
    }
    whiteout(b, &up, "gone");
    whiteout(b, &up, "back");
    p.release_layer(b, first, &ty, (true, None)).unwrap();
    let (second, ty) = at_stage(b, &mut p, &files, "compile");
    assert_eq!(second.id, id, "the second layer is on the first");
    let up = second.layer.clone().unwrap().upper;
    for rel in ["one", "two", "back", "deps/c"] {
        put(b, &up, rel, "second");
    }
    whiteout(b, &up, "new/x");
    p.release_layer(b, second, &ty, (true, None)).unwrap();
    (p, id, f)
}

/// What a merge of [`chain`] that meets no error leaves: the files.
fn wanted(b: &saman::Blocking) -> Vec<(String, String)> {
    let root = tempfile::tempdir().unwrap();
    let (mut p, id, f) = chain(b, root.path());
    let end = p.merge_folder(b, &id, &|| false).map(|(end, _)| end);
    assert_eq!(end, Some(Finish::Merged));
    let tree = tree_of(b, &f.join("data"));
    let is = |rel: &str| {
        tree.iter()
            .find(|(r, _)| r == rel)
            .map(|(_, what)| what.as_str())
    };
    assert_eq!(
        ["gone", "back", "one", "deps/a", "deps/b", "new/x"].map(is),
        [
            None,
            Some("second"),
            Some("second"),
            Some("first"),
            Some("lower"),
            None
        ],
        "{tree:?}"
    );
    tree
}

/// The next job of the folder's stage, at another tree: whether it waits for folder ID.
fn waits_for(b: &saman::Blocking, p: &mut Pool, id: &str) -> bool {
    let (src, tree) = source(b, &[("a.rs", "3")]);
    let got = p.borrow_all(
        b,
        &[(key(Role::Author, None), target())],
        src.path(),
        ("w", "compile", "objects"),
        &tree,
    );
    matches!(
        got,
        Err(BorrowError::Busy(forseti::WaitReason::MergeWaiting { folders, .. })) if folders == [id]
    )
}

fn try_merge(b: &saman::Blocking, p: &mut Pool, id: &str) -> Option<Finish> {
    p.merge_folder(b, id, &|| false).map(|(end, _)| end)
}

/// Where the merge of a chain of two meets the error: which lock cannot be opened, and after how many commits.
#[derive(Clone, Copy, Debug)]
struct Fault {
    at: &'static str,
    /// The lock of the partition; else the lock of the register.
    partition: bool,
    commits: u32,
}

const FAULTS: [Fault; 5] = [
    Fault {
        at: "the begin's record",
        partition: false,
        commits: 0,
    },
    Fault {
        at: "the step's record",
        partition: false,
        commits: 1,
    },
    Fault {
        at: "the end's record",
        partition: false,
        commits: 2,
    },
    Fault {
        at: "the step's lock",
        partition: true,
        commits: 1,
    },
    Fault {
        at: "the end's lock",
        partition: true,
        commits: 2,
    },
];

// [D] (the look design, D) A merge whose record cannot be written keeps its folder, at each record point: the error is the
// runner folder's, never the pool folder's. A try more while the error lasts changes nothing. No job takes the half merged
// folder, before and after a restart. When the record can be written again, the merge ends with the same files, the same
// source and no layer: nothing is lost and no layer is merged twice.
#[test]
fn a_merge_that_cannot_be_recorded_ends_later_with_the_same_folder() {
    saman::entry(|b| {
        let want = wanted(b);
        for fault in FAULTS {
            let at = fault.at;
            let root = tempfile::tempdir().unwrap();
            let (mut p, id, f) = chain(b, root.path());
            let lock = if fault.partition {
                f.parent().unwrap().join("lock")
            } else {
                root.path().join("register.lock")
            };
            let top = Register::open(b, root.path())
                .unwrap()
                .folder(&id)
                .and_then(|r| r.newest_good().map(|l| l.state.clone()));
            if fault.commits == 0 {
                block(b, &lock);
            } else {
                let (n, lock) = (AtomicU32::new(0), lock.clone());
                p.on_sync = Some(Arc::new(move |b, _| {
                    if n.fetch_add(1, Ordering::SeqCst) + 1 == fault.commits {
                        block(b, &lock);
                    }
                    Ok(())
                }));
            }
            for n in ["first", "second"] {
                let end = try_merge(b, &mut p, &id);
                assert!(
                    matches!(end, Some(Finish::Owed(_))),
                    "{at}: the {n} try: {end:?}"
                );
            }
            assert!(eitri::fs::present(b, &f), "{at}: the folder stays");
            unblock(b, &lock);
            if fault.commits > 0 {
                let merging = Phase::Changing(Op::Merge);
                assert_eq!(phase_of(b, root.path(), &id), merging, "{at}");
                assert!(waits_for(b, &mut p, &id), "{at}: a job waits for it");
                let mut reg = Register::open(b, root.path()).unwrap();
                crate::sync::guard::restart(b, &mut reg);
                assert_eq!(phase_of(b, root.path(), &id), merging, "{at}: a restart");
                assert!(waits_for(b, &mut p, &id), "{at}: after a restart too");
            }
            assert_eq!(try_merge(b, &mut p, &id), Some(Finish::Merged), "{at}");
            assert_eq!(tree_of(b, &f.join("data")), want, "{at}");
            let rec = Register::open(b, root.path()).unwrap().folder(&id).unwrap();
            assert_eq!(rec.phase, Phase::Settling, "{at}: its walk is owed");
            assert!(rec.layers.is_empty(), "{at}: {rec:?}");
            let Some(forseti::disk::folder::LayerState::Closed { source, .. }) = top else {
                panic!("{at}: a closed layer: {top:?}");
            };
            assert_eq!(
                rec.content.source(),
                source.as_deref(),
                "{at}: built from the newest layer's tree"
            );
        }
    })
    .unwrap();
}

// [D] (the look design, D) A full or read-only disk is no fault of the folder that a merge met it in: the folder stays, half
// merged, and its merge goes on later.
#[test]
fn a_merge_on_a_full_or_read_only_disk_keeps_its_folder() {
    saman::entry(|b| {
        let want = wanted(b);
        for kind in [
            io::ErrorKind::StorageFull,
            io::ErrorKind::QuotaExceeded,
            io::ErrorKind::ReadOnlyFilesystem,
        ] {
            let root = tempfile::tempdir().unwrap();
            let (mut p, id, f) = chain(b, root.path());
            p.on_sync = Some(Arc::new(move |_, _| Err(io::Error::from(kind).into())));
            let end = try_merge(b, &mut p, &id);
            assert!(matches!(end, Some(Finish::Owed(_))), "{kind}: {end:?}");
            assert_eq!(
                phase_of(b, root.path(), &id),
                Phase::Changing(Op::Merge),
                "{kind}"
            );
            p.on_sync = None;
            assert_eq!(try_merge(b, &mut p, &id), Some(Finish::Merged), "{kind}");
            assert_eq!(tree_of(b, &f.join("data")), want, "{kind}");
        }
    })
    .unwrap();
}

// [D] (the look design, D) A merge that failed for its own folder, while nothing can be recorded, is owed too: the record
// still says that it merges, so a trash at once would fail and the merge would start again at once. When the failure can be
// recorded, the folder goes.
#[test]
fn a_failed_merge_that_cannot_be_recorded_is_ended_later() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, id, f) = chain(b, root.path());
        let lock = root.path().join("register.lock");
        let (n, at) = (AtomicU32::new(0), lock.clone());
        p.on_sync = Some(Arc::new(move |b, _| {
            if n.fetch_add(1, Ordering::SeqCst) == 0 {
                block(b, &at);
            }
            Err(villa::Error::internal("the test's sync fails"))
        }));
        let end = try_merge(b, &mut p, &id);
        assert!(matches!(end, Some(Finish::Owed(_))), "{end:?}");
        assert!(eitri::fs::present(b, &f), "the folder stays");
        unblock(b, &lock);
        assert_eq!(try_merge(b, &mut p, &id), Some(Finish::Failed));
        assert!(!eitri::fs::present(b, &f), "the folder goes");
    })
    .unwrap();
}

// [D] (the look design, D) Layers that are not good go later when their drop cannot be recorded: the folder is as it was,
// before and after.
#[test]
fn a_drop_of_layers_that_cannot_be_recorded_is_made_later() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, _) = layered(b, root.path());
        let (l, ty) = at_stage(b, &mut p, &[("a.rs", "2")], "compile");
        let (id, f) = (l.id.clone(), folder_of(&p, &l));
        put(b, &l.layer.clone().unwrap().upper, "built", "not good");
        let before = tree_of(b, &f.join("data"));
        p.release_layer(b, l, &ty, (false, None)).unwrap();
        let lock = root.path().join("register.lock");
        block(b, &lock);
        let end = try_merge(b, &mut p, &id);
        assert!(matches!(end, Some(Finish::Owed(_))), "{end:?}");
        unblock(b, &lock);
        assert_eq!(try_merge(b, &mut p, &id), Some(Finish::Dropped));
        assert_eq!(phase_of(b, root.path(), &id), Phase::Free);
        assert_eq!(tree_of(b, &f.join("data")), before);
    })
    .unwrap();
}
