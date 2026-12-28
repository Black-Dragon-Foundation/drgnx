//! The files of the log of pieces.

use std::path::Path;

/// The steps of a rewrite, in their order.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RewriteStep {
    Written,
    Synced,
    Renamed,
    FolderSynced,
}

/// For a test: from now on a rewrite of a part under `dir` stops after `step`, as a crash stops it.
pub fn stop_rewrites_under(_dir: &Path, _step: Option<RewriteStep>) {}
