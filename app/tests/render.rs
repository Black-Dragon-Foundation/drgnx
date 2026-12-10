//! The render plan's cost model on this machine: calibrated once and kept in the state folder. Its time bound (5 ms)
//! is a measured gate (`crates/ui/glitnir/benches/plan_calibrate.rs`), never a test under load.
//! test-pattern: temp state folder.

use drgnx::render::{MODEL_FILE, cost_model};
use glitnir::plan::CostModel;

#[test]
fn calibration_is_stored_and_read_back() {
    saman::entry(|b| {
        let state = tempfile::tempdir().unwrap();
        let pool = saman::Executor::new(1).unwrap();
        let m = cost_model(b, state.path(), &pool);
        assert!(
            m.a > 0.0 && m.b > 0.0 && m.c > 0.0,
            "a term was not measured: {m:?}"
        );
        let kept = eitri::read_string(b, &state.path().join(MODEL_FILE), 1 << 16).unwrap();
        assert_eq!(
            CostModel::from_text(&kept),
            Some(m),
            "the model is not kept"
        );
        // the next start reads it: the same model
        assert_eq!(cost_model(b, state.path(), &pool), m);
    })
    .unwrap();
}
