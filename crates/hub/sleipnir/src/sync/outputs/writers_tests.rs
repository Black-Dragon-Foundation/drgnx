//! Who may change a pool folder, and when (docs/specs/drgnx/2026-12-19-pool-folder-writers.md): a folder a layer or a copy
//! reads is never trimmed or pruned, a working set is never trimmed at release, and a trim, a prune or a merge that lost
//! part of a folder marks it cold: never left half and warm.

use super::tests::{decl, key, pool, pruning, source, write};
use super::{Lease, Pool, Role, TrimDecl, TrimPass, flock, read_meta};
use crate::sync::register::epoch_s;
use rustix::fs::FlockOperation;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

/// A trim rule with a drop order and no prune rule.
fn dropping() -> TrimDecl {
    TrimDecl {
        drop_order: vec!["release".into(), "debug".into()],
        ..TrimDecl::default()
    }
}

/// A trim rule with a drop order and a prune rule: the folder is a working set.
fn working_set() -> TrimDecl {
    TrimDecl {
        drop_order: vec!["release".into(), "debug".into()],
        ..pruning()
    }
}

/// The folder of a job under RULE that built two big files, and its tree: borrowed from a pool with a cap of 100 KB.
fn built(
    b: &saman::Blocking,
    p: &mut Pool,
    rule: TrimDecl,
) -> (Lease, Vec<(String, String)>, tempfile::TempDir) {
    let (src, tree) = source(b, &[("a.rs", "1")]);
    let l = p
        .borrow_all(
            b,
            &[(key(Role::Author, None), decl("target", true, rule))],
            src.path(),
            ("w1", "compile", "objects"),
            &tree,
        )
        .unwrap()
        .remove(0);
    let big = "x".repeat(64 * 1024);
    write(b, &l.path, "release/a", &big);
    write(b, &l.path, "debug/deps/libold-aaaaaaaaaaaaaaaa.rlib", &big);
    (l, tree, src)
}

/// A shared `seed` lock on the folder DIR: a layer or a copy reads it.
fn reader(b: &saman::Blocking, dir: &Path) -> std::fs::File {
    let f = eitri::open_lock(b, &dir.join("seed"), 0o600).unwrap();
    flock(&f, FlockOperation::LockShared).unwrap();
    f
}

/// Makes the folder PATH one that no removal can empty: its file is in a folder that has no write bit.
fn stuck(b: &saman::Blocking, path: &Path) {
    write(b, path, "stuck/f", "x");
    eitri::fs::set_permissions(
        b,
        &path.join("stuck"),
        std::fs::Permissions::from_mode(0o500),
    )
    .unwrap();
}

fn unstick(b: &saman::Blocking, path: &Path) {
    eitri::fs::set_permissions(
        b,
        &path.join("stuck"),
        std::fs::Permissions::from_mode(0o700),
    )
    .unwrap();
}

// [D] A folder that a stage needs whole (its output has a prune rule: it holds exactly what the next job reads) is never
// trimmed at release, over the cap or not: the guard drops whole idle folders instead, and the shortfall says so.
#[test]
fn a_working_set_folder_is_never_trimmed_at_release() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let mut p = Pool::open(b, root.path(), 1, 100 * 1024).unwrap();
        let (l, tree, _src) = built(b, &mut p, working_set());
        let path = l.path.clone();
        p.release_with(b, l, "w1", &tree, None).unwrap();
        assert!(
            eitri::fs::present(b, path.join("release/a")),
            "no drop order runs over a working set"
        );
        assert!(eitri::fs::present(
            b,
            path.join("debug/deps/libold-aaaaaaaaaaaaaaaa.rlib")
        ));
    })
    .unwrap();
}

// [D] A folder that a layer or a copy reads (it holds `seed` shared) is never trimmed at release.
#[test]
fn a_folder_that_a_layer_reads_is_not_trimmed_at_release() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let mut p = Pool::open(b, root.path(), 1, 100 * 1024).unwrap();
        let (l, tree, _src) = built(b, &mut p, dropping());
        let (path, dir) = (l.path.clone(), l.dir.clone());
        let _reads = reader(b, &dir);
        p.release_with(b, l, "w1", &tree, None).unwrap();
        assert!(
            eitri::fs::present(b, path.join("release/a")),
            "a reader holds the folder as it is"
        );
    })
    .unwrap();
}

