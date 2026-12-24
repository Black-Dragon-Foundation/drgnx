//! A job's layer over an idle pool folder ([`super::layer`]): the folder stays as it is until the merge, the merge is the
//! job's view and replaces the folder's record of its source as one unit, and a layer is dropped, with its reason, when
//! another layer reads the folder or the job did not end well. A merge that did not end resumes from its record; a merge
//! that failed trashes the folder.

use super::layer::{self, End, Why};
use super::tests::{done, key, pool, source, staged, target};
use super::{Lease, Pool, Role};
use crate::sync::register::Register;
use forseti::disk::folder::{Event as Ev, Phase};
use forseti::share::Method;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// A pool whose build folder (stage `compile`, share `objects`) and lint folder are released at tree X, then set to start
/// every new folder as a layer over an idle one.
pub(super) fn layered(b: &saman::Blocking, root: &Path) -> (Pool, u32) {
    let mut p = pool(b, root, 6);
    p.plain_seed = true;
    let k = key(Role::Author, None);
    let clippy = staged(b, &mut p, &k, "w", "lint");
    let build = staged(b, &mut p, &k, "w", "compile");
    let n = build.n;
    done(b, &mut p, clippy, "w");
    done(b, &mut p, build, "w");
    p.way = Some(Method::Overlay);
    (p, n)
}

/// The `nextest` stage's borrow at the tree of FILES (path, content).
fn at(b: &saman::Blocking, p: &mut Pool, files: &[(&str, &str)]) -> (Lease, Vec<(String, String)>) {
    let (src, tree) = source(b, files);
    let l = p
        .borrow_all(
            b,
            &[(key(Role::Author, None), target())],
            src.path(),
            ("w", "suite", "objects"),
            &tree,
        )
        .unwrap()
        .remove(0);
    (l, tree)
}

pub(super) fn put(b: &saman::Blocking, dir: &Path, rel: &str, body: &str) {
    let p = dir.join(rel);
    eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
    eitri::replace_file(b, &p, AsRef::<[u8]>::as_ref(&body)).unwrap();
}

fn text(b: &saman::Blocking, p: &Path) -> String {
    eitri::read_string(b, p, eitri::SMALL_FILE).unwrap()
}

pub(super) fn folder_of(p: &Pool, l: &Lease) -> std::path::PathBuf {
    p.root
        .join("pool")
        .join(l.id.trim_start_matches(super::ID_PREFIX))
}

// [D] The job runs in a layer over the idle folder: no folder is made, the folder's record and files stay as they were,
// and the lease names the layer.
#[test]
fn a_new_folder_is_a_layer_over_an_idle_one_and_the_idle_one_stays_as_it_was() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, build) = layered(b, root.path());
        let (l, _) = at(b, &mut p, &[("a.rs", "2")]);
        assert_eq!(l.n, build, "the layer is over the build folder");
        let up = l.layer.clone().expect("a layer");
        assert!(eitri::fs::present(b, &up.upper) && eitri::fs::present(b, &up.work));
        assert_eq!(l.seeded_from, None, "nothing was copied");
        let f = folder_of(&p, &l);
        let meta = p.meta_at(b, &f);
        assert_eq!(meta.stage, "compile");
        assert_eq!(
            meta.manifest.unwrap().get("a.rs").map(String::as_str),
            Some("blob-1"),
            "the folder still records tree X"
        );
        assert_eq!(text(b, &f.join("data/built")), "object file");
    })
    .unwrap();
}

// [D] A merge: the folder holds what the job saw (its own files and the layer), its record of the source is the job's as one
// unit, its stage stays, and the layer is gone. A next job at the job's tree compiles nothing: the borrow touches no file.
#[test]
fn a_merge_makes_the_folder_the_jobs_view_and_its_tree_the_jobs_tree() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, build) = layered(b, root.path());
        let (l, tree_y) = at(b, &mut p, &[("a.rs", "2")]);
        let up = l.layer.clone().unwrap();
        put(b, &up.upper, "built", "object file of tree Y");
        put(b, &up.upper, "deps/test-bin", "test binary");
        let f = folder_of(&p, &l);
        let end = p.release_layer(b, l, &tree_y, (true, Some(1.0))).unwrap();
        assert_eq!(end, End::Closed { good: true });
        // the settle after the result merges it
        assert_eq!(p.settle_layers(b).len(), 1);
        assert_eq!(text(b, &f.join("data/built")), "object file of tree Y");
        assert_eq!(text(b, &f.join("data/deps/test-bin")), "test binary");
        assert!(
            !eitri::fs::present(b, f.join("merging")),
            "no mark file is kept"
        );
        assert!(!eitri::fs::present(b, &up.upper), "the layer is gone");
        let meta = p.meta_at(b, &f);
        assert_eq!(meta.stage, "compile", "the folder keeps its stage");
        assert_eq!(
            meta.manifest.unwrap().get("a.rs").map(String::as_str),
            Some("blob-2"),
            "the folder records the job's tree"
        );
        // the folder owes its walk after the merge: it ends before the next job takes the folder
        p.settle_writable(b);
        // the next job of the stage at tree Y: its own folder, and nothing differs from what it was built from
        let (again, _) = at_stage(b, &mut p, &[("a.rs", "2")], "compile");
        assert_eq!(again.n, build);
        assert_eq!(
            again.touched, 0,
            "tree Y is the folder's tree: nothing is compiled again"
        );
    })
    .unwrap();
}

// [D] (P6 step A, docs/specs/drgnx/2026-12-20-p6-early-layer-design.md) The release of the last open layer only closes it:
// the job's result goes to the hub with no merge in its time. The folder waits for its merge (shared, the layer kept),
// and the settle after the result merges it: the folder then holds the job's view and owes its walk.
#[test]
fn a_release_closes_the_layer_and_the_settle_after_the_result_merges_it() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, _) = layered(b, root.path());
        let (l, tree_y) = at(b, &mut p, &[("a.rs", "2")]);
        let up = l.layer.clone().unwrap();
        put(b, &up.upper, "built", "object file of tree Y");
        let (id, f) = (l.id.clone(), folder_of(&p, &l));
        let end = p.release_layer(b, l, &tree_y, (true, Some(1.0))).unwrap();
        assert_eq!(
            end,
            End::Closed { good: true },
            "the release merges nothing"
        );
        assert_eq!(text(b, &f.join("data/built")), "object file");
        assert_eq!(phase_of(b, root.path(), &id), Phase::Shared);
        assert!(
            eitri::fs::present(b, &up.upper),
            "the layer waits for its merge"
        );
        let merged = p.settle_layers(b);
        assert_eq!(merged.len(), 1, "{merged:?}");
        assert_eq!(text(b, &f.join("data/built")), "object file of tree Y");
        assert_eq!(phase_of(b, root.path(), &id), Phase::Settling);
    })
    .unwrap();
}

pub(super) fn phase_of(b: &saman::Blocking, root: &Path, id: &str) -> forseti::disk::folder::Phase {
    Register::open(b, root)
        .unwrap()
        .folder(id)
        .map(|f| f.phase)
        .unwrap()
}

fn mode_of(b: &saman::Blocking, p: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    eitri::fs::metadata(b, p).unwrap().permissions().mode() & 0o777
}

// [D] A merged layer brings its files with the modes they have in the layer (0444 in one that an earlier runner closed): the
// folder owes the walk after the merge, is settling until it ends, and its files are writable after it. A dropped one owes none.
#[test]
fn a_merged_layer_owes_the_walk_and_a_dropped_one_does_not() {
    use forseti::disk::folder::Phase;
    use std::os::unix::fs::PermissionsExt;
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, _) = layered(b, root.path());
        let (l, ty) = at(b, &mut p, &[("a.rs", "2")]);
        let up = l.layer.clone().unwrap();
        put(b, &up.upper, "vendor/f.c", "x");
        let (id, f) = (l.id.clone(), folder_of(&p, &l));
        let end = p.release_layer(b, l, &ty, (true, None)).unwrap();
        assert_eq!(end, End::Closed { good: true });
        // a layer that an earlier runner closed has the modes its job's tool gave the files
        eitri::fs::set_permissions(
            b,
            up.upper.join("vendor/f.c"),
            std::fs::Permissions::from_mode(0o444),
        )
        .unwrap();
        p.settle_layers(b);
        assert_eq!(phase_of(b, root.path(), &id), Phase::Settling);
        assert_eq!(mode_of(b, &f.join("data/vendor/f.c")), 0o444);
        p.settle_writable(b);
        assert_eq!(phase_of(b, root.path(), &id), Phase::Free);
        assert_eq!(mode_of(b, &f.join("data/vendor/f.c")) & 0o200, 0o200);
        // a layer that is dropped changed nothing: no walk is owed
        let (l, ty) = at(b, &mut p, &[("a.rs", "2")]);
        let id = l.id.clone();
        let end = p.release_layer(b, l, &ty, (false, None)).unwrap();
        assert!(matches!(end, End::Discarded { .. }), "{end:?}");
        assert!(
            p.settle_layers(b).is_empty(),
            "the settle drops it, no merge"
        );
        assert_eq!(phase_of(b, root.path(), &id), Phase::Free);
    })
    .unwrap();
}

/// A borrow of STAGE (share `objects`) at the tree of FILES.
pub(super) fn at_stage(
    b: &saman::Blocking,
    p: &mut Pool,
    files: &[(&str, &str)],
    stage: &str,
) -> (Lease, Vec<(String, String)>) {
    let (src, tree) = source(b, files);
    let l = p
        .borrow_all(
            b,
            &[(key(Role::Author, None), target())],
            src.path(),
            ("w", stage, "objects"),
            &tree,
        )
        .unwrap()
        .remove(0);
    (l, tree)
}

