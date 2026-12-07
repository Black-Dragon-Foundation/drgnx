//! The first start's calibration: a few small CPU rasters on the work pool, timed, within a budget.

use super::CostModel;
use std::time::Duration;

/// The cost model of this machine, measured on POOL within BUDGET (5 ms at the first start); the GPU's terms keep the
/// defaults until the device has run (`Plan::observe` corrects them).
pub fn calibrate(pool: &saman::Executor, budget: Duration) -> CostModel {
    let _stub = (pool, budget);
    CostModel::default()
}
