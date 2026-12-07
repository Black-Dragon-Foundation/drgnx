//! The render plan's cost model on this machine: calibrated once, within its budget, and kept in the state folder.
//! test-pattern: temp state folder; the calibration's own time is measured.

use drgnx::render::{BUDGET, MODEL_FILE, cost_model};
use glitnir::plan::CostModel;

#[test]
fn calibration_takes_under_5ms_and_is_stored() {
    let state = tempfile::tempdir().unwrap();
    let pool = saman::Executor::new(1).unwrap();
    let t0 = stund::Instant::now();
    let m = cost_model(state.path(), &pool);
    let took = t0.elapsed();
    assert!(took < BUDGET, "the calibration took {took:?}");
    assert!(
        m.a > 0.0 && m.b > 0.0 && m.c > 0.0,
        "a term was not measured: {m:?}"
    );
    let kept = eitri::read_string(&state.path().join(MODEL_FILE), 1 << 16).unwrap();
    assert_eq!(
        CostModel::from_text(&kept),
        Some(m),
        "the model is not kept"
    );
    // the next start reads it: the same model
    assert_eq!(cost_model(state.path(), &pool), m);
}
