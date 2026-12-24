//! The file-system matrix and the layered output mounts.

use super::*;

/// [D] pure: the file-system matrix is the runner's own word (its config line), never a per-project opt-in: a job that
/// asks gets the folder read-write at `/fs-matrix` and the variable that names it; a runner with no such line refuses it.
#[test]
fn the_fs_matrix_is_mounted_where_the_runner_names_it_and_refused_where_it_does_not() {
    let mut r = req(&["ls"]);
    r.features = vec![Feature::FsMatrix];
    let mut ra = RunnerArgs::local(TAG);
    assert!(argv(&r, &caps(), &ra).is_err(), "no matrix here");
    ra.fs_matrix = Some("/m/fs-matrix/mnt".into());
    let a = strs(argv(&r, &caps(), &ra).unwrap());
    assert!(
        a.windows(2)
            .any(|w| w == ["-v", "/m/fs-matrix/mnt:/fs-matrix:rw,z"]),
        "{a:?}"
    );
    assert!(
        a.windows(2)
            .any(|w| w == ["-e", "DRGNX_TEST_FS_MATRIX=/fs-matrix"]),
        "{a:?}"
    );
}

/// [D] pure (the install gate, 2026-12-20): the runner's installed bundle is its own, never a per-project opt-in: a job
/// that asks gets the folder its `serve` runs from read-only at `/installed-bundle` and the variable that names it; a
/// runner that runs from no bundle folder refuses it.
#[test]
fn the_installed_bundle_is_mounted_read_only_where_the_runner_runs_from_one() {
    let mut r = req(&["ls"]);
    r.features = vec![Feature::InstalledBundle];
    let mut ra = RunnerArgs::local(TAG);
    assert!(argv(&r, &caps(), &ra).is_err(), "no bundle folder here");
    ra.installed_bundle = Some("/r/bin/0123456789abcdef".into());
    let a = strs(argv(&r, &caps(), &ra).unwrap());
    assert!(
        a.windows(2)
            .any(|w| w == ["-v", "/r/bin/0123456789abcdef:/installed-bundle:ro,z"]),
        "{a:?}"
    );
    assert!(
        a.windows(2)
            .any(|w| w == ["-e", "DRGNX_TEST_INSTALLED_BUNDLE=/installed-bundle"]),
        "{a:?}"
    );
    assert_eq!(
        crate::serve::installed_bundle(
            std::path::Path::new("/r"),
            std::path::Path::new("/r/bin/0123456789abcdef/sleipnir")
        ),
        Some("/r/bin/0123456789abcdef".into())
    );
    assert_eq!(
        crate::serve::installed_bundle(
            std::path::Path::new("/r"),
            std::path::Path::new("/usr/bin/sleipnir")
        ),
        None
    );
}

/// [D] pure: the line reads only as `fs-matrix = "/abs/path"` under `[features]`; a path a mount option cannot carry
/// is none.
#[test]
fn the_fs_matrix_line_reads_one_absolute_plain_path() {
    let conf = |l: &str| format!("[disk]\nquota_gb = 5\n[features]\n{l}\n");
    assert_eq!(
        fs_matrix(&conf("fs-matrix = \"/srv/m/mnt\"")),
        Some(PathBuf::from("/srv/m/mnt"))
    );
    for bad in [
        "fs-matrix = \"rel/mnt\"",
        "fs-matrix = \"/a,b\"",
        "fs-matrix = \"/a/../b\"",
        "fs-matrix = \"/a b\"",
    ] {
        assert_eq!(fs_matrix(&conf(bad)), None, "{bad}");
    }
    assert_eq!(
        fs_matrix("[disk]\nfs-matrix = \"/x\"\n"),
        None,
        "only under [features]"
    );
}

/// The layer of a pool folder, as the runner gives it.
fn pool_layer() -> Overlay {
    Overlay {
        upper: "/r/pool/p/o1/layers/l1/upper".into(),
        work: "/r/pool/p/o1/layers/l1/work".into(),
    }
}