// [D] (10.1, 10.5 test 3) Two layers read one folder: the first to close waits (closed, nothing merged: the other still reads
// the folder), the last-closed good one is merged, the other is removed, no file of it is in the folder.
#[test]
fn the_last_closed_good_layer_merges_and_the_other_is_removed() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, _) = layered(b, root.path());
        let (first, ty) = at(b, &mut p, &[("a.rs", "2")]);
        let (second, _) = at(b, &mut p, &[("a.rs", "2")]);
        assert_eq!(first.n, second.n, "both read the one idle folder");
        put(b, &first.layer.clone().unwrap().upper, "one", "1");
        put(b, &second.layer.clone().unwrap().upper, "two", "2");
        let f = folder_of(&p, &first);
        let (first_up, id) = (first.layer.clone().unwrap().upper, first.id.clone());
        let end = p.release_layer(b, first, &ty, (true, None)).unwrap();
        assert_eq!(end, End::Closed { good: true });
        assert!(
            !eitri::fs::present(b, f.join("data/one")),
            "nothing is merged while a layer is open"
        );
        assert_eq!(
            phase_of(b, root.path(), &id),
            forseti::disk::folder::Phase::Shared
        );
        assert!(
            eitri::fs::present(b, &first_up),
            "a closed layer keeps its files until the merge"
        );
        let end = p.release_layer(b, second, &ty, (true, None)).unwrap();
        assert_eq!(end, End::Closed { good: true });
        assert_eq!(p.settle_layers(b).len(), 1, "the settle merges one");
        assert!(eitri::fs::present(b, f.join("data/two")));
        assert!(
            !eitri::fs::present(b, f.join("data/one")),
            "the older layer is removed, not merged"
        );
        assert!(!eitri::fs::present(b, &first_up));
        p.settle_writable(b);
        assert_eq!(
            phase_of(b, root.path(), &id),
            forseti::disk::folder::Phase::Free
        );
    })
    .unwrap();
}

/// The `gone-*` folders under folder F's layers.
fn gone_of(b: &saman::Blocking, f: &Path) -> Vec<std::path::PathBuf> {
    super::subdirs(b, &f.join(layer::LAYERS))
        .into_iter()
        .filter(|d| {
            d.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("gone-"))
        })
        .collect()
}

// [D] (desktop, 2026-12-21: merges of 75 to 211 s, the unlinks of GBs of replaced files and of the other layers inside the
// merge window, while every job of the share waited) The merge only renames: the lower file a layer file replaces moves
// into the finished layers, the older layer is not removed, and the folder's merge is on record as ended with every byte
// still on disk. The walk frees the folder; only then does the removal of the finished layers run.
#[test]
fn the_merge_only_renames_and_the_removal_runs_after_the_folder_is_free() {
    use std::os::unix::fs::MetadataExt;
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, _) = layered(b, root.path());
        let (first, ty) = at(b, &mut p, &[("a.rs", "2")]);
        let (second, _) = at(b, &mut p, &[("a.rs", "2")]);
        let f = folder_of(&p, &first);
        let id = first.id.clone();
        let old_ino = eitri::fs::metadata(b, f.join("data/built")).unwrap().ino();
        put(b, &first.layer.clone().unwrap().upper, "one", "1");
        put(
            b,
            &second.layer.clone().unwrap().upper,
            "built",
            "object file of tree Y",
        );
        p.release_layer(b, first, &ty, (true, None)).unwrap();
        p.release_layer(b, second, &ty, (true, None)).unwrap();
        assert_eq!(p.settle_layers(b).len(), 1, "the settle merges one");
        assert_eq!(text(b, &f.join("data/built")), "object file of tree Y");
        assert_eq!(
            phase_of(b, root.path(), &id),
            Phase::Settling,
            "the merge has ended"
        );
        let gone = gone_of(b, &f);
        assert_eq!(
            gone.len(),
            2,
            "both finished layers wait for their removal: {gone:?}"
        );
        let inos: Vec<u64> = gone.iter().flat_map(|g| inodes_under(b, g)).collect();
        assert!(
            inos.contains(&old_ino),
            "the replaced lower file was moved, not unlinked, in the merge"
        );
        p.settle_writable(b);
        assert_eq!(
            phase_of(b, root.path(), &id),
            Phase::Free,
            "the folder is free"
        );
        assert_eq!(
            p.remove_gone(b),
            2,
            "the removal runs after the folder is free"
        );
        assert!(gone_of(b, &f).is_empty());
    })
    .unwrap();
}

/// The inode numbers of the files under DIR.
fn inodes_under(b: &saman::Blocking, dir: &Path) -> Vec<u64> {
    use std::os::unix::fs::MetadataExt;
    let mut out = vec![];
    let Ok(rd) = eitri::fs::read_dir(b, dir) else {
        return out;
    };
    for e in rd.flatten() {
        let p = e.path();
        let Ok(m) = eitri::fs::symlink_metadata(b, &p) else {
            continue;
        };
        if m.is_dir() {
            out.extend(inodes_under(b, &p));
        } else {
            out.push(m.ino());
        }
    }
    out
}

// [D] A job that did not end well leaves the folder as it was.
#[test]
fn a_layer_of_a_job_that_did_not_end_well_is_dropped() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, _) = layered(b, root.path());
        let (l, ty) = at(b, &mut p, &[("a.rs", "2")]);
        put(b, &l.layer.clone().unwrap().upper, "half", "x");
        let f = folder_of(&p, &l);
        let end = p.release_layer(b, l, &ty, (false, None)).unwrap();
        assert_eq!(
            end,
            End::Discarded {
                why: Why::NotFinished
            }
        );
        assert!(!eitri::fs::present(b, f.join("data/half")));
        assert_eq!(
            p.meta_at(b, &f)
                .manifest
                .unwrap()
                .get("a.rs")
                .map(String::as_str),
            Some("blob-1")
        );
    })
    .unwrap();
}

// [D] A merge that fails (the folder's `data` is not a folder any more, so no entry can move into it) trashes the folder
// whole: it is neither lent nor kept. The failure does not depend on a file mode, so it fails for root too (the old
// container's tests run as root, which ignores a mode).
#[test]
fn a_merge_that_fails_trashes_the_folder() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, _) = layered(b, root.path());
        let (l, ty) = at(b, &mut p, &[("a.rs", "2")]);
        put(b, &l.layer.clone().unwrap().upper, "new", "x");
        let f = folder_of(&p, &l);
        eitri::fs::remove_dir_all(b, f.join("data")).unwrap();
        eitri::replace_file(b, &f.join("data"), AsRef::<[u8]>::as_ref(&"a file")).unwrap();
        let id = l.id.clone();
        let end = p.release_layer(b, l, &ty, (true, None)).unwrap();
        assert_eq!(end, End::Closed { good: true });
        assert!(p.settle_layers(b).is_empty(), "the merge failed");
        assert!(
            !eitri::fs::present(b, &f),
            "the folder of a failed merge is trashed"
        );
        let reg = Register::open(b, root.path()).unwrap();
        assert!(
            reg.get(&id).is_none()
                || !matches!(
                    reg.state(&id),
                    Some(forseti::disk::state::ItemState::Kept { .. })
                ),
            "and it is not kept"
        );
    })
    .unwrap();
}

// [D] The merge is the job's view: what the job deleted (a whiteout) is deleted, a directory it made anew (opaque) holds
// only what it wrote, the rest of the folder stays. Made with a real overlay mount in a user namespace.
#[test]
fn the_merge_follows_whiteouts_and_opaque_directories_of_a_real_overlay() {
    if !crate::platform::HAS_OVERLAY {
        return;
    }
    saman::entry(|b| {
        // The kernel refuses an upper folder on a file system that is itself an overlay (the old check container's `/tmp`
        // is one). The folders go where the mount works: the temp folder, else the folder of the test binary (the target
        // folder, a volume). No place that works: the test fails and names each place with the kernel's answer.
        let mut places: Vec<std::path::PathBuf> = vec![std::env::temp_dir()];
        if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) {
            places.push(dir);
        }
        let script = "mount -t overlay overlay -o \"lowerdir=$1/lower,upperdir=$1/upper,workdir=$1/work,userxattr\" \"$1/merged\" \
             && rm \"$1/merged/gone\" && rm -r \"$1/merged/old\" && mkdir \"$1/merged/old\" && echo n > \"$1/merged/old/new\" \
             && echo c > \"$1/merged/keep/c\" && echo f > \"$1/merged/fresh\"";
        let mut refused = vec![];
        let mut found = None;
        for place in &places {
            let d = tempfile::tempdir_in(place).unwrap();
            let t = d.path();
            for n in ["lower", "upper", "work", "merged"] {
                eitri::fs::create_dir_all(b, t.join(n)).unwrap();
            }
            put(b, &t.join("lower"), "kept", "k");
            put(b, &t.join("lower"), "gone", "g");
            put(b, &t.join("lower"), "old/a", "a");
            put(b, &t.join("lower"), "keep/b", "b");
            let out = crate::tool::limited(
                b,
                Path::new("unshare"),
                &["-Urm", "sh", "-c", script, "sh", t.to_str().unwrap()],
                &[],
                std::time::Duration::from_secs(60),
            )
            .expect("unshare runs: the overlay tests need a user namespace");
            if out.status.success() {
                found = Some(d);
                break;
            }
            refused.push(format!("{}: {}", place.display(), String::from_utf8_lossy(&out.stderr)));
        }
        let Some(d) = found else {
            panic!("an overlay mounts in a user namespace on none of these file systems: {refused:?}");
        };
        let t = d.path();
        crate::platform::open_work(b, &t.join("work/work"));
        let mut old = layer::SetAside::in_folder(b, t.join("old"));
        let mut calls = layer::MergeCalls::default();
        let moved = layer::merge_into(b, &t.join("lower"), &t.join("upper"), &mut old, &mut calls, &|| false)
            .unwrap()
            .entries;
        assert!(moved >= 4, "{moved}");
        let lower = t.join("lower");
        assert!(!eitri::fs::present(b, lower.join("gone")), "a whiteout deletes");
        assert!(!eitri::fs::present(b, lower.join("old/a")), "an opaque directory shows nothing of the lower one");
        assert_eq!(text(b, &lower.join("old/new")), "n\n");
        assert_eq!(text(b, &lower.join("keep/b")), "b", "a directory the job added to keeps its files");
        assert_eq!(text(b, &lower.join("keep/c")), "c\n");
        assert_eq!(text(b, &lower.join("kept")), "k");
        assert_eq!(text(b, &lower.join("fresh")), "f\n");
    })
    .unwrap();
}

