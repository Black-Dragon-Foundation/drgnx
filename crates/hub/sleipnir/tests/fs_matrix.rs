//! The pool's file-system rules on one mounted file system of each type (ext4, xfs, btrfs), by what the file system
//! does, never by its name: a clone where it clones, a layer over an idle folder where it only overlays.
//!
//! The mounts come from `tooling/fs-matrix-setup.sh`; a job that asks for the runner's `fs-matrix` feature gets their
//! folder in `DRGNX_TEST_FS_MATRIX` (the runner's own word, `fs-matrix = "PATH"` in its `runner.conf`). A test that does
//! not find its mount fails and names it: this file is run by the stage that asks for the feature, never skipped.
#![cfg(target_os = "linux")]

use forseti::outputs::{Point, Reuse};
use forseti::{JobTrust, OutputDecl, Role, TrimDecl};
use sleipnir::sync::outputs::{End, Pick, Pool, PoolSlot};
use sleipnir::sync::share;
use std::path::{Path, PathBuf};

/// The folder of file system KIND, or a failure that names what is missing.
fn mount(b: &saman::Blocking, kind: &str) -> PathBuf {
    let base = stig::var("DRGNX_TEST_FS_MATRIX").unwrap_or_else(|| {
        panic!("DRGNX_TEST_FS_MATRIX is not set: run this with the runner's `fs-matrix` feature (tooling/fs-matrix-setup.sh)")
    });
    let dir = Path::new(&base).join(kind);
    assert!(
        eitri::fs::present(b, &dir),
        "the {kind} mount {} is missing: tooling/fs-matrix-setup.sh makes it",
        dir.display()
    );
    dir
}

fn slot() -> PoolSlot {
    PoolSlot {
        project: "p".into(),
        trust: JobTrust::Private,
        role: Role::Author,
        toolchain: "tc1".into(),
        output: "target".into(),
        lock: None,
    }
}

fn target() -> OutputDecl {
    OutputDecl {
        name: "target".into(),
        path: "target".into(),
        point: Point::Env("OUT_DIR".into()),
        mtime: false,
        reuse: Reuse::Always,
        trim: TrimDecl::default(),
    }
}

fn put(b: &saman::Blocking, dir: &Path, rel: &str, body: &str) {
    let p = dir.join(rel);
    eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
    eitri::replace_file(b, &p, AsRef::<[u8]>::as_ref(&body)).unwrap();
}

/// The whole of a new folder's life on file system KIND: a build folder released at tree X, then a second stage (the same
/// share) starts a folder: a clone where the file system clones, else a layer over the build folder, which a merge
/// then folds back in.
fn life(kind: &str, reflinks: bool) {
    saman::entry(|b| {
        let root = tempfile::Builder::new()
            .prefix("matrix-")
            .tempdir_in(mount(b, kind))
            .unwrap();
        let facts = share::probe(b, root.path());
        assert_eq!(facts.reflink, reflinks, "{kind}: clone, as probed");
        assert!(
            facts.overlay,
            "{kind}: an overlay mounts in a user namespace"
        );
        let mut pool = Pool::open(b, root.path(), 6).unwrap();
        let tree = vec![("a.rs".to_string(), "blob-1".to_string())];
        let src = tempfile::tempdir().unwrap();
        put(b, src.path(), "a.rs", "1");
        let borrow = |pool: &mut Pool, stage: &str| {
            pool.borrow_all(
                b,
                &[(slot(), target())],
                src.path(),
                ("w", stage, "objects"),
                &tree,
            )
            .unwrap()
            .remove(0)
        };
        let build = borrow(&mut pool, "compile");
        put(b, &build.path, "built", "object file");
        let n = build.n;
        pool.release(b, build, "w", &tree).unwrap();
        let second = borrow(&mut pool, "suite");
        assert_eq!(second.pick, Pick::New);
        if reflinks {
            assert!(second.layer.is_none(), "{kind}: a clone, no layer");
            assert_eq!(second.seeded_from.as_deref(), Some(&*format!("o{n}")));
            pool.release(b, second, "w", &tree).unwrap();
            return;
        }
        let layer = second
            .layer
            .clone()
            .unwrap_or_else(|| panic!("{kind}: no clone, so a layer over the build folder"));
        assert_eq!(second.n, n, "{kind}: the layer is over the build folder");
        put(b, &layer.upper, "test-bin", "test binary");
        let end = pool.release_layer(b, second, &tree, (true, None)).unwrap();
        assert_eq!(end, End::Closed { good: true }, "{kind}");
        // the settle after the result merges it (P6 step A)
        assert_eq!(pool.settle_layers(b).len(), 1, "{kind}: one merge");
        let again = borrow(&mut pool, "compile");
        assert_eq!(again.n, n);
        assert!(
            eitri::fs::present(b, again.path.join("test-bin")),
            "{kind}: the merged file is in the folder"
        );
        pool.release(b, again, "w", &tree).unwrap();
    })
    .unwrap();
}

#[test]
fn ext4_overlays_and_does_not_clone() {
    life("ext4", false);
}

#[test]
fn xfs_clones() {
    life("xfs", true);
}

#[test]
fn btrfs_clones() {
    life("btrfs", true);
}
