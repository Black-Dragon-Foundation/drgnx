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

/// [D] pure: an output folder under a layer mounts as podman's overlay volume (`:O`, no `z`), the folder the lower
/// layer and the layer's own folders the upper and work; one with no layer stays `rw,Z`.
#[test]
fn an_output_under_a_layer_mounts_as_an_overlay_volume() {
    let l = crate::sync::outputs::Layer::at_for_test("/r/pool/p/o1/layers/l1");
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
        a.iter().any(|s| s == "/r/pool/p/o1/data:/outputs/target:O,upperdir=/r/pool/p/o1/layers/l1/upper,workdir=/r/pool/p/o1/layers/l1/work"),
        "{a:?}"
    );
    assert!(
        a.iter()
            .any(|s| s == "/r/jobs/j/outputs/deps:/outputs/deps:rw,Z"),
        "{a:?}"
    );
}
