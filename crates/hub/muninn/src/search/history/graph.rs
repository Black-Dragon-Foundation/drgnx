//! The work graph's side of a history hit: which task, plan and session a commit belongs to. STUB.

use std::collections::HashMap;

/// What the graph says of one commit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommitLinks {
    pub task: Option<String>,
    pub plan: Option<String>,
    pub session: Option<String>,
}

/// The links of those of SHAS (full or abbreviated) the graph has as a `commit` entity, keyed by the sha given.
pub fn links(
    _graph: &urdr::Connection,
    _shas: &[String],
) -> villa::Result<HashMap<String, CommitLinks>> {
    Ok(HashMap::new())
}
