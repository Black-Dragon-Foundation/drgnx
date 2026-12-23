//! What the pool's file system can do for a second build folder: a probe with a real clone and a real mount, never a
//! file-system name ([`forseti::share`] picks the way from the answer).

use forseti::share::ShareFacts;
use std::path::{Path, PathBuf};

/// What one probe found.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Probed {
    /// What the file system does, as far as the probe saw it: `overlay` is false also where the overlay probe failed.
    pub facts: ShareFacts,
    /// The deepest stack that mounts (0: none does). None: the probe failed, so nothing is known, and the log has the
    /// step that failed with its error.
    pub stack: Option<u32>,
}

/// Probes DIR (a folder on the pool's file system; the probe leaves nothing in it). A probe that fails says so in the log.
pub fn probe(b: &saman::Blocking, dir: &Path) -> Probed {
    in_probe_dir(b, dir, |tmp| {
        let overlay = crate::platform::overlay_probe(b, tmp).map_err(|e| failed(tmp, &e));
        let stack = overlay.map(Option::unwrap_or_default).ok();
        Probed {
            facts: ShareFacts {
                reflink: super::slot::can_clone(b, tmp),
                overlay: matches!(overlay, Ok(Some(_))),
                stack_max: stack.unwrap_or(0),
            },
            stack,
        }
    })
    .unwrap_or_default()
}

/// The line of a probe in TMP that failed: its step and its cause are in E.
fn failed(tmp: &Path, e: &dyn std::fmt::Display) {
    annall::eline!(
        "sleipnir: share probe: {}: it failed, so what the file system does is not known: {e}",
        tmp.display()
    );
}

/// Whether DIR's file system can start a folder without a copy of its bytes: a clone, else an overlay (the overlay
/// probe, which runs a process, only where the clone failed).
pub fn shares_free(b: &saman::Blocking, dir: &Path) -> bool {
    in_probe_dir(b, dir, |tmp| {
        super::slot::can_clone(b, tmp)
            || match crate::platform::overlay_probe(b, tmp) {
                Ok(depth) => depth.is_some(),
                Err(e) => {
                    failed(tmp, &e);
                    false
                }
            }
    })
    .unwrap_or(false)
}

/// The way to make a second folder from SEED_DATA (a folder on the pool's file system): [`forseti::share::choose`] over
/// FACTS, what the file system does ([`probe`], asked by the caller before any lock: its overlay probe runs a process).
/// The overlay comes first (the user's rule: overlay first, clone second, plain copy last), then the clone, and the size
/// of the folder is read only where neither works (the plain copy's cap, COPY_CAP bytes).
pub fn way(
    b: &saman::Blocking,
    facts: ShareFacts,
    seed_data: &Path,
    copy_cap: u64,
) -> forseti::share::Method {
    decide(
        || facts.overlay,
        || facts.reflink,
        || super::register::blocks_bytes(b, seed_data),
        copy_cap,
    )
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
                stack_max: 0,
            },
            0,
            copy_cap,
        );
    }
    let facts = ShareFacts {
        reflink: clone(),
        overlay: false,
        stack_max: 0,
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
    let (tmp, _claim) = match probe_dir(b, dir) {
        Ok(made) => made,
        Err(e) => {
            failed(dir, &format_args!("the probe's folder: {e}"));
            return None;
        }
    };
    let out = f(&tmp);
    if let Err(e) = eitri::fs::remove_dir_all(b, &tmp) {
        annall::eline!("sleipnir: share probe: {}: {e}", tmp.display());
    }
    Some(out)
}

/// What the name of each probe folder begins with.
const PROBE_PREFIX: &str = ".share-probe-";

/// A new probe folder in DIR, with the claim that says that its probe lives ([`sweep_probes`]). A name that is taken (a killed
/// probe of a process with this id) and a folder that a sweep took before its claim give the next name. On a file system with
/// no locks there is no claim, and a sweep takes nothing there.
fn probe_dir(
    b: &saman::Blocking,
    dir: &Path,
) -> std::io::Result<(PathBuf, Option<eitri::claim::Claim>)> {
    eitri::fs::create_dir_all(b, dir)?;
    for _ in 0..16 {
        let n = NEXT_PROBE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = dir.join(format!("{PROBE_PREFIX}{}-{n}", std::process::id()));
        match eitri::fs::create_dir(b, &tmp) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
        match eitri::claim::take(b, &tmp) {
            Ok(claim) => return Ok((tmp, Some(claim))),
            Err(eitri::claim::ClaimError::Fs(_)) if eitri::fs::is_dir(b, &tmp) => {
                return Ok((tmp, None));
            }
            Err(_) => {}
        }
    }
    Err(std::io::Error::other("no free name for a probe folder"))
}

