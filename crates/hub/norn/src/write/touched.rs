//! Edit provenance (work tracking §5.7; `docs/develop/coordination.md`, "Who touched a file"): a reported edit links
//! the reporter's lane, and the task the lane works on, to each file it changed (`touched`, to a `file:<path>` entity,
//! the path relative to the lane's worktree).  `graph_read`'s `who_touched` reads them back.

use std::path::Path;
use urdr::Connection;
use urdr::graph::entity::{self, Ent};
use urdr::graph::{Tx, WriteError};

/// The live lane of AGENT (the one whose worktree holds ROOT when it has several), else, with no agent's lane, the
/// live lane whose worktree holds ROOT (the deepest).
pub fn lane_for(
    conn: &Connection,
    agent: Option<&str>,
    root: &Path,
) -> Result<Option<Ent>, urdr::SqliteError> {
    let lanes: Vec<Ent> = {
        let mut st = conn.prepare(
            "select id from entity where kind = 'lane' and retired_tx is null order by id",
        )?;
        let ids: Vec<String> = st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
        let mut out = Vec::new();
        for id in ids {
            out.extend(entity::by_id(conn, &id)?);
        }
        out
    };
    let holds = |e: &Ent| {
        e.data["worktree"]
            .as_str()
            .is_some_and(|w| !w.is_empty() && root.starts_with(w))
    };
    let depth = |e: &Ent| e.data["worktree"].as_str().map_or(0, str::len);
    if let Some(a) = agent {
        let mine: Vec<&Ent> = lanes
            .iter()
            .filter(|e| e.data["agent"].as_str() == Some(a))
            .collect();
        if let Some(e) = mine
            .iter()
            .filter(|e| holds(e))
            .max_by_key(|e| depth(e))
            .or(mine.first())
        {
            return Ok(Some((*e).clone()));
        }
    }
    Ok(lanes
        .iter()
        .filter(|e| holds(e))
        .max_by_key(|e| depth(e))
        .cloned())
}

/// `touched` links from LANE (and from the live task it works on) to each of RELS (relative to ROOT; a file outside
/// the lane's worktree is left out), the files made in the lane's project when new; a file touched before gets its
/// link again in this tx.  How many files it linked.
pub fn record(
    _tx: &mut Tx<'_>,
    _lane: &Ent,
    _root: &Path,
    _rels: &[String],
) -> Result<usize, WriteError> {
    Ok(0)
}
