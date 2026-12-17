//! What the pool's file system can do for a second build folder: a probe with a real clone and a real mount, never a
//! file-system name ([`forseti::share`] picks the way from the answer).

use forseti::share::ShareFacts;
use std::path::Path;

/// How long the overlay probe's tools may make no progress.
#[cfg(target_os = "linux")]
const MOUNT_LIMIT: std::time::Duration = std::time::Duration::from_secs(20);

/// Probes DIR (a folder on the pool's file system; the probe leaves nothing in it).
pub fn probe(b: &saman::Blocking, dir: &Path) -> ShareFacts {
    in_probe_dir(b, dir, |tmp| ShareFacts {
        reflink: super::slot::can_clone(b, tmp),
        overlay: can_overlay(b, tmp),
    })
    .unwrap_or_default()
}

/// Whether DIR's file system can start a folder without a copy of its bytes: a clone, else an overlay (the overlay
/// probe, which runs a process, only where the clone failed).
pub fn shares_free(b: &saman::Blocking, dir: &Path) -> bool {
    in_probe_dir(b, dir, |tmp| {
        super::slot::can_clone(b, tmp) || can_overlay(b, tmp)
    })
    .unwrap_or(false)
}

/// The way to make a second folder from SEED_DATA (a folder on the pool's file system under DIR): [`forseti::share::choose`]
/// over what DIR's file system does now. The overlay is asked first (the user's rule: overlay first, clone second, plain
/// copy last), the clone only where the overlay failed, and the size of the folder is read only where neither works (the
/// plain copy's cap, COPY_CAP bytes).
pub fn way(
    b: &saman::Blocking,
    dir: &Path,
    seed_data: &Path,
    copy_cap: u64,
) -> forseti::share::Method {
    in_probe_dir(b, dir, |tmp| {
        decide(
            || can_overlay(b, tmp),
            || super::slot::can_clone(b, tmp),
            || super::register::blocks_bytes(b, seed_data),
            copy_cap,
        )
    })
    .unwrap_or_else(|| {
        decide(
            || false,
            || false,
            || super::register::blocks_bytes(b, seed_data),
            copy_cap,
        )
    })
}

/// [`way`] over the three questions as closures, asked in the order of the rule and each only when the answer before it
/// was no: OVERLAY, then CLONE, then the SEED_BYTES of the plain copy.
fn decide(
    overlay: impl FnOnce() -> bool,
    clone: impl FnOnce() -> bool,
    seed_bytes: impl FnOnce() -> u64,
    copy_cap: u64,
) -> forseti::share::Method {
    use forseti::share::{Method, ShareFacts, choose};
    if overlay() {
        return choose(
            ShareFacts {
                reflink: false,
                overlay: true,
            },
            0,
            copy_cap,
        );
    }
    let facts = ShareFacts {
        reflink: clone(),
        overlay: false,
    };
    if facts.reflink {
        return choose(facts, 0, copy_cap);
    }
    match choose(facts, 0, copy_cap) {
        Method::Copy => choose(facts, seed_bytes(), copy_cap),
        m => m,
    }
}

/// Names the probe folders apart: one per probe, so two probes of one runner (two borrows on two partitions, a borrow and
/// the platform's probe) never remove each other's folder (audit C2).
static NEXT_PROBE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// F run in a folder made under DIR for the probe, removed after; none when the folder cannot be made.
fn in_probe_dir<T>(b: &saman::Blocking, dir: &Path, f: impl FnOnce(&Path) -> T) -> Option<T> {
    let n = NEXT_PROBE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = dir.join(format!(".share-probe-{}-{n}", std::process::id()));
    if let Err(e) = eitri::fs::remove_dir_all(b, &tmp)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        annall::eline!("sleipnir: share probe: {}: {e}", tmp.display());
    }
    eitri::fs::create_dir_all(b, &tmp).ok()?;
    let out = f(&tmp);
    if let Err(e) = eitri::fs::remove_dir_all(b, &tmp) {
        annall::eline!("sleipnir: share probe: {}: {e}", tmp.display());
    }
    Some(out)
}

