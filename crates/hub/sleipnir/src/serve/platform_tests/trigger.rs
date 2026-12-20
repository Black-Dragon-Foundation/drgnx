//! The pressure triggers `serve` arms on its platform.
//!
//! test-pattern: [D] `serve` driven by hand over the fake platform, which records the triggers it was asked for.

use super::*;
use crate::linux::probe::{Stall, Watch, WatchFile};

/// [D] (spec step 0) `serve` arms one trigger for each signal of the controller's hold targets that a file says, as early
/// as the smallest hold target; every stall is inside the 2 s window (the kernel refuses an unprivileged trigger with
/// another window), and the signal that no file says (memory some of the other jobs) has none.
#[test]
fn serve_arms_a_trigger_for_each_signal_of_the_targets() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (s, _, calls, _) = serve(b, d.path());
        saman::lock(&calls).psi_trigger = true;
        s.arm_pressure(b, || true);
        let armed = saman::lock(&calls).armed.clone();
        assert_eq!(
            armed.len(),
            5,
            "one trigger for each of the five signals that a hold target and a file name: {armed:?}"
        );
        // 1 % of the 2 s window for memory some of the system, 0.1 % for memory some of the user session
        assert!(armed.contains(&Watch {
            file: WatchFile::MemorySystem,
            kind: Stall::Some,
            stall_us: 20_000,
        }));
        assert!(armed.contains(&Watch {
            file: WatchFile::UserMemory,
            kind: Stall::Some,
            stall_us: 2_000,
        }));
        assert!(armed.iter().all(|w| w.stall_us <= 2_000_000));
    })
    .unwrap();
}
