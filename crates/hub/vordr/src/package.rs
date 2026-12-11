//! A review package's test edits (work tracking §5.13): the changes to test files made after the red run, so a
//! reviewer sees each one flagged `test-edit`. The diff is from the red run's tree to the head, never from the base:
//! the test commit itself is not an edit.

use serde::{Deserialize, Serialize};

use crate::pack::Pack;
use crate::redfirst::FileDiff;

/// One test file changed after the red run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestEdit {
    pub path: String,
    /// The whole file is gone.
    pub deleted: bool,
    /// The lines the change removed.
    pub removed: Vec<String>,
    /// The lines it added.
    pub added: Vec<String>,
}

/// The test edits in DIFF (the diff from the red run's tree to the head), under PACK's test paths.
pub fn test_edits(pack: &Pack, diff: &[FileDiff]) -> Vec<TestEdit> {
    diff.iter()
        .filter(|f| pack.is_test_path(&f.path))
        .map(|f| TestEdit {
            path: f.path.clone(),
            deleted: f.deleted,
            removed: f.removed.clone(),
            added: f.added.iter().map(|(_, l)| l.clone()).collect(),
        })
        .collect()
}

#[cfg(test)]
mod tests;
