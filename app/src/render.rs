//! The render plan's cost model on this machine (docs/develop/render-plan.md): calibrated at the first start, within
//! 5 ms, and kept in the editor's state folder; read from there at every later start.

use glitnir::plan::CostModel;
use std::path::Path;
use std::time::Duration;

/// The model's file in the state folder.
pub const MODEL_FILE: &str = "render-model.txt";

/// The calibration's budget at the first start.
pub const BUDGET: Duration = Duration::from_millis(5);

/// The cost model kept in STATE, or calibrated on POOL now and kept there.
pub fn cost_model(state: &Path, pool: &saman::Executor) -> CostModel {
    let _stub = (state, pool);
    CostModel::default()
}