// [D] (desktop, 2026-12-21: 116 entries merged in 4.5 s once and in 46.5 s once, all of it in the renames part) A merge
// counts each file system call it makes by kind, so its log line says which call waited: a file that replaces one (the
// old one set aside, then the new one renamed in), a new folder (renamed whole), and a folder merged into (an xattr read,
// its mode and its time set after its own entries).
#[test]
fn a_merge_counts_its_calls_by_kind() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let t = d.path();
        put(b, &t.join("lower"), "a", "old");
        eitri::fs::create_dir_all(b, t.join("lower/e")).unwrap();
        put(b, &t.join("upper"), "a", "new");
        put(b, &t.join("upper"), "d/f", "f");
        put(b, &t.join("upper"), "e/x", "x");
        let mut old = layer::SetAside::in_folder(b, t.join("old"));
        let mut calls = layer::MergeCalls::default();
        let syncs = eitri::dir_syncs();
        let moved = layer::merge_into(b, &t.join("lower"), &t.join("upper"), &mut old, &mut calls, &|| false)
            .unwrap()
            .entries;
        assert_eq!(moved, 3);
        assert_eq!(
            eitri::dir_syncs() - syncs,
            0,
            "no rename of the merge syncs its folders: the merge syncs the file system once, after them"
        );
        let n = |t: layer::Tally| t.n;
        assert_eq!(
            (
                n(calls.readdir),
                n(calls.stat),
                n(calls.xattr),
                n(calls.chmod),
                n(calls.rename),
                n(calls.set_times)
            ),
            // the readdirs: the links' check reads each of the layer's three folders, the merge the two it goes into
            (3 + 2, 11, 1, 1, 4, 1),
            "{calls:?}"
        );
    })
    .unwrap();
}

// [D] (desktop, 2026-12-21: the renames are unsynced, so their durability is the one sync after them) The merge's end is
// never recorded before its sync returns: at the sync the folder is still `Changing(Merge)` (a crash there is trashed
// whole at the restart), and a sync that fails ends the merge as failed, with no merge end on record.
#[test]
fn a_merge_records_its_end_only_after_its_sync_returns() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, _) = layered(b, root.path());
        let (l, ty) = at(b, &mut p, &[("a.rs", "2")]);
        put(b, &l.layer.clone().unwrap().upper, "built", "y");
        let (id, f) = (l.id.clone(), folder_of(&p, &l));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (rroot, rid, rseen) = (root.path().to_path_buf(), id.clone(), seen.clone());
        p.on_sync = Some(Arc::new(move |b, _dir| {
            saman::lock(&rseen).push(phase_of(b, &rroot, &rid));
            Err(villa::Error::internal("the test's sync fails"))
        }));
        p.release_layer(b, l, &ty, (true, None)).unwrap();
        assert!(
            p.settle_layers(b).is_empty(),
            "a failed sync is a failed merge"
        );
        assert_eq!(
            *saman::lock(&seen),
            vec![Phase::Changing(forseti::disk::folder::Op::Merge)],
            "at the sync, the merge has not ended on record"
        );
        assert!(
            !eitri::fs::present(b, &f),
            "the folder whose merge did not end is trashed"
        );
    })
    .unwrap();
}

// [D] (desktop, 2026-12-22: a merge's `syncfs` took 0.04 to 90 s, as other jobs' dirty pages decided) A merge names
// each directory its renames changed (both ends of each rename, and the set-aside folder), each once: the barrier
// commits only these, never the whole file system.
#[test]
fn a_merge_names_the_directories_its_renames_changed() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let t = d.path();
        put(b, &t.join("lower"), "a", "old");
        eitri::fs::create_dir_all(b, t.join("lower/e")).unwrap();
        put(b, &t.join("upper"), "a", "new");
        put(b, &t.join("upper"), "d/f", "f");
        put(b, &t.join("upper"), "e/x", "x");
        let mut old = layer::SetAside::in_folder(b, t.join("old"));
        let mut calls = layer::MergeCalls::default();
        let moved = layer::merge_into(
            b,
            &t.join("lower"),
            &t.join("upper"),
            &mut old,
            &mut calls,
            &|| false,
        )
        .unwrap();
        let mut dirs = moved.dirs.clone();
        dirs.sort();
        let mut want = vec![
            t.join("lower"),
            t.join("lower/e"),
            t.join("old"),
            t.join("upper"),
            t.join("upper/e"),
        ];
        want.sort();
        assert_eq!(dirs, want, "{:?}", moved.dirs);
    })
    .unwrap();
}

// [D] (the reboot rule's barrier) The merge's record follows a commit of the directories it changed, not a sync of the
// whole file system.
#[test]
fn a_merge_commits_its_directories_and_never_syncs_the_file_system() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, _) = layered(b, root.path());
        let (l, ty) = at(b, &mut p, &[("a.rs", "2")]);
        put(b, &l.layer.clone().unwrap().upper, "built", "y");
        p.release_layer(b, l, &ty, (true, None)).unwrap();
        let (fs_before, commits_before) = (eitri::fs_syncs(), eitri::metadata_commits());
        p.settle_layers(b);
        assert_eq!(
            eitri::fs_syncs() - fs_before,
            0,
            "no sync of the whole file system"
        );
        assert!(
            eitri::metadata_commits() > commits_before,
            "the merge commits the directories it changed"
        );
    })
    .unwrap();
}

/// The open layer of folder ID with the closed layer it stacks on.
fn stacked_on(b: &saman::Blocking, root: &Path, id: &str) -> Vec<Option<String>> {
    Register::open(b, root)
        .unwrap()
        .folder(id)
        .unwrap()
        .layers
        .into_iter()
        .filter_map(|l| match l.state {
            forseti::disk::folder::LayerState::Open { over, .. } => Some(over),
            _ => None,
        })
        .collect()
}

/// A STOP for [`Pool::merge_folder`] that lets N entries go, then asks the merge to stop.
fn stop_after(n: u32) -> impl Fn() -> bool {
    let asked = std::cell::Cell::new(0);
    move || {
        asked.set(asked.get() + 1);
        asked.get() > n
    }
}

// [D] (the settle scheduler, rule 2) A writer of the stage does not wait for the merge of a good closed layer: it takes a
// layer stacked on it (the same folder, `over` on record, its stack mounted as its lower), and the merge of the chain
// puts both layers in the folder.
#[test]
fn a_writer_stacks_on_a_closed_layer_instead_of_waiting() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, _) = layered(b, root.path());
        p.stack_probe = Some(8);
        let (first, ty) = at_stage(b, &mut p, &[("a.rs", "2")], "compile");
        put(b, &first.layer.clone().unwrap().upper, "one", "1");
        let (id, f) = (first.id.clone(), folder_of(&p, &first));
        p.release_layer(b, first, &ty, (true, None)).unwrap();
        let (src, tree) = source(b, &[("a.rs", "2")]);
        let second = p.borrow_all(
            b,
            &[(key(Role::Author, None), target())],
            src.path(),
            ("w", "compile", "objects"),
            &tree,
        );
        let second = match second {
            Ok(mut l) => l.remove(0),
            Err(e) => panic!("the writer stacks instead of waiting: {e:?}"),
        };
        assert_eq!(second.id, id, "the same warm folder");
        assert_eq!(stacked_on(b, root.path(), &id), [Some("l1".to_string())]);
        assert!(
            second.layer.as_ref().is_some_and(|l| l.lower.is_some()),
            "its stack is its lower"
        );
        put(b, &second.layer.clone().unwrap().upper, "two", "2");
        p.release_layer(b, second, &ty, (true, None)).unwrap();
        assert_eq!(p.settle_layers(b).len(), 1, "one merge of the chain");
        assert_eq!(
            text(b, &f.join("data/one")),
            "1",
            "the lower layer of the chain"
        );
        assert_eq!(text(b, &f.join("data/two")), "2", "the layer on it");
        assert_eq!(phase_of(b, root.path(), &id), Phase::Settling);
    })
    .unwrap();
}

