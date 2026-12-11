//! The render plan's cost model on this machine (docs/develop/render-plan.md): calibrated at the first start, within
//! 5 ms, and kept in the editor's state folder; read from there at every later start.

use glitnir::plan::CostModel;
use std::path::Path;
use std::time::Duration;

/// The model's file in the state folder.
pub const MODEL_FILE: &str = "render-model.txt";

/// The calibration's budget at the first start.
pub const BUDGET: Duration = Duration::from_millis(5);

/// The cost model kept in STATE, or calibrated on POOL now and kept there. A model that cannot be kept is used for
/// this run and calibrated again at the next start.
pub fn cost_model(b: &saman::Blocking, state: &Path, pool: &saman::Executor) -> CostModel {
    let path = state.join(MODEL_FILE);
    if let Some(m) = eitri::read_string(b, &path, 1 << 16)
        .ok()
        .and_then(|t| CostModel::from_text(&t))
    {
        return m;
    }
    let m = glitnir::plan::calibrate(pool, BUDGET);
    if let Err(e) = eitri::replace_file(b, &path, m.to_text().as_bytes()) {
        tracing::warn!(path = %path.display(), error = %e, "the render cost model is not kept");
    }
    m
}
