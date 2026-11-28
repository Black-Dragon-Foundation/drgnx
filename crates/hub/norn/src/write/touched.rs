//! Edit provenance (work tracking §5.7; `docs/develop/coordination.md`, "Who touched a file"): a reported edit links
//! the reporter's lane, and the task the lane works on, to each file it changed (`touched`, to a `file:<path>` entity,
//! the path relative to the lane's worktree).  `graph_read`'s `who_touched` reads them back.

use serde_json::json;
use std::path::{Path, PathBuf};
use urdr::Connection;
use urdr::graph::entity::{self, Ent, EntityNew, Origin};
use urdr::graph::{Tx, WriteError, link};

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

/// `touched` links from LANE (and from the live task it works on) to each of FILES (absolute; a file outside the
/// lane's worktree is left out), the `file:<path>` entities made in the lane's project when new; a file touched before
/// gets its link again in this tx, so `who_touched` lists the newest edit first.  How many files it linked.
pub fn record(tx: &mut Tx<'_>, lane: &Ent, files: &[PathBuf]) -> Result<usize, WriteError> {
    let Some(wt) = lane.data["worktree"].as_str().filter(|w| !w.is_empty()) else {
        return Ok(0);
    };
    let wt = Path::new(wt);
    let mut srcs = vec![lane.n];
    // the task a working lane works on (`norn::lifecycle::lane`, its state's `task`)
    if let Some(task) = lane.data.pointer("/state/task").and_then(|v| v.as_str())
        && let Some(t) = entity::by_id(tx.sql(), task)?.filter(|t| t.retired_tx.is_none())
    {
        srcs.push(t.n);
    }
    let mut linked = 0;
    for f in files {
        let Ok(rel) = f.strip_prefix(wt) else {
            continue;
        };
        let rel = rel.to_string_lossy();
        if rel.is_empty() {
            continue;
        }
        let file = file_entity(tx, &format!("file:{rel}"), lane.project)?;
        for &src in &srcs {
            link::retire(tx, src, "touched", file)?;
            link::add(tx, src, "touched", file, None, Origin::Recorded, None)?;
        }
        linked += 1;
    }
    Ok(linked)
}

/// The live file entity ID (made in PROJECT when there is none, brought back when retired): its `n`.
fn file_entity(tx: &mut Tx<'_>, id: &str, project: Option<i64>) -> Result<i64, WriteError> {
    match entity::by_id(tx.sql(), id)? {
        Some(e) => {
            if e.retired_tx.is_some() {
                entity::unretire(tx, e.n)?;
            }
            Ok(e.n)
        }
        None => Ok(entity::create(
            tx,
            EntityNew {
                id: id.to_owned(),
                kind: "file".into(),
                project,
                title: id.strip_prefix("file:").map(str::to_owned),
                status: None,
                body: None,
                priority: None,
                assignee: None,
                data: json!({}),
                origin: Origin::Recorded,
                source: None,
            },
        )?
        .n),
    }
}
