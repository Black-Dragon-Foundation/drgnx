//! The pool's file-system rules on one mounted file system of each type (ext4, xfs, btrfs), by what the file system
//! does, never by its name: the probe's clone and overlay facts, and a layer over an idle folder wherever an overlay mounts.
//!
//! The mounts come from `test/runners/fs-matrix-setup.sh`; a job that asks for the runner's `fs-matrix` feature gets their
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
        panic!("DRGNX_TEST_FS_MATRIX is not set: run this with the runner's `fs-matrix` feature (test/runners/fs-matrix-setup.sh)")
    });
    let dir = Path::new(&base).join(kind);
    assert!(
        eitri::fs::present(b, &dir),
        "the {kind} mount {} is missing: test/runners/fs-matrix-setup.sh makes it",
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

/// The whole of a new folder's life on file system KIND (whose clone the probe must report as REFLINKS): a build folder
/// released at tree X, then a second stage (the same share) runs as a layer over the build folder, a clone or not (an
/// overlay goes first: docs/develop/sleipnir.md, "A folder as a lower layer"); the settle after the result merges the
/// layer and walks the folder, and the next build takes the folder again with the layer's file in it.
fn life(kind: &str, reflinks: bool) {
    saman::entry(|b| {
        let root = tempfile::Builder::new()
            .prefix("matrix-")
            .tempdir_in(mount(b, kind))
            .unwrap();
        let facts = share::probe(b, root.path()).facts;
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
        let layer = second.layer.clone().unwrap_or_else(|| {
            panic!("{kind}: an overlay mounts, so a layer over the build folder")
        });
        assert_eq!(second.n, n, "{kind}: the layer is over the build folder");
        put(b, &layer.upper, "test-bin", "test binary");
        let end = pool.release_layer(b, second, &tree, (true, None)).unwrap();
        assert_eq!(end, End::Closed { good: true }, "{kind}");
        // the settle after the result merges it (P6 step A)
        assert_eq!(pool.settle_layers(b).len(), 1, "{kind}: one merge");
        // the merged folder owes its walk (the modes the job's tool gave its files) before a job takes it
        pool.settle_writable(b);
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

/// The probe of P6's stacked view (docs/specs/drgnx/2026-12-20-p6-early-layer-design.md, section 3 B, in the org
/// folder) on file system KIND, the kernel's half: in one rootless user and mount namespace, a read-only overlay of two
/// lowers (a build's closed layer over the folder's `data`) mounts, and an overlay with an upper of its own mounts over
/// it, as podman's `:O` volume would. The view shows the layer's file over the folder's, the folder's other files, and
/// takes a write in its own upper. The probe fails and names the kernel's answer when a mount is refused.
fn stack(kind: &str) {
    saman::entry(|b| {
        let d = tempfile::Builder::new()
            .prefix("stack-")
            .tempdir_in(mount(b, kind))
            .unwrap();
        let t = d.path();
        for n in ["data", "built-upper", "view-lower", "up", "work", "view"] {
            eitri::fs::create_dir_all(b, t.join(n)).unwrap();
        }
        put(b, &t.join("data"), "built", "x");
        put(b, &t.join("data"), "old", "o");
        put(b, &t.join("built-upper"), "built", "y");
        let script = "set -e; \
             mount -t overlay overlay -o \"lowerdir=$1/built-upper:$1/data,userxattr\" \"$1/view-lower\"; \
             mount -t overlay overlay -o \"lowerdir=$1/view-lower,upperdir=$1/up,workdir=$1/work,userxattr\" \"$1/view\"; \
             cat \"$1/view/built\" \"$1/view/old\"; echo w > \"$1/view/w\"";
        let out = sleipnir::tool::limited(
            b,
            Path::new("unshare"),
            &["-Urm", "sh", "-c", script, "sh", t.to_str().unwrap()],
            &[],
            std::time::Duration::from_secs(60),
        )
        .expect("unshare runs: the probe needs a user namespace");
        // the kernel makes `work/work` with mode 0: opened, so that the folder can be removed
        {
            use std::os::unix::fs::PermissionsExt;
            let w = t.join("work/work");
            if eitri::fs::present(b, &w) {
                eitri::fs::set_permissions(b, &w, std::fs::Permissions::from_mode(0o700)).unwrap();
            }
        }
        assert!(
            out.status.success(),
            "{kind}: the stacked view does not mount: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "yo",
            "{kind}: the layer's file over the folder's, and the folder's other file"
        );
        assert!(
            eitri::fs::present(b, t.join("up/w")),
            "{kind}: the view's write is in its own upper"
        );
        assert_eq!(
            eitri::read_string(b, &t.join("data/built"), eitri::SMALL_FILE).unwrap(),
            "x",
            "{kind}: the folder is as it was"
        );
    })
    .unwrap();
}

#[test]
fn a_stacked_view_mounts_on_ext4() {
    stack("ext4");
}

#[test]
fn a_stacked_view_mounts_on_xfs() {
    stack("xfs");
}

#[test]
fn a_stacked_view_mounts_on_btrfs() {
    stack("btrfs");
}
