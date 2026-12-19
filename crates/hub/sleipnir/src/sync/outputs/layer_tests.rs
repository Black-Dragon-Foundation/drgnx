//! A job's layer over an idle pool folder ([`super::layer`]): the folder stays as it is until the merge, the merge is the
//! job's view and replaces the folder's record of its source as one unit, and a layer is dropped, with its reason, when
//! another layer reads the folder or the job did not end well. A merge that did not end trashes the folder.

use super::layer::{self, End, Why};
use super::tests::{done, key, pool, source, staged, target};
use super::{Lease, Pool, Role};
use crate::sync::register::Register;
use forseti::share::Method;
use std::path::Path;

/// A pool whose build folder (stage `compile`, share `objects`) and lint folder are released at tree X, then set to start
/// every new folder as a layer over an idle one.
fn layered(b: &saman::Blocking, root: &Path) -> (Pool, u32) {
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

fn put(b: &saman::Blocking, dir: &Path, rel: &str, body: &str) {
    let p = dir.join(rel);
    eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
    eitri::replace_file(b, &p, AsRef::<[u8]>::as_ref(&body)).unwrap();
}

fn text(b: &saman::Blocking, p: &Path) -> String {
    eitri::read_string(b, p, eitri::SMALL_FILE).unwrap()
}

fn folder_of(p: &Pool, l: &Lease) -> std::path::PathBuf {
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
        let end = p
            .release_layer(b, l, ("w", &tree_y), (true, Some(1.0)))
            .unwrap();
        assert!(
            matches!(end, End::Merged { entries } if entries == 2),
            "{end:?}"
        );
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

fn phase_of(b: &saman::Blocking, root: &Path, id: &str) -> forseti::disk::folder::Phase {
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

// [D] A merged layer brings the files with the modes the job's tool gave them (a copied read-only input is 0444): the folder
// owes the walk after the merge, is settling until it ends, and its files are writable after it. A dropped layer owes none.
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
        eitri::fs::set_permissions(
            b,
            up.upper.join("vendor/f.c"),
            std::fs::Permissions::from_mode(0o444),
        )
        .unwrap();
        let (id, f) = (l.id.clone(), folder_of(&p, &l));
        let end = p.release_layer(b, l, ("w", &ty), (true, None)).unwrap();
        assert!(matches!(end, End::Merged { .. }), "{end:?}");
        p.owe_writable_after(b, &id, &end).unwrap();
        assert_eq!(phase_of(b, root.path(), &id), Phase::Settling);
        assert_eq!(mode_of(b, &f.join("data/vendor/f.c")), 0o444);
        p.settle_writable(b);
        assert_eq!(phase_of(b, root.path(), &id), Phase::Free);
        assert_eq!(mode_of(b, &f.join("data/vendor/f.c")) & 0o200, 0o200);
        // a layer that is dropped changed nothing: no walk is owed
        let (l, ty) = at(b, &mut p, &[("a.rs", "2")]);
        let id = l.id.clone();
        let end = p.release_layer(b, l, ("w", &ty), (false, None)).unwrap();
        assert!(matches!(end, End::Discarded { .. }), "{end:?}");
        p.owe_writable_after(b, &id, &end).unwrap();
        assert_eq!(phase_of(b, root.path(), &id), Phase::Free);
    })
    .unwrap();
}

/// A borrow of STAGE (share `objects`) at the tree of FILES.
fn at_stage(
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

// [D] Two layers read one folder: the first to end is dropped (the other still reads the folder), the last is merged.
#[test]
fn a_layer_is_dropped_while_another_layer_reads_the_folder() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, _) = layered(b, root.path());
        let (first, ty) = at(b, &mut p, &[("a.rs", "2")]);
        let (second, _) = at(b, &mut p, &[("a.rs", "2")]);
        assert_eq!(first.n, second.n, "both read the one idle folder");
        put(b, &first.layer.clone().unwrap().upper, "one", "1");
        put(b, &second.layer.clone().unwrap().upper, "two", "2");
        let f = folder_of(&p, &first);
        let end = p.release_layer(b, first, ("w", &ty), (true, None)).unwrap();
        assert_eq!(
            end,
            End::Discarded {
                why: Why::ReadByOthers
            }
        );
        assert!(
            !eitri::fs::present(b, f.join("data/one")),
            "a dropped layer adds nothing"
        );
        let end = p
            .release_layer(b, second, ("w", &ty), (true, None))
            .unwrap();
        assert!(matches!(end, End::Merged { .. }), "{end:?}");
        assert!(eitri::fs::present(b, f.join("data/two")));
        assert!(!eitri::fs::present(b, f.join("data/one")));
    })
    .unwrap();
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
        let end = p.release_layer(b, l, ("w", &ty), (false, None)).unwrap();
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
        let end = p.release_layer(b, l, ("w", &ty), (true, None)).unwrap();
        assert_eq!(
            end,
            End::Discarded {
                why: Why::MergeFailed
            }
        );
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
        crate::sync::share::open_work(b, &t.join("work/work"));
        let moved = layer::merge_into(b, &t.join("lower"), &t.join("upper")).unwrap();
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
        let end = p.release_layer(b, l, ("w", &tree_y), (true, None)).unwrap();
        assert!(matches!(end, End::Merged { .. }), "{end:?}");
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
// `Changing(Merge)`, no job takes it, and the runner's start trashes it whole. No file in the folder says it.
#[test]
fn a_folder_whose_merge_did_not_end_is_never_lent_and_is_trashed_at_start() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, build) = layered(b, root.path());
        let dir = p
            .partition(&key(Role::Author, None))
            .join(format!("o{build}"));
        let id = p.id_of(&dir);
        let mut reg = Register::open(b, root.path()).unwrap();
        reg.folder_event(b, &id, None, |_| forseti::disk::folder::Event::MergeBegin)
            .unwrap();
        let (l, _) = at(b, &mut p, &[("a.rs", "2")]);
        assert_ne!(l.n, build, "the folder that is being merged is not lent");
        drop(l);
        let mut reg = Register::open(b, root.path()).unwrap();
        assert!(crate::sync::guard::restart(b, &mut reg) >= 1);
        assert!(
            !eitri::fs::present(b, &dir),
            "the folder of a merge that did not end is trashed whole"
        );
        assert!(
            !eitri::fs::present(b, dir.join("merging")),
            "no mark file is kept"
        );
    })
    .unwrap();
}
