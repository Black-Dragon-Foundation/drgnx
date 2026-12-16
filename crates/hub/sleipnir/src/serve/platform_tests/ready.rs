//! The `ready` read and what asks for it (the concurrency audit, C5).
//!
//! test-pattern: [D] `serve` driven by hand on `stund::Manual`; a call in flight is made by `hold_call`.

use super::*;

/// [D] (C5 of the concurrency audit) Two jobs end close together. The first end starts a `ready` read; the second end asks
/// for one while that read runs. The read in flight took its lists before the second end, so it can not say what that end
/// freed: a read is owed, and it starts when the one in flight ends, with no timer.
#[test]
fn a_ready_asked_while_a_read_runs_is_read_when_that_read_ends() {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        clock.advance(Duration::from_secs(3600));
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        hello(b, &mut s);
        out.take();
        s.hold_call("ready");
        s.ready(b);
        assert!(
            s.ready_due,
            "the read that a job's end asks for is owed, not dropped"
        );
        // the read in flight ends: the owed read is due at once, as an event
        s.end_held_calls();
        assert_eq!(
            s.next_wait(),
            Duration::ZERO,
            "an owed read waits for no timer"
        );
        assert!(s.tick(b) == Next::Go);
        assert!(
            out.take().iter().any(|f| matches!(f, Frame::Ready { .. })),
            "the owed read reached the hub"
        );
        assert!(!s.ready_due);
    })
    .unwrap();
}