// [D] The same for a prune: it removes nothing while a layer or a copy reads the folder, and the list stays.
#[test]
fn a_folder_that_a_layer_reads_is_not_pruned() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let mut p = pool(b, root.path(), 1);
        let (l, _tree, _src) = built(b, &mut p, working_set());
        write(b, &l.path, "used-units", "-bbbbbbbbbbbbbbbb\n");
        let _reads = reader(b, &l.dir);
        assert_eq!(p.prune_unused(b, &l).unwrap(), 0);
        assert!(eitri::fs::present(
            b,
            l.path.join("debug/deps/libold-aaaaaaaaaaaaaaaa.rlib")
        ));
        assert!(
            eitri::fs::present(b, l.path.join("used-units")),
            "the list stays for the pass that can"
        );
    })
    .unwrap();
}

// [D] A trim that cannot remove an entry ends with the folder marked cold (no manifest): never left half and warm.
#[test]
fn a_trim_that_fails_half_way_marks_the_folder_cold() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let mut p = pool(b, root.path(), 1);
        let (l, tree, _src) = built(b, &mut p, dropping());
        let (n, path, dir) = (l.n, l.path.clone(), l.dir.clone());
        stuck(b, &path.join("debug"));
        p.release(b, l, "w1", &tree).unwrap();
        assert!(
            read_meta(b, &dir).manifest.is_some(),
            "a clean release records its source"
        );
        let t = dropping();
        let how = TrimPass {
            b,
            rule: &t,
            cap: 0,
            now: epoch_s(),
        };
        let r = p.trim(b, &key(Role::Author, None), n, &how);
        unstick(b, &path.join("debug"));
        assert!(r.is_err(), "the removal failed");
        assert!(
            read_meta(b, &dir).manifest.is_none(),
            "the folder is cold now"
        );
    })
    .unwrap();
}

// [D] A prune that cannot remove a unit marks the folder cold, and the job's release does not make it warm again.
#[test]
fn a_prune_that_fails_half_way_marks_the_folder_cold_for_good() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let mut p = pool(b, root.path(), 1);
        let (l, tree, _src) = built(b, &mut p, working_set());
        // an unused unit that cannot be removed
        write(b, &l.path, "debug/deps/old-aaaaaaaaaaaaaaaa/f", "x");
        eitri::fs::set_permissions(
            b,
            &l.path.join("debug/deps/old-aaaaaaaaaaaaaaaa"),
            std::fs::Permissions::from_mode(0o500),
        )
        .unwrap();
        write(b, &l.path, "used-units", "-bbbbbbbbbbbbbbbb\n");
        let (path, dir) = (l.path.clone(), l.dir.clone());
        let r = p.prune_unused(b, &l);
        p.release(b, l, "w1", &tree).unwrap();
        eitri::fs::set_permissions(
            b,
            &path.join("debug/deps/old-aaaaaaaaaaaaaaaa"),
            std::fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        assert!(r.is_err(), "the removal failed");
        assert!(
            read_meta(b, &dir).manifest.is_none(),
            "cold: the release did not record the source"
        );
    })
    .unwrap();
}

// [D] A job that removed a whole folder of the prune rule in its layer (`debug/deps`) leaves a merge that is cold: the
// folder is no warm build of its tree.
#[test]
fn a_merge_that_removed_a_prune_folder_is_cold() {
    use rustix::fs::{CWD, FileType, Mode, makedev, mknodat};
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let mut p = pool(b, root.path(), 4);
        p.plain_seed = true;
        let (l, tree, _src) = built(b, &mut p, working_set());
        let dir = l.dir.clone();
        p.release(b, l, "w", &tree).unwrap();
        p.way = Some(forseti::share::Method::Overlay);
        let (src, tree2) = source(b, &[("a.rs", "1")]);
        let l = p
            .borrow_all(
                b,
                &[(key(Role::Author, None), decl("target", true, working_set()))],
                src.path(),
                ("w", "suite", "objects"),
                &tree2,
            )
            .unwrap()
            .remove(0);
        let up = l.layer.clone().expect("a layer").upper;
        eitri::fs::create_dir_all(b, &up.join("debug")).unwrap();
        mknodat(
            CWD,
            up.join("debug/deps"),
            FileType::CharacterDevice,
            Mode::empty(),
            makedev(0, 0),
        )
        .unwrap();
        p.release(b, l, "w", &tree2).unwrap();
        assert!(
            !eitri::fs::present(b, dir.join("data/debug/deps")),
            "the merge applied the whiteout"
        );
        assert!(read_meta(b, &dir).manifest.is_none(), "cold");
    })
    .unwrap();
}
