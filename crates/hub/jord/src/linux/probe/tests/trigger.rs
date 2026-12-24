//! The PSI trigger: its window is 2 s on every file, and a refused system file falls back to the cgroup files.
//!
//! test-pattern: pure (D): trigger texts, and triggers armed on files of a temp tree (a regular file takes any write; a
//! path that does not exist is a refusal).

use super::super::{PSI_WINDOW_US, Stall, arm_or_fallback, trigger_spec};

/// [U] (spec step 0) The kernel accepts a trigger from an unprivileged user only when its window is a multiple of 2 s,
/// so each trigger text ends in the one window, whatever its kind and stall.
#[test]
fn every_trigger_window_is_a_multiple_of_2s() {
    for kind in [Stall::Some, Stall::Full] {
        for stall_us in [1u64, 150_000, 1_999_999] {
            let text = trigger_spec(kind, stall_us);
            let last: u64 = text
                .rsplit(' ')
                .next()
                .and_then(|w| w.parse().ok())
                .unwrap_or_else(|| panic!("no window in {text:?}"));
            assert_eq!(last % 2_000_000, 0, "{text}");
            assert_eq!(last, PSI_WINDOW_US, "{text}");
            assert!(text.starts_with(match kind {
                Stall::Some => "some ",
                Stall::Full => "full ",
            }));
            assert!(text.contains(&format!(" {stall_us} ")), "{text}");
        }
    }
}

/// [D] (spec step 0, section 2) The kernel refuses a trigger on the system file: the cgroup files take its place.
#[test]
fn a_refused_system_trigger_falls_back_to_the_cgroup_files() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let refused = d.path().join("no-such-dir").join("memory");
        let one = d.path().join("one.pressure");
        let two = d.path().join("two.pressure");
        for p in [&one, &two] {
            eitri::fs::write(b, p, "").unwrap();
        }
        let got = arm_or_fallback(
            b,
            &refused,
            &[one.clone(), two.clone()],
            Stall::Some,
            150_000,
        );
        assert_eq!(got.len(), 2, "one trigger on each cgroup file");
        for p in [&one, &two] {
            let bytes = eitri::fs::read(b, p).unwrap();
            assert!(
                bytes.starts_with(b"some 150000 2000000"),
                "the trigger written to {}: {bytes:?}",
                p.display()
            );
        }
        // the system file takes the trigger: the cgroup files stay as they are
        let system = d.path().join("system.pressure");
        eitri::fs::write(b, &system, "").unwrap();
        let three = d.path().join("three.pressure");
        eitri::fs::write(b, &three, "").unwrap();
        let got = arm_or_fallback(b, &system, std::slice::from_ref(&three), Stall::Full, 1);
        assert_eq!(got.len(), 1, "the system file only");
        assert!(
            eitri::fs::read(b, &three).unwrap().is_empty(),
            "no write to the fallback"
        );
    })
    .unwrap();
}
