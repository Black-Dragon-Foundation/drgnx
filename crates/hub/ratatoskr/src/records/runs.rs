//! STUB
use norn::store::CoordDb;
use runstav::methods::runners::{CheckEnded, StageEnded};
use serde_json::Value;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RunSource {
    Check,
    Recording,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RunRecord {
    pub source: RunSource,
    pub key: String,
    pub title: String,
    pub verdict: Option<String>,
    pub started: u64,
    pub ended: Option<u64>,
    pub project: Option<String>,
    pub tree: Option<String>,
    pub commit: Option<String>,
    pub worktree: Option<String>,
    pub stages: Vec<StageEnded>,
    pub artifacts: Vec<String>,
    pub cost_usd: Option<f64>,
    pub replay: Option<String>,
    pub meta: Value,
}

pub(crate) async fn record_run(_db: &CoordDb, _r: &RunRecord) -> villa::Result<String> {
    unimplemented!()
}

pub(crate) fn run_of(_e: &CheckEnded) -> Option<RunRecord> {
    unimplemented!()
}

pub(crate) fn on_check_ended_with(
    _sink: impl Fn(RunRecord) + Send + Sync + 'static,
) -> impl Fn(&CheckEnded) + Send + Sync + 'static {
    |_: &CheckEnded| unimplemented!()
}

pub(crate) fn on_check_ended(_db: CoordDb) -> impl Fn(&CheckEnded) + Send + Sync + 'static {
    |_: &CheckEnded| unimplemented!()
}

pub(crate) fn from_manifest(_dir: &Path, _m: &Value) -> villa::Result<Option<RunRecord>> {
    unimplemented!()
}

pub(crate) async fn mark_gone(_db: &CoordDb, _key: &str) -> villa::Result<bool> {
    unimplemented!()
}

pub(crate) async fn compact_runs(_db: &CoordDb, _older_than_days: u32) -> villa::Result<u64> {
    unimplemented!()
}

#[cfg(test)]
mod tests;
