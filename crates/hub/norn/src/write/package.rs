//! A review package (work tracking §5.13): what a reviewer is given for a task, built from the hub's records alone: the
//! task's text, the hub's run records linked to it (never the runs an implementer's report names), the test edits made
//! after the red run, and the commits. The implementer's own words (its concerns, its claims) are not in it.

use urdr::graph::Tx;
use vordr::package::TestEdit;

use crate::lifecycle::Refused;
use crate::scope::Caller;

/// The package of TASK at HEAD, with TEST_EDITS (read from git by the caller); its id.
pub fn build(
    tx: &mut Tx<'_>,
    task: &str,
    head: &str,
    test_edits: &[TestEdit],
    caller: &Caller,
) -> Result<String, Refused> {
    let _unbuilt = (tx, task, head, test_edits, caller);
    Err(Refused::NoReason)
}

#[cfg(test)]
mod tests;