/// [D] pure: an output folder under a layer is the runner's own mount (the folder the lower layer, the layer's own
/// folders the upper and work), bound in at its mount point; one with no layer stays `rw,Z`.
#[test]
fn an_output_under_a_layer_mounts_as_the_runners_own_overlay() {
    let l = pool_layer();
    let r = with_runner(|m| {
        m.outputs = vec![
            OutputMount {
                layer: Some(l.clone()),
                host: "/r/pool/p/o1/data".into(),
                inside: "/outputs/target".into(),
            },
            OutputMount {
                layer: None,
                host: "/r/jobs/j/outputs/deps".into(),
                inside: "/outputs/deps".into(),
            },
        ]
    });
    let a = on_runner(&r, &rcaps()).unwrap();
    assert!(
        a.iter()
            .any(|s| s == "/r/pool/p/o1/layers/l1/work.mnt:/outputs/target:rw"),
        "{a:?}"
    );
    assert!(
        a.iter()
            .any(|s| s == "/r/jobs/j/outputs/deps:/outputs/deps:rw,Z"),
        "{a:?}"
    );
}

/// [D] pure: every writable layer of a runner job is the runner's own `volatile` mount, bound in plain (`rw`, no `:O`,
/// no relabel: the mount carries the container's label): the attempt's layer over its source at `/work`, an output
/// folder's layer and a `cow` use. The container is made with `podman create` (its mount label is read before the
/// mounts), and `own_mounts` lists each layer with its lowers, upper and work folder, in the order of its `-v`.
#[test]
fn a_runner_jobs_layers_are_its_own_mounts_bound_in() {
    use crate::linux::ownmount::{OwnMount, point};
    let l = pool_layer();
    let r = with_runner(|m| {
        m.overlay = Some(Overlay {
            upper: "/r/jobs/j/a1/stage.upper".into(),
            work: "/r/jobs/j/a1/stage.work".into(),
        });
        m.outputs = vec![OutputMount {
            layer: Some(l.clone()),
            host: "/r/pool/p/o1/data".into(),
            inside: "/outputs/target".into(),
        }];
        m.uses = vec![UseMount::Cow {
            host: "/r/artifacts/p@fetch@k".into(),
            name: "deps".into(),
            at: None,
            upper: "/r/jobs/j/a1/cow/deps/upper".into(),
            work: "/r/jobs/j/a1/cow/deps/work".into(),
        }];
    });
    let a = on_runner(&r, &rcaps()).unwrap();
    assert_eq!(a.first().map(String::as_str), Some("create"), "{a:?}");
    assert!(
        !a.iter().any(|s| s.contains(":O,")),
        "no podman overlay volume: {a:?}"
    );
    for (src, dst) in [
        ("/r/jobs/j/a1/stage.work.mnt", "/work"),
        ("/r/pool/p/o1/layers/l1/work.mnt", "/outputs/target"),
        ("/r/jobs/j/a1/cow/deps/work.mnt", "/art/deps"),
    ] {
        let want = format!("{src}:{dst}:rw");
        assert!(a.contains(&want), "{want} in {a:?}");
    }
    let own = own_mounts(&r);
    assert_eq!(
        own,
        vec![
            OwnMount {
                lowers: vec!["/r/slots/k1".into()],
                upper: Some("/r/jobs/j/a1/stage.upper".into()),
                work: "/r/jobs/j/a1/stage.work".into(),
                file: None,
            },
            OwnMount {
                lowers: vec!["/r/pool/p/o1/data".into()],
                upper: Some(l.upper.clone()),
                work: l.work.clone(),
                file: None,
            },
            OwnMount {
                lowers: vec!["/r/artifacts/p@fetch@k".into()],
                upper: Some("/r/jobs/j/a1/cow/deps/upper".into()),
                work: "/r/jobs/j/a1/cow/deps/work".into(),
                file: None,
            },
        ]
    );
    assert_eq!(
        point(&l.work),
        PathBuf::from("/r/pool/p/o1/layers/l1/work.mnt")
    );
}
