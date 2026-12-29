//! test-pattern: pure (D): `serve` against the fake platform. Falling pressure has no kernel event, so the controller's
//! bounded re-read is the one timer for it: only while the state is not `fill` and a job waits (the allocator design,
//! 5.3.8). No second "a job waits, look again" timer exists beside it.

use super::*;

/// [D] (5.3.8) A runner in `fill` arms no re-read, even with a job that it refused for a reason of the machine (an
/// output folder in use): `fill` already pulls, and only the controller's re-read may wake the loop for a look.
#[test]
fn fill_arms_no_reread() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        hello(b, &mut s);
        s.ready(b);
        out.take();
        s.link.refused("w1", false, false);
        assert!(s.ready(b) == Next::Go);
        out.take();
        assert!(
            s.next_wait() > super::super::READY_EVERY,
            "a runner in fill looks again with no reason: {:?}",
            s.next_wait()
        );
    })
    .unwrap();
}