// [D] (the settle scheduler, the stack bound) A chain at the stack bound takes no new stacked layer: the writer waits for
// the merge (`MergeWaiting`), and the merge of the chain lets it go. The drain mark (here at 1) stops no stack.
#[test]
fn a_chain_at_the_bound_waits_for_its_merge() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let mut p = pool(b, root.path(), 1);
        p.plain_seed = true;
        let k = key(Role::Author, None);
        let build = staged(b, &mut p, &k, "w", "compile");
        done(b, &mut p, build, "w");
        p.way = Some(Method::Overlay);
        p.stack_probe = Some(2);
        p.merge.drain_at = Some(1);
        let (first, ty) = at_stage(b, &mut p, &[("a.rs", "2")], "compile");
        put(b, &first.layer.clone().unwrap().upper, "one", "1");
        let f = folder_of(&p, &first);
        p.release_layer(b, first, &ty, (true, None)).unwrap();
        let (src, tree) = source(b, &[("a.rs", "2")]);
        let second = p
            .borrow_all(
                b,
                &[(k.clone(), target())],
                src.path(),
                ("w", "compile", "objects"),
                &tree,
            )
            .map(|mut l| l.remove(0));
        let Ok(second) = second else {
            panic!("a chain of 1 is under the bound 2, past the mark: {second:?}");
        };
        put(b, &second.layer.clone().unwrap().upper, "two", "2");
        p.release_layer(b, second, &ty, (true, None)).unwrap();
        let third = p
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
                third,
                Err(super::BorrowError::Busy(
                    forseti::WaitReason::MergeWaiting { .. }
                ))
            ),
            "the chain is at its stack bound: the writer waits: {third:?}"
        );
        assert_eq!(p.settle_layers(b).len(), 1);
        assert_eq!(text(b, &f.join("data/one")), "1");
        assert_eq!(text(b, &f.join("data/two")), "2");
    })
    .unwrap();
}

// [D] (the settle scheduler, rule 5) A merge asked to stop ends between two entries (a yield): the folder stays
// `Changing(Merge)` with part of the layer moved, and the next merge of it moves the rest and ends as one merge.
#[test]
fn a_yielded_merge_resumes_and_ends_as_one_merge() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, _) = layered(b, root.path());
        let (l, ty) = at(b, &mut p, &[("a.rs", "2")]);
        let up = l.layer.clone().unwrap().upper;
        for n in ["e1", "e2", "e3", "e4"] {
            put(b, &up, n, n);
        }
        let (id, f) = (l.id.clone(), folder_of(&p, &l));
        p.release_layer(b, l, &ty, (true, None)).unwrap();
        assert_eq!(
            p.merge_folder(b, &id, &stop_after(1)).map(|(end, _)| end),
            Some(super::Finish::Yielded)
        );
        assert_eq!(
            phase_of(b, root.path(), &id),
            Phase::Changing(forseti::disk::folder::Op::Merge)
        );
        // one entry of the upper (in its read order) went before the stop: at most one of these
        let left = ["e1", "e2", "e3", "e4"]
            .iter()
            .filter(|n| eitri::fs::present(b, up.join(n)))
            .count();
        assert!(left >= 3, "the stop held the rest back: {left} left");
        assert_eq!(
            p.merge_folder(b, &id, &|| false).map(|(end, _)| end),
            Some(super::Finish::Merged)
        );
        for n in ["e1", "e2", "e3", "e4"] {
            assert_eq!(text(b, &f.join("data").join(n)), n);
        }
        assert_eq!(phase_of(b, root.path(), &id), Phase::Settling);
    })
    .unwrap();
}

// [D] (the settle scheduler, resumable merges) A restart no longer trashes a folder whose merge did not end: it stays
// `Changing(Merge)` from its record, and the next merge goes on where the last one stopped.
#[test]
fn a_restart_resumes_a_merge_from_its_record() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, _) = layered(b, root.path());
        let (l, ty) = at(b, &mut p, &[("a.rs", "2")]);
        let up = l.layer.clone().unwrap().upper;
        for n in ["e1", "e2", "e3"] {
            put(b, &up, n, n);
        }
        let (id, f) = (l.id.clone(), folder_of(&p, &l));
        p.release_layer(b, l, &ty, (true, None)).unwrap();
        assert_eq!(
            p.merge_folder(b, &id, &stop_after(1)).map(|(end, _)| end),
            Some(super::Finish::Yielded)
        );
        let mut reg = Register::open(b, root.path()).unwrap();
        crate::sync::guard::restart(b, &mut reg);
        assert!(eitri::fs::present(b, &f), "the folder is not trashed");
        assert_eq!(
            phase_of(b, root.path(), &id),
            Phase::Changing(forseti::disk::folder::Op::Merge),
            "its record says the merge goes on"
        );
        assert_eq!(
            p.merge_folder(b, &id, &|| false).map(|(end, _)| end),
            Some(super::Finish::Merged)
        );
        for n in ["e1", "e2", "e3"] {
            assert_eq!(text(b, &f.join("data").join(n)), n);
        }
    })
    .unwrap();
}

// [D] (the release of 474 to 562 s of 2026-12-19: the merge made the whole folder writable first, a walk of every file
// of a 50 GB folder) A merge changes the mode of what it touches and nothing else: a directory it does not touch keeps its
// mode, and a directory it adds to, or replaces in, is made writable when the merge needs it.
#[test]
fn a_merge_changes_the_modes_only_of_what_it_touches() {
    use std::os::unix::fs::PermissionsExt;
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, _build) = layered(b, root.path());
        let (l, tree_y) = at(b, &mut p, &[("a.rs", "2")]);
        let f = folder_of(&p, &l);
        put(b, &f, "data/keep/f", "1");
        put(b, &f, "data/ro/old", "1");
        let mode = |rel: &str| {
            eitri::fs::metadata(b, f.join(rel))
                .unwrap()
                .permissions()
                .mode()
                & 0o777
        };
        for d in ["data/keep", "data/ro"] {
            eitri::fs::set_permissions(b, f.join(d), std::fs::Permissions::from_mode(0o500))
                .unwrap();
        }
        let up = l.layer.clone().unwrap().upper;
        put(b, &up, "ro/new", "2");
        put(b, &up, "top", "t");
        let end = p.release_layer(b, l, &tree_y, (true, None)).unwrap();
        assert_eq!(end, End::Closed { good: true });
        assert_eq!(p.settle_layers(b).len(), 1);
        assert_eq!(
            text(b, &f.join("data/ro/new")),
            "2",
            "a read-only directory is added to"
        );
        assert_eq!(text(b, &f.join("data/top")), "t");
        assert_eq!(
            mode("data/keep"),
            0o500,
            "a directory the merge does not touch keeps its mode"
        );
    })
    .unwrap();
}

// [D] (output-folder review, 6.6 and test 7) A crash in the middle of a merge: the register's record of the folder is
// `Changing(Merge)`, no job takes it, and the runner's start keeps it so (the merge resumes from its record, the settle
// scheduler's resumable merges). No file in the folder says it. A job of its share waits for it (`MergeWaiting`) and
// starts no empty folder (desktop, 2026-12-21: cold builds while a folder merged).
#[test]
fn a_folder_whose_merge_did_not_end_is_never_lent_and_resumes_at_start() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, build) = layered(b, root.path());
        let dir = p
            .partition(&key(Role::Author, None))
            .join(format!("o{build}"));
        let id = p.id_of(&dir);
        let mut reg = Register::open(b, root.path()).unwrap();
        // the layer's own source: what the folder was built from serves
        let built_from = reg
            .folder(&id)
            .and_then(|f| f.content.source().map(str::to_string));
        for e in [
            Ev::LayerOpen {
                id: "l1".into(),
                owner: Default::default(),
                over: None,
            },
            Ev::LayerClose {
                id: "l1".into(),
                source: built_from,
                good: true,
                entries: 0,
            },
            Ev::MergeBegin { id: "l1".into() },
        ] {
            reg.folder_event(b, &id, None, |_| e).unwrap();
        }
        let (src, tree) = source(b, &[("a.rs", "2")]);
        let err = p
            .borrow_all(
                b,
                &[(key(Role::Author, None), target())],
                src.path(),
                ("w", "suite", "objects"),
                &tree,
            )
            .map(|l| l[0].n)
            .unwrap_err();
        assert!(
            matches!(
                err,
                super::BorrowError::Busy(forseti::WaitReason::MergeWaiting { .. })
            ),
            "the folder that is being merged is not lent, and no empty one is made: {err:?}"
        );
        let mut reg = Register::open(b, root.path()).unwrap();
        assert!(crate::sync::guard::restart(b, &mut reg) >= 1);
        assert!(
            eitri::fs::present(b, &dir),
            "the folder of a merge that did not end stays for its resume"
        );
        assert_eq!(
            phase_of(b, root.path(), &id),
            Phase::Changing(forseti::disk::folder::Op::Merge)
        );
        assert!(
            !eitri::fs::present(b, dir.join("merging")),
            "no mark file is kept"
        );
    })
    .unwrap();
}

fn layers_of(b: &saman::Blocking, root: &Path, id: &str) -> Vec<(String, bool)> {
    use forseti::disk::folder::LayerState;
    Register::open(b, root)
        .unwrap()
        .folder(id)
        .map(|f| {
            f.layers
                .iter()
                .map(|l| (l.id.clone(), matches!(l.state, LayerState::Open { .. })))
                .collect()
        })
        .unwrap_or_default()
}

