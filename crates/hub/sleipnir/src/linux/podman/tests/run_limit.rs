//! The bound of a podman call.

use super::*;

/// [D] (the proof run ipf11) A podman call's limit is how long it may make no progress: a slow podman that works is
/// not refused however long it takes, one that hangs is, in one window.
#[test]
fn a_slow_podman_that_works_is_not_refused_and_one_that_hangs_is() {
    saman::entry(|b| {
        let sh = Path::new("/bin/sh");
        let works = "i=0; while [ $i -lt 3000000 ]; do i=$((i+1)); done; echo done";
        let out = run_limited(b, sh, &["-c", works], &[], Duration::from_millis(100)).unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "done");
        let e =
            run_limited(b, sh, &["-c", "sleep 600"], &[], Duration::from_millis(300)).unwrap_err();
        assert_eq!(e.kind(), villa::Kind::Timeout, "{e:?}");
        assert!(e.to_string().contains("no progress"), "{e}");
    })
    .unwrap();
}
