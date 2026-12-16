//! The cleanup pass's flag (the concurrency audit, C20).
//!
//! test-pattern: [D] `serve` driven by hand, with the loop's events (a thread's end comes back as an event).

use super::*;

/// [D] (C20 of the concurrency audit) A cleanup pass that dies (a panic in its thread) still ends: its end reaches the loop
/// as an event, and the pass asked for meanwhile runs. (A flag that only a pass that returns clears kept every later pass
/// from running, and the reservation files of ended jobs stayed.)
#[test]
fn a_cleanup_pass_that_dies_still_ends_and_the_next_one_runs() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, _out, calls, _up) = serve(b, d.path());
        let (tx, rx) = mpsc::channel();
        s.events = Some(tx);
        saman::lock(&calls).cleanup_panics = true;
        s.cleanup(b);
        s.cleanup(b);
        let ended = saman::recv_timeout(b, &rx, Duration::from_secs(10));
        assert!(
            matches!(ended, Ok(Event::Cleaned)),
            "the pass that died said nothing"
        );
        saman::lock(&calls).cleanup_panics = false;
        s.cleaned(b);
        assert!(
            matches!(
                saman::recv_timeout(b, &rx, Duration::from_secs(10)),
                Ok(Event::Cleaned)
            ),
            "the pass asked for meanwhile did not run after the one that died"
        );
    })
    .unwrap();
}