// [D] (10.2) A job over a folder is a layer, the first job of the stage too: the lower is a folder no job writes in place.
// The record says `Shared` with the layer open, the folder's content is as it was, and the job starts warm.
#[test]
fn every_job_of_the_stage_runs_as_a_layer_and_the_second_joins_the_first() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, build) = layered(b, root.path());
        let (first, _) = at_stage(b, &mut p, &[("a.rs", "2")], "compile");
        assert_eq!(first.n, build, "the stage's own folder");
        assert!(first.layer.is_some(), "the first job layers too");
        assert_eq!(first.borrow, super::Borrow::Warm);
        let id = first.id.clone();
        assert_eq!(phase_of(b, root.path(), &id), Phase::Shared);
        assert_eq!(layers_of(b, root.path(), &id), [("l1".to_string(), true)]);
        let (second, _) = at_stage(b, &mut p, &[("a.rs", "2")], "compile");
        assert_eq!(
            second.n, build,
            "a second job of the stage is a layer over the same folder, not a new folder"
        );
        assert_eq!(second.borrow, super::Borrow::Warm);
        assert_eq!(layers_of(b, root.path(), &id).len(), 2);
        assert_eq!(
            text(b, &folder_of(&p, &first).join("data/built")),
            "object file"
        );
    })
    .unwrap();
}

// [D] (10.1) A job that wrote nothing, or one that did not end well, makes no merge: the layers are dropped and the lower is
// as it was, built.
#[test]
fn layers_that_are_not_good_are_dropped_and_the_lower_stays_built() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, _) = layered(b, root.path());
        let (l, ty) = at_stage(b, &mut p, &[("a.rs", "2")], "compile");
        let (id, f) = (l.id.clone(), folder_of(&p, &l));
        let up = l.layer.clone().unwrap().upper;
        let end = p.release_layer(b, l, &ty, (true, None)).unwrap();
        assert!(
            matches!(end, End::Discarded { .. }),
            "a job that wrote nothing: {end:?}"
        );
        assert!(p.settle_layers(b).is_empty(), "the settle drops it");
        assert_eq!(phase_of(b, root.path(), &id), Phase::Free);
        assert!(!eitri::fs::present(b, &up));
        assert_eq!(
            p.meta_at(b, &f)
                .manifest
                .unwrap()
                .get("a.rs")
                .map(String::as_str),
            Some("blob-1"),
            "the lower is still built from tree X"
        );
    })
    .unwrap();
}

// [D] (10.5 test 2) A layer that is not good is never merged, and a merge never starts while a layer is open: the first
// layer closes good while the second is open (nothing merges); the second ends badly, and then the first merges.
#[test]
fn a_good_layer_merges_when_the_last_open_layer_ends_badly() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, _) = layered(b, root.path());
        let (first, ty) = at_stage(b, &mut p, &[("a.rs", "2")], "compile");
        let (second, _) = at_stage(b, &mut p, &[("a.rs", "2")], "compile");
        put(b, &first.layer.clone().unwrap().upper, "one", "1");
        put(b, &second.layer.clone().unwrap().upper, "two", "2");
        let (id, f) = (first.id.clone(), folder_of(&p, &first));
        p.release_layer(b, first, &ty, (true, None)).unwrap();
        assert!(!eitri::fs::present(b, f.join("data/one")));
        let end = p.release_layer(b, second, &ty, (false, None)).unwrap();
        assert_eq!(
            end,
            End::Discarded {
                why: Why::NotFinished
            }
        );
        assert_eq!(
            p.settle_layers(b).len(),
            1,
            "the settle merges the good one"
        );
        assert_eq!(text(b, &f.join("data/one")), "1", "the good layer merged");
        assert!(
            !eitri::fs::present(b, f.join("data/two")),
            "the bad one did not"
        );
        p.settle_writable(b);
        assert_eq!(phase_of(b, root.path(), &id), Phase::Free);
    })
    .unwrap();
}

// [D] (10.2, 10.5 test 5; the manager's rule of 2026-12-20) Overlapping jobs do not keep a merge away: once a good layer has
// closed, the folder takes no new layer. A third job of the stage waits for the merge (`MergeWaiting`, its wait on the
// folder's record): the stage's only folder comes soon, so it builds nothing cold in a new folder (the warm-pick rule,
// desktop 2026-12-21). The merge starts when the layers that were open end.
#[test]
fn a_waiting_merge_is_not_starved_by_a_third_job() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, _) = layered(b, root.path());
        let (first, ty) = at_stage(b, &mut p, &[("a.rs", "2")], "compile");
        let (second, _) = at_stage(b, &mut p, &[("a.rs", "2")], "compile");
        put(b, &first.layer.clone().unwrap().upper, "one", "1");
        put(b, &second.layer.clone().unwrap().upper, "two", "2");
        let (id, f) = (first.id.clone(), folder_of(&p, &first));
        p.release_layer(b, first, &ty, (true, None)).unwrap();
        let (src, tree) = source(b, &[("a.rs", "2")]);
        let third = p
            .borrow_all(
                b,
                &[(key(Role::Author, None), target())],
                src.path(),
                ("w", "compile", "objects"),
                &tree,
            )
            .map(|l| l[0].n);
        assert!(
            matches!(
                third,
                Err(super::BorrowError::Busy(
                    forseti::WaitReason::MergeWaiting { .. }
                ))
            ),
            "the folder with a good layer closed takes no new layer, and the job waits for it: {third:?}"
        );
        assert!(
            Register::open(b, root.path())
                .unwrap()
                .folder(&id)
                .unwrap()
                .writer_waits,
            "the wait is on the folder's record: no view stacks on it"
        );
        assert_eq!(
            layers_of(b, root.path(), &id).len(),
            2,
            "no layer was added"
        );
        let end = p.release_layer(b, second, &ty, (true, None)).unwrap();
        assert_eq!(end, End::Closed { good: true });
        assert_eq!(
            p.settle_layers(b).len(),
            1,
            "the merge begins once the layers that were open ended"
        );
        assert_eq!(text(b, &f.join("data/two")), "2");
        p.settle_writable(b);
        assert_eq!(phase_of(b, root.path(), &id), Phase::Free);
    })
    .unwrap();
}

// [D] (10.2) With no room for a new folder, the job waits and the wait names the merge.
#[test]
fn a_job_waits_for_the_merge_and_the_wait_says_so() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let mut p = pool(b, root.path(), 1);
        p.plain_seed = true;
        let k = key(Role::Author, None);
        let build = staged(b, &mut p, &k, "w", "compile");
        done(b, &mut p, build, "w");
        p.way = Some(Method::Overlay);
        let (first, ty) = at_stage(b, &mut p, &[("a.rs", "2")], "compile");
        put(b, &first.layer.clone().unwrap().upper, "one", "1");
        let (second, _) = at_stage(b, &mut p, &[("a.rs", "2")], "compile");
        p.release_layer(b, first, &ty, (true, None)).unwrap();
        let (src, tree) = source(b, &[("a.rs", "2")]);
        let err = p
            .borrow_all(
                b,
                &[(k.clone(), target())],
                src.path(),
                ("w", "compile", "objects"),
                &tree,
            )
            .unwrap_err();
        assert!(
            matches!(
                err,
                super::BorrowError::Busy(forseti::WaitReason::MergeWaiting { .. })
            ),
            "{err:?}"
        );
        drop(second);
    })
    .unwrap();
}

// [D] (10.3) A restart ends the layers no job holds: an open layer whose lock is gone closes as not good, and the layers of
// a folder with none good are removed (the lower stays built); the files of a layer that is gone are gone.
#[test]
fn a_restart_drops_the_layers_no_job_holds() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, _) = layered(b, root.path());
        let (l, _) = at_stage(b, &mut p, &[("a.rs", "2")], "compile");
        let (id, f) = (l.id.clone(), folder_of(&p, &l));
        put(b, &l.layer.clone().unwrap().upper, "half", "x");
        drop(l);
        let mut reg = Register::open(b, root.path()).unwrap();
        assert!(crate::sync::guard::restart(b, &mut reg) >= 1);
        let reg = Register::open(b, root.path()).unwrap();
        let rec = reg.folder(&id).unwrap();
        assert_eq!(rec.phase, Phase::Free);
        assert!(rec.layers.is_empty());
        assert!(rec.content.source().is_some(), "the lower stays built");
        assert!(
            !eitri::fs::present(b, f.join("layers/l1")),
            "the layer files are removed"
        );
        assert!(!eitri::fs::present(b, f.join("data/half")));
    })
    .unwrap();
}

// [D] (10.3) A restart that finds a good layer closed and none open leaves the folder waiting for its merge; the settle step
// runs the merge (and a restart twice is a restart once).
#[test]
fn a_restart_leaves_a_good_layer_to_merge_and_the_settle_step_merges_it() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, _) = layered(b, root.path());
        let (first, ty) = at_stage(b, &mut p, &[("a.rs", "2")], "compile");
        let (second, _) = at_stage(b, &mut p, &[("a.rs", "2")], "compile");
        put(b, &first.layer.clone().unwrap().upper, "one", "1");
        let (id, f) = (first.id.clone(), folder_of(&p, &first));
        p.release_layer(b, first, &ty, (true, None)).unwrap();
        drop(second);
        let mut reg = Register::open(b, root.path()).unwrap();
        crate::sync::guard::restart(b, &mut reg);
        crate::sync::guard::restart(b, &mut reg);
        let rec = Register::open(b, root.path()).unwrap().folder(&id).unwrap();
        assert_eq!(rec.phase, Phase::Shared);
        assert!(rec.merge_waiting());
        let merged = p.settle_layers(b);
        assert_eq!(
            merged.iter().map(|m| m.0.as_str()).collect::<Vec<_>>(),
            [id.as_str()]
        );
        assert_eq!(text(b, &f.join("data/one")), "1");
        p.settle_writable(b);
        assert_eq!(phase_of(b, root.path(), &id), Phase::Free);
    })
    .unwrap();
}

