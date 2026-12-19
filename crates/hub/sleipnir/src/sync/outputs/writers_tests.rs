//! Who may change a pool folder, and when (docs/specs/drgnx/2026-12-19-pool-folder-writers.md): a folder a layer or a copy
//! reads is never trimmed or pruned, a working set is never trimmed at release, and a trim, a prune or a merge that lost
//! part of a folder marks it cold: never left half and warm.

use super::tests::{decl, key, pool, pruning, source, write};
use super::{Lease, Pool, Role, TrimDecl, TrimPass, flock, read_meta};
use crate::sync::register::epoch_s;
use rustix::fs::FlockOperation;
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

/// Makes `PATH/LINK/NAME` an entry that no removal can take: a link is on its way, and `remove_beneath` follows none (its
/// error is not "not found").
fn behind_a_link(b: &saman::Blocking, path: &Path, link: &str, name: &str) {
    write(b, path, &format!("elsewhere/{name}/f"), "x");
    let dir = eitri::fs::open(b, path).unwrap();
    let to = path.join("elsewhere");
    eitri::symlink_beneath(
        b,
        std::os::fd::AsFd::as_fd(&dir),
        Path::new(link),
        to.as_os_str().as_encoded_bytes(),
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
        behind_a_link(b, &path, "linked", "x");
        p.release(b, l, "w1", &tree).unwrap();
        assert!(
            read_meta(b, &dir).manifest.is_some(),
            "a clean release records its source"
        );
        let t = TrimDecl {
            drop_order: vec!["release".into(), "linked/x".into()],
            ..TrimDecl::default()
        };
        let how = TrimPass {
            b,
            rule: &t,
            cap: 0,
            now: epoch_s(),
        };
        let r = p.trim(b, &key(Role::Author, None), n, &how);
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
        // an unused unit that cannot be removed: `debug/.fingerprint` is a link
        behind_a_link(b, &l.path, "debug/.fingerprint", "old-aaaaaaaaaaaaaaaa");
        write(b, &l.path, "used-units", "-bbbbbbbbbbbbbbbb\n");
        let dir = l.dir.clone();
        let r = p.prune_unused(b, &l);
        p.release(b, l, "w1", &tree).unwrap();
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
        // the job replaced the folder by a file (the merge replaces a folder by a file as it does by a whiteout)
        write(b, &up, "debug/deps", "x");
        p.release(b, l, "w", &tree2).unwrap();
        assert!(
            !eitri::fs::metadata(b, dir.join("data/debug/deps"))
                .unwrap()
                .is_dir(),
            "the merge applied it"
        );
        assert!(read_meta(b, &dir).manifest.is_none(), "cold");
    })
    .unwrap();
}
