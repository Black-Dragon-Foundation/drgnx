//! The pressure trigger `serve` arms on its platform.
//!
//! test-pattern: [D] `serve` driven by hand over the fake platform, which records the trigger text it was asked for.

use super::*;

/// [D] (spec step 0) The trigger `serve` arms has a window that is a multiple of 2 s: the kernel refuses an
/// unprivileged trigger with another window.
#[test]
fn serve_arms_its_trigger_with_a_2s_window() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (s, _, calls, _) = serve(b, d.path());
        saman::lock(&calls).psi_trigger = true;
        s.arm_pressure(b, || true);
        let specs = saman::lock(&calls).armed_specs.clone();
        assert_eq!(specs.len(), 1, "one trigger armed: {specs:?}");
        assert!(specs[0].ends_with(" 2000000"), "{}", specs[0]);
        assert!(specs[0].starts_with("some 150000 "), "{}", specs[0]);
    })
    .unwrap();
}
