//! A plan's one writer ([`write`]): its creation, its title, its mutations table and the status word its tasks give it
//! (the importer's).
//! A plan has no lifecycle of its own (its progress is
//! its tasks', it holds no lease, waits on nothing and has no bound, so a restart has nothing to finish), so it has
//! no state enum: only this writer.  If a plan ever gets a status of its own, it gets the full set (a state enum, its
//! exits and a property test).
//!
//! A record file's plan is its head piece; [`by_file`] is the one answer to "which entity is this plan file".

use serde_json::Value;
use urdr::Connection;
use urdr::graph::entity::{self, Changes, Ent, EntityNew, Origin};
use urdr::graph::{Tx, WriteError};

use crate::scope::Caller;

/// A plan to make ([`PlanOp::Create`]).
#[derive(Clone, Debug, PartialEq)]
pub struct PlanNew {
    /// Its id; none: a new one in its project (`tracker::new_id`).
    pub id: Option<String>,
    pub project: Option<i64>,
    pub title: Option<String>,
    pub body: Option<String>,
    /// The word its tasks give it (a record file's head, from the importer); none: `open`.  Not a state of its own.
    pub status: Option<String>,
    /// Its `data` (a JSON object).
    pub data: Value,
    /// `recorded` for a plan of the graph, `imported` for a record file's head.
    pub origin: Origin,
    /// `entity.source` (a record file's).
    pub source: Option<String>,
}

/// What [`write`] does to a plan.
#[derive(Clone, Debug, PartialEq)]
pub enum PlanOp {
    Create(PlanNew),
    /// PLAN's title is TITLE now; refused while its file is only imported (`tracker::ops::piece_writable`) and in a
    /// project CALLER may not write into.
    Title {
        plan: Ent,
        title: String,
    },
    /// PLAN's status is WORD: the word its file's tasks give it (the importer's, from the file; `saga::record`'s
    /// plan status).  Not a state of its own: no exits, no event.
    Status {
        plan: Ent,
        word: String,
    },
    /// PLAN's mutations table is ROWS (`data.mutations`, each `{m, task, mutation, row}`): what the process gates read
    /// for a task's mutations gate. Refused as [`PlanOp::Title`] is.
    Mutations {
        plan: Ent,
        rows: Value,
    },
}

/// OP by CALLER, in TX: the plan as it is after it.  A creation's scope is its door's (plans/write, the importer).
pub fn write(tx: &mut Tx<'_>, op: PlanOp, caller: &Caller) -> Result<Ent, WriteError> {
    match op {
        PlanOp::Create(p) => {
            let id = match p.id {
                Some(id) => id,
                None => crate::tracker::new_id(tx, "plan", p.project)?,
            };
            entity::create(
                tx,
                EntityNew {
                    id,
                    kind: "plan".into(),
                    project: p.project,
                    title: p.title,
                    status: Some(p.status.unwrap_or_else(|| "open".into())),
                    body: p.body,
                    priority: None,
                    assignee: None,
                    data: p.data,
                    origin: p.origin,
                    source: p.source,
                },
            )
        }
        PlanOp::Title { plan, title } => {
            crate::tracker::ops::piece_writable(&plan)?;
            if !caller.may_write_into(plan.project) {
                return Err(WriteError::Refused(format!(
                    "{} is in another project: its title is that project's",
                    plan.id
                )));
            }
            entity::update(
                tx,
                plan.n,
                None,
                Changes {
                    title: Some(Some(title)),
                    ..Changes::default()
                },
            )?;
            entity::by_n(tx.sql(), plan.n)?
                .ok_or_else(|| WriteError::Refused(format!("no such plan: {}", plan.id)))
        }
        PlanOp::Mutations { plan, rows } => {
            crate::tracker::ops::piece_writable(&plan)?;
            if !caller.may_write_into(plan.project) {
                return Err(WriteError::Refused(format!(
                    "{} is in another project: its mutations are that project's",
                    plan.id
                )));
            }
            if plan.data.get("mutations") != Some(&rows) {
                entity::update(
                    tx,
                    plan.n,
                    None,
                    Changes {
                        data_patch: Some(serde_json::json!({ "mutations": rows })),
                        ..Changes::default()
                    },
                )?;
            }
            entity::by_n(tx.sql(), plan.n)?
                .ok_or_else(|| WriteError::Refused(format!("no such plan: {}", plan.id)))
        }
        PlanOp::Status { plan, word } => {
            if plan.status.as_deref() != Some(word.as_str()) {
                entity::update(
                    tx,
                    plan.n,
                    None,
                    Changes {
                        status: Some(Some(word)),
                        ..Changes::default()
                    },
                )?;
            }
            entity::by_n(tx.sql(), plan.n)?
                .ok_or_else(|| WriteError::Refused(format!("no such plan: {}", plan.id)))
        }
    }
}

/// The plan the file at PATH is: its head (kind `plan`, `data.records.file` PATH, live), the one answer to "which
/// entity is this plan file" (a job's plan, its budget's spec).  None while the file is not imported.
pub fn by_file(conn: &Connection, path: &str) -> Result<Option<Ent>, WriteError> {
    let n: Option<i64> = match conn.query_row(
        "select n from entity where kind = 'plan' and retired_tx is null \
         and json_extract(data, '$.records.file') = ?1 order by n limit 1",
        [path],
        |r| r.get(0),
    ) {
        Ok(n) => Some(n),
        Err(urdr::SqliteError::QueryReturnedNoRows) => None,
        Err(e) => return Err(e.into()),
    };
    match n {
        Some(n) => Ok(entity::by_n(conn, n)?),
        None => Ok(None),
    }
}