/// A follower's view (a scratch lease of stage `suite`, share `objects`) at the tree of FILES, where stacks stand.
fn view_at(b: &saman::Blocking, p: &mut Pool, files: &[(&str, &str)]) -> Lease {
    p.stack_probe = Some(8);
    let (src, tree) = source(b, files);
    p.borrow_all_as(
        b,
        &[(key(Role::Author, None), target())],
        src.path(),
        ("w", "suite", "objects"),
        super::LeaseKind::Scratch,
        &tree,
    )
    .unwrap()
    .remove(0)
}

/// The closed layer that the open layer ID of folder FID stacks on, as its record says.
fn over_of(b: &saman::Blocking, root: &Path, fid: &str, id: &str) -> Option<String> {
    use forseti::disk::folder::LayerState;
    let rec = Register::open(b, root).unwrap().folder(fid)?;
    rec.layers
        .into_iter()
        .find(|l| l.id == id)
        .and_then(|l| match l.state {
            LayerState::Open { over, .. } => over,
            LayerState::Closed { .. } => None,
        })
}

// [D] (P6 B) A follower does not wait for the build's merge: its view stacks on the build's closed layer (the record names
// it), its container reads the stack mounted over the folder's files, and the merge waits for the view. The view's release
// unmounts the stack, and then the merge runs.
#[test]
fn a_view_stacks_on_the_builds_closed_layer_before_its_merge() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, build) = layered(b, root.path());
        let (l, ty) = at_stage(b, &mut p, &[("a.rs", "2")], "compile");
        assert_eq!(l.n, build);
        let built = l.layer.clone().unwrap();
        put(b, &built.upper, "built", "y");
        let (id, f) = (l.id.clone(), folder_of(&p, &l));
        p.release_layer(b, l, &ty, (true, None)).unwrap();
        let v = view_at(b, &mut p, &[("a.rs", "2")]);
        assert_eq!(v.n, build, "the view is over the build's folder");
        let layer = v.layer.clone().expect("a view is a layer");
        let lower = f
            .join("layers")
            .join(layer.name())
            .join(super::stack::LOWER);
        assert_eq!(
            layer.lower.as_deref(),
            Some(lower.as_path()),
            "the view reads the stack"
        );
        assert_eq!(v.pooled().path, lower, "the container's lower is the stack");
        assert_eq!(
            over_of(b, root.path(), &id, &layer.name()),
            Some(built.name()),
            "the record names the layer the view stacks on"
        );
        let mark = lower.join(super::stack::TEST_MARK);
        assert!(
            eitri::fs::present(b, &mark),
            "the stack is mounted at the view's lower"
        );
        assert_eq!(
            text(b, &mark),
            built.upper.display().to_string(),
            "the stack is over the build's layer"
        );
        assert!(
            p.settle_layers(b).is_empty(),
            "the view is open: the merge waits"
        );
        p.release_scratch(b, v).unwrap();
        assert!(
            !eitri::fs::present(b, &mark),
            "the view's release unmounts its stack"
        );
        assert_eq!(
            p.settle_layers(b).len(),
            1,
            "the view closed: the merge runs"
        );
        assert_eq!(text(b, &f.join("data/built")), "y");
    })
    .unwrap();
}

/// The source record that the closed layer LAYER of folder FID names, as its record says.
fn layer_source(b: &saman::Blocking, root: &Path, fid: &str, layer: &str) -> String {
    use forseti::disk::folder::LayerState;
    let rec = Register::open(b, root).unwrap().folder(fid).unwrap();
    let l = rec.layers.into_iter().find(|l| l.id == layer).unwrap();
    match l.state {
        LayerState::Closed {
            source: Some(s), ..
        } => s,
        other => panic!("layer {layer} names no source: {other:?}"),
    }
}

/// A pool whose build folder holds tree X (`a.rs` = 1) and has a good closed layer of the stage at tree Y (`a.rs` = 2) that
/// waits for its merge; its file systems stack 8 deep. Returns the folder's register id.
fn closed_at_y(b: &saman::Blocking, root: &Path) -> (Pool, String) {
    let (mut p, _) = layered(b, root);
    p.stack_probe = Some(8);
    let (first, ty) = at_stage(b, &mut p, &[("a.rs", "2")], "compile");
    put(b, &first.layer.clone().unwrap().upper, "built", "y");
    let id = first.id.clone();
    p.release_layer(b, first, &ty, (true, None)).unwrap();
    (p, id)
}

// [D] (the manager, 2026-12-22: a foreign `runstav` rlib in a lent folder; the build saw sources older than the layer it
// stacked on) A writer that stacks on a closed layer builds over that layer's tree, not the folder's: a file that differs
// from the layer's tree gets mtime now, even when it equals the folder's own older tree.
#[test]
fn a_stacked_writer_takes_its_mtimes_from_the_layer_it_stacks_on() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, id) = closed_at_y(b, root.path());
        let (second, _) = at_stage(b, &mut p, &[("a.rs", "1")], "compile");
        assert_eq!(stacked_on(b, root.path(), &id), [Some("l1".to_string())]);
        assert_eq!(
            second.touched, 1,
            "a.rs = 1 differs from the tree of the layer it stacks on (a.rs = 2): it is built again"
        );
    })
    .unwrap();
}

// [D] (the manager, 2026-12-22) A view that stacks on the build's closed layer reads that layer's tree: a file equal to it
// keeps the time the layer was built against, and a file equal only to the folder's older tree gets mtime now.
#[test]
fn a_stacked_view_takes_its_mtimes_from_the_layer_it_stacks_on() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, _) = closed_at_y(b, root.path());
        let at_y = view_at(b, &mut p, &[("a.rs", "2")]);
        assert!(at_y.layer.as_ref().is_some_and(|l| l.lower.is_some()));
        assert_eq!(
            at_y.touched, 0,
            "tree Y is the layer's tree: nothing is new"
        );
        p.release_scratch(b, at_y).unwrap();
        let at_x = view_at(b, &mut p, &[("a.rs", "1")]);
        assert!(at_x.layer.as_ref().is_some_and(|l| l.lower.is_some()));
        assert_eq!(
            at_x.touched, 1,
            "a.rs = 1 differs from the layer's tree (a.rs = 2): it is built again"
        );
    })
    .unwrap();
}

// [D] (the manager, 2026-12-22, a chain of several layers) The basis of a lease is the TOP layer it stacks on: a writer over
// a chain of two (tree Y, then tree Z) at tree Z touches nothing.
#[test]
fn a_lease_over_a_chain_of_two_takes_its_mtimes_from_the_top_layer() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, id) = closed_at_y(b, root.path());
        let (second, tz) = at_stage(b, &mut p, &[("a.rs", "3")], "compile");
        put(b, &second.layer.clone().unwrap().upper, "built", "z");
        p.release_layer(b, second, &tz, (true, None)).unwrap();
        let (third, _) = at_stage(b, &mut p, &[("a.rs", "3")], "compile");
        assert_eq!(stacked_on(b, root.path(), &id), [Some("l2".to_string())]);
        assert_eq!(
            third.touched, 0,
            "tree Z is the tree of the top layer: nothing is built again"
        );
    })
    .unwrap();
}

// [D] (the manager, 2026-12-22) A closed layer whose source record is gone is no source: no lease stacks on it. The stage
// waits for the folder, its own; after the merge nothing says what is in it, so the lease touches every file, and never
// goes by the folder's own older record.
#[test]
fn no_lease_stacks_on_a_layer_whose_source_is_gone_and_its_folder_is_touched_whole() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, id) = closed_at_y(b, root.path());
        let digest = layer_source(b, root.path(), &id, "l1");
        eitri::fs::remove_file(b, crate::sync::sources::path_of(&p.root, &digest)).unwrap();
        let (src, tree) = source(b, &[("a.rs", "1")]);
        let r = p
            .borrow_all(
                b,
                &[(key(Role::Author, None), target())],
                src.path(),
                ("w", "compile", "objects"),
                &tree,
            )
            .map(|l| l[0].n);
        assert!(
            matches!(
                r,
                Err(super::BorrowError::Busy(
                    forseti::WaitReason::MergeWaiting { .. }
                ))
            ),
            "{r:?}"
        );
        assert_eq!(p.settle_layers(b).len(), 1, "the merge runs");
        p.settle_writable(b);
        let (second, _) = at_stage(b, &mut p, &[("a.rs", "1")], "compile");
        assert_eq!(second.id, id);
        assert_eq!(second.touched, 1, "no basis: every file gets mtime now");
    })
    .unwrap();
}