/// Whether a rootless overlay of a folder of TMP mounts in a user namespace, as podman's `:O` volume does.
#[cfg(target_os = "linux")]
fn can_overlay(b: &saman::Blocking, tmp: &Path) -> bool {
    let paths = ["lower", "upper", "work", "merged"].map(|n| tmp.join(n));
    // an option string has no way to carry these
    if paths
        .iter()
        .any(|p| p.to_str().is_none_or(|s| s.contains([',', ':', '\\'])))
    {
        return false;
    }
    if paths
        .iter()
        .any(|p| eitri::fs::create_dir_all(b, p).is_err())
    {
        return false;
    }
    let mut args: Vec<std::ffi::OsString> = ["-Urm", "sh", "-c"]
        .iter()
        .map(std::ffi::OsString::from)
        .collect();
    args.push(
        "mount -t overlay overlay -o \"lowerdir=$1,upperdir=$2,workdir=$3,userxattr\" \"$4\""
            .into(),
    );
    args.push("sh".into());
    args.extend(paths.iter().map(|p| p.as_os_str().to_owned()));
    let ok = crate::tool::limited(b, Path::new("unshare"), &args, &[], MOUNT_LIMIT)
        .is_ok_and(|o| o.status.success());
    // the kernel makes `work/work` with mode 0: opened, so that the probe's folder can be removed
    open_work(b, &paths[2].join("work"));
    ok
}

/// The kernel's own folder W of an overlay's work folder, mode 0, opened for its owner.
#[cfg(target_os = "linux")]
pub(crate) fn open_work(b: &saman::Blocking, w: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Err(e) = eitri::fs::set_permissions(b, w, std::fs::Permissions::from_mode(0o700))
        && e.kind() != std::io::ErrorKind::NotFound
    {
        annall::eline!("sleipnir: share probe: {}: {e}", w.display());
    }
}

#[cfg(not(target_os = "linux"))]
fn can_overlay(_: &saman::Blocking, _: &Path) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    // the probe's own files go with it, whatever the file system answers
    #[test]
    fn the_probe_leaves_nothing_in_the_folder() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            probe(b, d.path());
            let left = eitri::fs::read_dir(b, d.path()).unwrap().count();
            assert_eq!(left, 0);
        })
        .unwrap();
    }

    // a folder that cannot be made says nothing can be shared, and never panics
    #[test]
    fn a_folder_that_is_not_there_shares_nothing() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let file = d.path().join("f");
            eitri::create_exclusive(b, &file, 0o600).unwrap();
            assert_eq!(probe(b, &file.join("under")), ShareFacts::default());
        })
        .unwrap();
    }

    // the answer is what a real clone gives: a file system that clones says so
    #[test]
    fn a_clone_the_probe_makes_is_a_clone_the_pool_can_make() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let facts = probe(b, d.path());
            assert_eq!(facts.reflink, super::super::slot::can_clone(b, d.path()));
        })
        .unwrap();
    }

    // [D] (audit C3, the user's rule "overlay first, reflink second, copy last") a file system that overlays and clones
    // overlays, and the clone is not even tried; the probe does not hide it behind the clone (the test stub of
    // `Pool::way` does not reach this code)
    #[test]
    fn a_file_system_that_overlays_and_clones_overlays() {
        use forseti::share::Method;
        let cloned = std::cell::Cell::new(false);
        let m = decide(
            || true,
            || {
                cloned.set(true);
                true
            },
            || panic!("no size is read"),
            2 << 30,
        );
        assert_eq!(m, Method::Overlay);
        assert!(!cloned.get(), "the clone is asked only where no overlay is");
        assert_eq!(
            decide(|| false, || true, || panic!("no size"), 2 << 30),
            Method::Reflink
        );
        assert_eq!(
            decide(|| false, || false, || 1 << 20, 2 << 30),
            Method::Copy,
            "a small folder copies"
        );
    }

    // [D] (audit C2) two probes in one folder do not remove each other's probe folder: one probe's folder is still there
    // while another probe runs and ends
    #[test]
    fn two_probes_of_one_folder_use_two_folders() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let kept = in_probe_dir(b, d.path(), |outer| {
                let inner_made = in_probe_dir(b, d.path(), |inner| inner.to_path_buf());
                (
                    outer.to_path_buf(),
                    inner_made,
                    eitri::fs::present(b, outer),
                )
            })
            .unwrap();
            let (outer, inner, outer_present) = kept;
            assert!(inner.is_some());
            assert_ne!(inner.as_deref(), Some(outer.as_path()), "one folder each");
            assert!(
                outer_present,
                "the second probe left the first one's folder"
            );
        })
        .unwrap();
    }

    // the short form the disk note reads says what the full probe says
    #[test]
    fn the_short_probe_agrees_with_the_full_one() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            assert_eq!(
                shares_free(b, d.path()),
                forseti::share::shares_free(probe(b, d.path()))
            );
        })
        .unwrap();
    }
}
