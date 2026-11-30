//! The writer of the records beside the lifecycles: the pieces a file's import makes (a plan's head, its notes, a
//! ledger's rulings), the commits, branches, moves and runs the hub derives, a brief's note, and the marks and links
//! on them. The hub's records code (stjorn) writes the graph only through here.
//!
//! A kind with a lifecycle (task, plan, lane, grant) is never made or given a status here: its own writer does that
//! (`lifecycle::*`, `plan::write`). What this module does to such an entity is what a file's import must do whatever
//! the state: change its text and data, mark it, link it, and retire or bring it back with its file.

use serde_json::Value;
use urdr::graph::entity::{self, Changes, Ent, EntityNew, Origin};
use urdr::graph::{Tx, WriteError, link};

/// The kinds that have a lifecycle writer of their own.
const LIFECYCLE: &[&str] = &[
    "task",
    "plan",
    "lane",
    "grant",
    "memory",
    "source",
    "finding",
    "entity",
    "review_finding",
];

fn refused(t: impl Into<String>) -> WriteError {
    WriteError::Refused(t.into())
}

/// A record entity to make (never of a lifecycle kind).
#[derive(Clone, Debug)]
pub struct Record {
    pub id: String,
    pub kind: String,
    pub project: Option<i64>,
    pub title: Option<String>,
    pub status: Option<String>,
    pub body: Option<String>,
    pub data: Value,
    pub origin: Origin,
    pub source: Option<String>,
}

/// The record R, made in TX; a kind with a lifecycle is refused.
pub fn create(tx: &mut Tx<'_>, r: Record) -> Result<Ent, WriteError> {
    if LIFECYCLE.contains(&r.kind.as_str()) {
        return Err(refused(format!(
            "a {} is made by its own writer, not as a record",
            r.kind
        )));
    }
    entity::create(
        tx,
        EntityNew {
            id: r.id,
            kind: r.kind,
            project: r.project,
            title: r.title,
            status: r.status,
            body: r.body,
            priority: None,
            assignee: None,
            data: r.data,
            origin: r.origin,
            source: r.source,
        },
    )
}

/// The record R's `n`: the one with its id brought back when it was retired, else a new one.
pub fn ensure(tx: &mut Tx<'_>, r: Record) -> Result<i64, WriteError> {
    match entity::by_id(tx.sql(), &r.id)? {
        Some(cur) => {
            entity::unretire(tx, cur.n)?;
            Ok(cur.n)
        }
        None => Ok(create(tx, r)?.n),
    }
}

/// The entity N's data merged with PATCH (a mark or a note beside it; never its state).
pub fn mark(tx: &mut Tx<'_>, n: i64, patch: Value) -> Result<(), WriteError> {
    entity::update(
        tx,
        n,
        None,
        Changes {
            data_patch: Some(patch),
            ..Changes::default()
        },
    )?;
    Ok(())
}

/// The entity N's body set to BODY (a render's text of it; never its state).
pub fn set_body(tx: &mut Tx<'_>, n: i64, body: String) -> Result<(), WriteError> {
    entity::update(
        tx,
        n,
        None,
        Changes {
            body: Some(Some(body)),
            ..Changes::default()
        },
    )?;
    Ok(())
}

/// The entity N changed as CHANGES say. A status of an entity with a lifecycle is refused: its writer moves it.
pub fn amend(tx: &mut Tx<'_>, n: i64, changes: Changes) -> Result<(), WriteError> {
    if changes.status.is_some() {
        let kind = entity::by_n(tx.sql(), n)?.map(|e| e.kind);
        if kind.is_some_and(|k| LIFECYCLE.contains(&k.as_str())) {
            return Err(refused("a status moves by its kind's own writer"));
        }
    }
    entity::update(tx, n, None, changes)?;
    Ok(())
}

/// The entity N retired with its file.
pub fn retire(tx: &mut Tx<'_>, n: i64) -> Result<(), WriteError> {
    entity::retire(tx, n)
}

/// The entity N brought back with its file.
pub fn unretire(tx: &mut Tx<'_>, n: i64) -> Result<(), WriteError> {
    entity::unretire(tx, n)?;
    Ok(())
}

/// The link SRC -KIND-> DST, made (kept when it is there) from ORIGIN with SOURCE.
pub fn link(
    tx: &mut Tx<'_>,
    src: i64,
    kind: &str,
    dst: i64,
    origin: Origin,
    source: Option<&str>,
) -> Result<(), WriteError> {
    link::add(tx, src, kind, dst, None, origin, source)?;
    Ok(())
}

/// [`link`] with DATA on the link (a fork's step and level).
pub fn link_with(
    tx: &mut Tx<'_>,
    src: i64,
    kind: &str,
    dst: i64,
    data: Value,
    origin: Origin,
) -> Result<(), WriteError> {
    link::add(tx, src, kind, dst, Some(data), origin, None)?;
    Ok(())
}

/// The link SRC -KIND-> DST ended.
pub fn unlink(tx: &mut Tx<'_>, src: i64, kind: &str, dst: i64) -> Result<(), WriteError> {
    link::retire(tx, src, kind, dst)?;
    Ok(())
}

/// What the file at PATH made goes: its live entities (those whose source is SOURCE) retired, the links it made, and
/// the rulings its ledger gave. How many entities were live.
pub fn forget_file(tx: &mut Tx<'_>, source: &str, path: &str) -> Result<u64, WriteError> {
    let live: Vec<i64> = {
        let mut q = tx
            .sql()
            .prepare("select n from entity where source = ?1 and retired_tx is null")?;
        q.query_map([source], |r| r.get(0))?
            .collect::<Result<_, _>>()?
    };
    for n in &live {
        entity::retire(tx, *n)?;
    }
    link::retire_by_source(tx, path)?;
    let rulings: Vec<i64> = {
        let mut q = tx.sql().prepare(
            "select n from entity where kind = 'ruling' and retired_tx is null and json_extract(data, '$.ledger') = ?1",
        )?;
        q.query_map([path], |r| r.get(0))?
            .collect::<Result<_, _>>()?
    };
    for n in rulings {
        entity::retire(tx, n)?;
    }
    Ok(live.len() as u64)
}