// [D] (P6 B, writers first) The stage's next build finds its folder waiting for the merge and no room for another: it waits
// (`MergeWaiting`), and its wait is on the folder's record, so no new view stacks on the folder and a follower waits for
// the merge. The merge runs once no layer is open and clears the wait.
#[test]
fn a_writer_that_waits_for_the_merge_stops_new_views_on_its_folder() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let mut p = pool(b, root.path(), 1);
        p.plain_seed = true;
        let k = key(Role::Author, None);
        let build = staged(b, &mut p, &k, "w", "compile");
        done(b, &mut p, build, "w");
        p.way = Some(Method::Overlay);
        let (first, ty) = at_stage(b, &mut p, &[("a.rs", "2")], "compile");
        put(b, &first.layer.clone().unwrap().upper, "one", "1");
        let id = first.id.clone();
        p.release_layer(b, first, &ty, (true, None)).unwrap();
        let (src, tree) = source(b, &[("a.rs", "2")]);
        let err = p
            .borrow_all(
                b,
                &[(k.clone(), target())],
                src.path(),
                ("w", "compile", "objects"),
                &tree,
            )
            .unwrap_err();
        assert!(
            matches!(
                err,
                super::BorrowError::Busy(forseti::WaitReason::MergeWaiting { .. })
            ),
            "{err:?}"
        );
        let waits = |b: &saman::Blocking| {
            Register::open(b, root.path())
                .unwrap()
                .folder(&id)
                .unwrap()
                .writer_waits
        };
        assert!(waits(b), "the writer's wait is on record");
        // where stacks stand, the follower would stack on the closed layer if no writer waited
        p.stack_probe = Some(8);
        let follower = p
            .borrow_all_as(
                b,
                &[(k.clone(), target())],
                src.path(),
                ("w", "suite", "objects"),
                super::LeaseKind::Scratch,
                &tree,
            )
            .map(|l| l[0].n);
        assert!(
            matches!(
                follower,
                Err(super::BorrowError::Busy(
                    forseti::WaitReason::MergeWaiting { .. }
                ))
            ),
            "a follower waits for the merge: {follower:?}"
        );
        assert_eq!(
            p.settle_layers(b).len(),
            1,
            "no layer is open: the merge runs"
        );
        assert!(!waits(b), "the merge cleared the wait");
    })
    .unwrap();
}

// [D] (P6 B) A restart closes a view that no job holds: its stack is unmounted, read from the record before the restart
// closes it, and the build's layer still waits for its merge, which the settle runs.
#[test]
fn a_restart_unmounts_the_stack_of_a_view_no_job_holds() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, _) = layered(b, root.path());
        let (l, ty) = at_stage(b, &mut p, &[("a.rs", "2")], "compile");
        put(b, &l.layer.clone().unwrap().upper, "built", "y");
        let id = l.id.clone();
        p.release_layer(b, l, &ty, (true, None)).unwrap();
        let v = view_at(b, &mut p, &[("a.rs", "2")]);
        let layer = v.layer.clone().unwrap();
        let lower = layer.lower.clone().expect("the view is stacked");
        let mark = lower.join(super::stack::TEST_MARK);
        assert!(eitri::fs::present(b, &mark), "the stack is mounted");
        drop(v);
        let mut reg = Register::open(b, root.path()).unwrap();
        crate::sync::guard::restart(b, &mut reg);
        assert!(
            !eitri::fs::present(b, &mark),
            "the restart unmounts the stack of the view it closes"
        );
        let rec = Register::open(b, root.path()).unwrap().folder(&id).unwrap();
        assert!(
            !rec.layer_open(),
            "the view's layer closed: {:?}",
            rec.layers
        );
        assert!(rec.merge_waiting(), "the build's layer waits for its merge");
        assert_eq!(p.settle_layers(b).len(), 1);
    })
    .unwrap();
}

// [D] (fix/c53-volatile) A restart closes a writer's layer that no job holds: the runner's own `volatile` mount of the
// layer (its work folder's `.mnt`) is unmounted, read from the record before the restart closes it.
#[test]
fn a_restart_unmounts_the_own_mount_of_a_layer_no_job_holds() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, _) = layered(b, root.path());
        let (l, _) = at_stage(b, &mut p, &[("a.rs", "1")], "compile");
        let layer = l.layer.clone().unwrap();
        let own = crate::linux::ownmount::OwnMount {
            lowers: vec![l.path.clone()],
            upper: Some(layer.upper.clone()),
            work: layer.work.clone(),
            file: None,
        };
        let at = crate::linux::ownmount::mount(b, &own, None).unwrap();
        let mark = at.join(crate::linux::ownmount::TEST_MARK);
        assert!(eitri::fs::present(b, &mark), "the layer is mounted");
        drop(l);
        let mut reg = Register::open(b, root.path()).unwrap();
        crate::sync::guard::restart(b, &mut reg);
        assert!(
            !eitri::fs::present(b, &mark),
            "the restart unmounts the layer it closes"
        );
    })
    .unwrap();
}

// [D] (P6 B; the settle scheduler's chains) The stack is a read-only overlay of the closed layers' uppers (the chain, its
// top first) over the folder's data, mounted in podman's user and mount namespace, in the folder; a path an option string
// can't carry, or one outside the folder, is refused.
#[test]
fn the_stack_is_a_read_only_overlay_of_the_layer_over_the_data() {
    let call = super::stack::mount_args(
        Path::new("/r/pool/p/o1"),
        Path::new("/r/pool/p/o1/layers/l2/lower"),
        &[PathBuf::from("/r/pool/p/o1/layers/l1/upper")],
        Path::new("/r/pool/p/o1/data"),
    )
    .unwrap();
    let args: Vec<String> = call
        .args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        args,
        [
            "unshare",
            "mount",
            "-t",
            "overlay",
            "overlay",
            "-o",
            "lowerdir+=layers/l1/upper,lowerdir+=data,userxattr",
            "layers/l2/lower"
        ]
    );
    assert_eq!(call.cwd, Path::new("/r/pool/p/o1"));
    for (at, over) in [
        ("/r/a,b", "/r/u"),
        ("/r/a", "/r/u:x"),
        ("/r/a", "/r/u\\x"),
        ("/r/a", "/elsewhere/u"),
    ] {
        assert!(
            super::stack::mount_args(
                Path::new("/r"),
                Path::new(at),
                &[PathBuf::from(over)],
                Path::new("/r/d")
            )
            .is_err(),
            "{at} {over}"
        );
    }
}

// [D] (the installed c51, 2026-12-22: every stack of the author `target` failed "wrong fs type, bad option": the fd-based
// mount API takes an option value of at most 256 bytes, and the lowers were absolute, about 150 bytes each) The stack
// names each lower relative to the folder, one `lowerdir+` each (top first, the data last), and the mount runs in the
// folder: a folder path of any length gives values far under 256 bytes. The share probe builds its options with the same
// builder, so its depth is what a real stack mounts.
#[test]
fn the_stack_names_its_lowers_relative_to_the_folder_one_option_each() {
    let folder = PathBuf::from(format!("/r/{}/o11", "k".repeat(300)));
    let uppers: Vec<PathBuf> = (0..8)
        .rev()
        .map(|i| folder.join(format!("layers/l{i}/upper")))
        .collect();
    let call = super::stack::mount_args(
        &folder,
        &folder.join("layers/l9/lower"),
        &uppers,
        &folder.join("data"),
    )
    .unwrap();
    assert_eq!(call.cwd, folder, "the mount runs in the folder");
    let words: Vec<String> = call
        .args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let mut want: Vec<String> = (0..8)
        .rev()
        .map(|i| format!("lowerdir+=layers/l{i}/upper"))
        .collect();
    want.push("lowerdir+=data".into());
    want.push("userxattr".into());
    assert_eq!(words[6], want.join(","), "{words:?}");
    assert_eq!(words[7], "layers/l9/lower");
    assert!(words[6].split(',').all(|v| v.len() < 256), "{}", words[6]);
    let probe = crate::sync::share::stack_probe_options();
    let deepest = probe.last().expect("the probe's depths");
    assert_eq!(deepest.0, 64);
    let lowers: Vec<String> = (0..63)
        .map(|i| format!("layers/l{i}/upper"))
        .chain(["data".to_string()])
        .collect();
    let lowers: Vec<&str> = lowers.iter().map(String::as_str).collect();
    assert_eq!(
        deepest.1,
        super::stack::stack_option(&lowers),
        "one builder"
    );
    assert!(deepest.1.split(',').all(|v| v.len() < 256), "{}", deepest.1);
}

// [D] (P6 B) A stack that does not mount (here: a test's failed mount) closes the view as not good and keeps its layer
// folder until the settle drops the folder's layers: every layer that the record names has its folder, so the next layer
// of the folder gets a name of its own and its open is never refused.
#[test]
fn a_view_whose_stack_does_not_mount_keeps_its_layer_until_the_settle() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().to_path_buf();
        super::stack::fail_mounts_here(true);
        let (mut p, build) = layered(b, &root);
        p.stack_probe = Some(8);
        let (l, ty) = at_stage(b, &mut p, &[("a.rs", "2")], "compile");
        assert_eq!(l.n, build);
        let (id, f) = (l.id.clone(), folder_of(&p, &l));
        put(b, &l.layer.clone().unwrap().upper, "built", "y");
        p.release_layer(b, l, &ty, (true, None)).unwrap();
        let (src, tree) = source(b, &[("a.rs", "2")]);
        // the follower waits for the merge then: it starts neither empty nor from the folder's older files
        let r = p
            .borrow_all_as(
                b,
                &[(key(Role::Author, None), target())],
                src.path(),
                ("w", "suite", "objects"),
                super::LeaseKind::Scratch,
                &tree,
            )
            .map(|l| l[0].n);
        assert!(
            matches!(
                r,
                Err(super::BorrowError::Busy(
                    forseti::WaitReason::MergeWaiting { .. }
                ))
            ),
            "{r:?}"
        );
        let rec = Register::open(b, &root).unwrap().folder(&id).unwrap();
        assert!(
            rec.layers.len() >= 2,
            "the failed view is on record: {rec:?}"
        );
        for l in &rec.layers {
            assert!(
                eitri::fs::present(b, f.join("layers").join(&l.id)),
                "layer {} is on record, so its folder stays until the settle",
                l.id
            );
        }
        super::stack::fail_mounts_here(false);
        assert_eq!(p.settle_layers(b).len(), 1, "the build's layer merges");
    })
    .unwrap();
}

