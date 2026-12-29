//! The bound of a podman call.

use super::*;

/// [D] (the proof run ipf11) A podman call's limit is the window of `draugr`'s supervised run, not a deadline: a podman
/// that hangs is killed within it (it would end by itself after 30 s, with success), in the words that only that run
/// has. That a slow podman which works outlives its window is the rule of that run, and `draugr`'s own test.
#[test]
fn a_podman_that_hangs_is_ended_by_the_supervised_run_with_the_limit_as_its_window() {
    saman::entry(|b| {
        let sh = Path::new("/bin/sh");
        let hangs = ["-c", "exec sleep 30"];
        let e = run_limited(b, sh, &hangs, &[], Duration::from_millis(300)).unwrap_err();
        assert_eq!(e.kind(), villa::Kind::Timeout, "{e:?}");
        assert!(e.to_string().contains("no progress"), "{e}");
        let run = std::error::Error::source(&e).map(ToString::to_string);
        assert!(
            run.as_deref()
                .is_some_and(|r| r.starts_with("the child made no progress for")),
            "another run ended it: {run:?}"
        );
    })
    .unwrap();
}