/// The probe folders in DIR that no live probe owns, removed: how many went. A killed overlay probe leaves the kernel's own
/// work folder with mode 0 in it.
pub(crate) fn sweep_probes(b: &saman::Blocking, dir: &Path) -> usize {
    let Ok(all) = eitri::fs::read_dir(b, dir) else {
        return 0;
    };
    let mut gone = 0;
    for e in all.flatten() {
        let path = e.path();
        let ours = e.file_name().to_string_lossy().starts_with(PROBE_PREFIX);
        if !ours || eitri::fs::is_symlink(b, &path) || !eitri::fs::is_dir(b, &path) {
            continue;
        }
        let Ok(_alone) = eitri::claim::take_alone(b, &path) else {
            continue;
        };
        crate::platform::open_work(b, &path.join("work/work"));
        match eitri::fs::remove_dir_all(b, &path) {
            Ok(()) => gone += 1,
            Err(e) => annall::eline!("sleipnir: share probe: {}: {e}", path.display()),
        }
    }
    gone
}

/// The depths the stack probe tries, in order: it stops at the first that does not mount.
// fixed: invariant — a stack bound past 64 lowers is never asked for (`stack-max` bounds the stack for each lookup's
// cost; its default is 8), and each depth doubles the one before, so six mounts cover them all
const STACK_DEPTHS: [u32; 6] = [2, 4, 8, 16, 32, 64];

/// The deepest stack the probe tries: the folder of its layers holds this many uppers, the data the last lower.
pub(crate) const PROBE_UPPERS: u32 = STACK_DEPTHS[STACK_DEPTHS.len() - 1] - 1;

/// The stack probe's depths, each with the option of a stack of that many lowers: the layers' uppers as a pool folder names
/// them (`layers/lK/upper`, from the folder), the data the last. Built by the stack mount's own builder
/// ([`super::outputs::stack::stack_option`]), so the depth the probe finds is the depth a real stack mounts.
pub fn stack_probe_options() -> Vec<(u32, String)> {
    let uppers: Vec<String> = (0..PROBE_UPPERS)
        .map(|i| format!("layers/l{i}/upper"))
        .collect();
    STACK_DEPTHS
        .iter()
        .map(|&n| {
            let mut lowers: Vec<&str> = uppers[..(n - 1) as usize]
                .iter()
                .map(String::as_str)
                .collect();
            lowers.push("data");
            (n, super::outputs::stack::stack_option(&lowers))
        })
        .collect()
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
            let got = probe(b, &file.join("under"));
            assert_eq!(got, Probed::default());
            assert_eq!(got.stack, None, "nothing is known, not: stacks nothing");
        })
        .unwrap();
    }

    // the answer is what a real clone gives: a file system that clones says so
    #[test]
    fn a_clone_the_probe_makes_is_a_clone_the_pool_can_make() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let facts = probe(b, d.path());
            assert_eq!(
                facts.facts.reflink,
                super::super::slot::can_clone(b, d.path())
            );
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

    // [D] (the settle scheduler, the stack bound) where an overlay mounts, a stack of read-only lowers mounts too (two at
    // least: the kernel's overlay takes many lowers), found by real mounts; where none mounts, the bound is 0; the probe
    // leaves nothing behind
    #[test]
    fn the_stack_probe_mounts_stacks_where_an_overlay_mounts() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let f = probe(b, d.path()).facts;
            if f.overlay {
                assert!(f.stack_max >= 2, "{f:?}");
            } else {
                assert_eq!(f.stack_max, 0, "{f:?}");
            }
            assert_eq!(eitri::fs::read_dir(b, d.path()).unwrap().count(), 0);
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
                forseti::share::shares_free(probe(b, d.path()).facts)
            );
        })
        .unwrap();
    }
}