// [D] (desktop, 2026-12-21: a stopped attempt's layer stayed open, the good layer beside it never merged, and every build
// of the share waited `merge-waiting` until a restart) A layer whose job ended with no release (a stop, a cancel, a launch
// that failed, an end given up: its lease dropped) closes as not good at the next settle, and the good layer that waited
// for it merges.
#[test]
fn a_dropped_leases_layer_closes_at_the_settle_and_the_waiting_merge_runs() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, _) = layered(b, root.path());
        let (stopped, ty) = at_stage(b, &mut p, &[("a.rs", "2")], "compile");
        let (good, _) = at_stage(b, &mut p, &[("a.rs", "2")], "compile");
        put(b, &stopped.layer.clone().unwrap().upper, "half", "x");
        put(b, &good.layer.clone().unwrap().upper, "two", "2");
        let (id, f) = (good.id.clone(), folder_of(&p, &good));
        p.release_layer(b, good, &ty, (true, None)).unwrap();
        // the stopped job's lease goes with no release
        drop(stopped);
        assert_eq!(
            p.settle_layers(b).len(),
            1,
            "the gone job's layer closes and the good one merges"
        );
        assert_eq!(text(b, &f.join("data/two")), "2", "the good layer merged");
        assert!(
            !eitri::fs::present(b, f.join("data/half")),
            "the gone job's layer did not"
        );
        p.settle_writable(b);
        assert_eq!(phase_of(b, root.path(), &id), Phase::Free);
    })
    .unwrap();
}

// [D] (the same, for an attempt a restarted `serve` took back: it has no lease, and its `job-exec` holds the layer's lock) A
// layer stays open while any process holds its lock, and closes at the settle after the last holder let it go.
#[test]
fn a_layer_held_by_its_job_stays_open_and_closes_at_the_settle_after_the_job_ends() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, _) = layered(b, root.path());
        let (taken_back, _) = at_stage(b, &mut p, &[("a.rs", "2")], "compile");
        let id = taken_back.id.clone();
        let job = tempfile::tempdir().unwrap();
        super::write_hold(b, job.path(), std::slice::from_ref(&taken_back)).unwrap();
        let job_exec = super::hold_for_job(b, job.path()).unwrap();
        // the `serve` that lent it restarted: the lease is gone, the job runs on
        drop(taken_back);
        assert!(p.settle_layers(b).is_empty());
        assert_eq!(
            layers_of(b, root.path(), &id),
            [("l1".to_string(), true)],
            "the running job's layer stays open"
        );
        drop(job_exec);
        assert!(p.settle_layers(b).is_empty(), "nothing good to merge");
        assert_eq!(
            phase_of(b, root.path(), &id),
            Phase::Free,
            "the job ended: its layer closed and was dropped"
        );
    })
    .unwrap();
}

// [D] (the type rule of the layer's owner) A layer's lock is held before its layer is on record: a settle that runs while a
// job opens a layer never reads it as gone, so the layer of a job that has just started stays open.
#[test]
fn a_layer_just_opened_is_held_before_it_is_on_record() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, _) = layered(b, root.path());
        let (l, _) = at_stage(b, &mut p, &[("a.rs", "2")], "compile");
        let id = l.id.clone();
        let rec = Register::open(b, root.path()).unwrap().folder(&id).unwrap();
        assert_eq!(
            layer::live_layers(b, root.path(), &id, &rec),
            ["l1".to_string()],
            "the lease holds the lock of the layer on record"
        );
        assert!(p.settle_layers(b).is_empty());
        assert_eq!(layers_of(b, root.path(), &id), [("l1".to_string(), true)]);
        drop(l);
    })
    .unwrap();
}

// [D] tmpfs (the symlink merge fault, option 1, the user 2026-12-22): a job's output link merges as a link: the link is
// made again in the folder with the same text, so the next job that borrows the folder sees `libfoo.so -> libfoo.so.1`;
// a second merge replaces it, and the old link is set aside as a link
#[test]
fn an_output_link_merges_as_a_link_and_the_next_one_replaces_it() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let t = d.path();
        eitri::fs::create_dir_all(b, t.join("lower")).unwrap();
        put(b, &t.join("upper"), "libfoo.so.1", "elf");
        put(b, &t.join("upper"), "lib/x", "x");
        eitri::fs::symlink(b, "libfoo.so.1", t.join("upper/libfoo.so")).unwrap();
        eitri::fs::symlink(b, "../libfoo.so.1", t.join("upper/lib/up")).unwrap();
        let mut old = layer::SetAside::in_folder(b, t.join("old"));
        let mut calls = layer::MergeCalls::default();
        layer::merge_into(
            b,
            &t.join("lower"),
            &t.join("upper"),
            &mut old,
            &mut calls,
            &|| false,
        )
        .unwrap();
        let lower = t.join("lower");
        assert_eq!(
            eitri::fs::read_link(b, lower.join("libfoo.so")).unwrap(),
            Path::new("libfoo.so.1")
        );
        assert_eq!(
            eitri::fs::read_link(b, lower.join("lib/up")).unwrap(),
            Path::new("../libfoo.so.1")
        );
        assert_eq!(
            text(b, &lower.join("libfoo.so.1")),
            "elf",
            "the next job reads the file the link names"
        );
        // the next job's output points the link elsewhere: the old link is set aside, never followed
        eitri::fs::create_dir_all(b, t.join("upper2")).unwrap();
        eitri::fs::symlink(b, "libfoo.so.2", t.join("upper2/libfoo.so")).unwrap();
        let mut old2 = layer::SetAside::in_folder(b, t.join("old2"));
        layer::merge_into(b, &lower, &t.join("upper2"), &mut old2, &mut calls, &|| {
            false
        })
        .unwrap();
        assert_eq!(
            eitri::fs::read_link(b, lower.join("libfoo.so")).unwrap(),
            Path::new("libfoo.so.2")
        );
        assert!(
            !eitri::fs::present(b, t.join("upper2/libfoo.so")),
            "the link left the layer"
        );
    })
    .unwrap();
}

// [D] tmpfs (the symlink merge fault, option 1): a link that does not resolve inside the folder is refused with its
// reason, and its target is never followed: an absolute one (`/etc/passwd`) and a relative one that climbs out
// (`../../x`); the merge fails, so the output stays the job's own
#[test]
fn a_link_out_of_the_folder_is_refused_with_its_reason() {
    saman::entry(|b| {
        for (target, why) in [
            ("/etc/passwd", layer::LinkOut::Absolute),
            ("../../x", layer::LinkOut::Climbs),
        ] {
            let d = tempfile::tempdir().unwrap();
            let t = d.path();
            // the folder has `lib` already, so the merge walks into it and meets the link
            eitri::fs::create_dir_all(b, t.join("lower/lib")).unwrap();
            put(b, &t.join("upper"), "lib/keep", "k");
            eitri::fs::symlink(b, target, t.join("upper/lib/bad")).unwrap();
            let mut old = layer::SetAside::in_folder(b, t.join("old"));
            let mut calls = layer::MergeCalls::default();
            let e = layer::merge_into(
                b,
                &t.join("lower"),
                &t.join("upper"),
                &mut old,
                &mut calls,
                &|| false,
            )
            .expect_err(target);
            let refused = e
                .get_ref()
                .and_then(|i| i.downcast_ref::<layer::LinkRefused>())
                .unwrap_or_else(|| panic!("{target}: not a typed refusal: {e}"));
            assert_eq!(refused.why, why, "{target}");
            assert!(
                !eitri::fs::present(b, t.join("lower/lib/bad")),
                "{target}: never placed"
            );
        }
    })
    .unwrap();
}

// [D] tmpfs (the symlink merge, option 1; the manager's bound on the links' check, 2026-12-22): a merge of 1,059 entries
// in new directories, 59 of them links, checks the links with one `readdir` of each directory of the layer, no `stat`
// beyond the merge's own, no sync, and one `readlink` of each link for the check and one for its move
#[test]
fn the_links_check_of_a_merge_reads_each_directory_once_and_each_link_twice() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let t = d.path();
        eitri::fs::create_dir_all(b, t.join("lower")).unwrap();
        let upper = t.join("upper");
        // 50 new directories of 20 files each, and 59 links (one in each directory, 9 at the top): 1,059 entries
        for i in 0..50 {
            for f in 0..20 {
                put(b, &upper, &format!("d{i}/f{f}"), "x");
            }
            eitri::fs::symlink(b, "f0", upper.join(format!("d{i}/l"))).unwrap();
        }
        for k in 0..9 {
            eitri::fs::symlink(b, format!("d{k}/f1"), upper.join(format!("top{k}"))).unwrap();
        }
        let mut old = layer::SetAside::in_folder(b, t.join("old"));
        let mut calls = layer::MergeCalls::default();
        layer::merge_into(b, &t.join("lower"), &upper, &mut old, &mut calls, &|| false).unwrap();
        // the check: the top and its 50 directories; the merge: the top only (each directory moves whole)
        assert_eq!(calls.readdir.n, 51 + 1, "{}", calls.words());
        // the 9 links at the top are moved, so read again; the links inside the directories move with them
        assert_eq!(calls.readlink.n, 59 + 9, "{}", calls.words());
        assert_eq!(calls.sync.n, 0);
        assert_eq!(
            eitri::fs::read_link(b, t.join("lower/d3/l")).unwrap(),
            Path::new("f0")
        );
        assert_eq!(
            eitri::fs::read_link(b, t.join("lower/top3")).unwrap(),
            Path::new("d3/f1")
        );
        assert_eq!(text(b, &t.join("lower/d3/f1")), "x");
    })
    .unwrap();
}
