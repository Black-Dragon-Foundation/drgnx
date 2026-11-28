//! The view watcher (`docs/develop/records.md`, "Who edits a view"): a changed view file is read and, in order,
//! 1. the hub's own render is ignored, and a checkout of an earlier render is no edit (the current one is written);
//! 2. a change an agent claimed (a shell command that touched the file) is not applied: a rule note, then the render;
//! 3. a text that does not parse (a status word that is none, a task heading removed) is refused, every problem named;
//! 4. a piece the user changed whose record changed since the last render keeps the record: the file's text becomes
//!    a `records-conflict` note on the piece;
//! 5. anything else is applied as the user, and every status change runs the tracker's notices.
//!
//! The view is rendered again after each outcome.  A deleted view is rendered again; its records stay.

use super::adopt::{self, ViewEntry, user_meta};
use super::render::{self, render_view};
use super::structure::{self, villa_of};
use super::{RecordKind, pieces, sync_bodies};
use crate::coord::fail;
use norn::scope::Caller;
use norn::store::CoordDb;
use saga::record::{self, ParseProblem};
use saga::view;
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use urdr::graph::entity;

/// How long an agent's claim on a view file holds.
pub const CLAIM_SECS: f64 = 120.0;

/// What the watcher made of a change to a view file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewOutcome {
    /// The bytes are the hub's last render.
    Ours,
    /// The bytes are an earlier render (a git checkout): the current one was written.
    Checkout,
    /// The user's edit, applied in this tx.
    AppliedAsUser(u64),
    /// An agent's change: not applied, noted.
    AgentRefused,
    /// A record changed since the last render and the user's edit of it: the record kept (the first such piece).
    Conflict(String),
    /// The text does not parse: nothing applied.
    Refused(Vec<ParseProblem>),
    /// The file was gone: rendered again.
    Deleted,
}

fn coord_err(e: norn::store::CoordError) -> villa::Error {
    villa_of(fail(e))
}

/// A note of KIND about the entity ID, the hub's.
async fn note(db: &CoordDb, id: &str, kind: &'static str, text: String) -> villa::Result<()> {
    let id = id.to_owned();
    db.write(user_meta("records:view"), move |tx| {
        if let Some(e) = entity::by_id(tx.sql(), &id)?.filter(|e| e.retired_tx.is_none()) {
            norn::tracker::ops::add_note(tx, &e, kind, &text)?;
        }
        Ok(())
    })
    .await
    .map_err(coord_err)
}

/// The agent that claimed the file at PATH within [`CLAIM_SECS`] (an edit event with `claim: true` naming it).
async fn claimed(db: &CoordDb, path: &Path) -> villa::Result<Option<String>> {
    let since = crate::clock::wall_secs() - CLAIM_SECS;
    let rows: Vec<(Option<String>, String)> = db
        .read(move |c| {
            let mut st = c.prepare(
                "select agent, data from event where kind = 'edit' and at >= ?1 \
                 and json_extract(data, '$.claim') = 1 order by id desc limit 200",
            )?;
            Ok(st
                .query_map([since], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<Vec<_>, _>>()?)
        })
        .await
        .map_err(coord_err)?;
    for (agent, data) in rows {
        let d: Value = serde_json::from_str(&data).unwrap_or_default();
        let root = PathBuf::from(d["root"].as_str().unwrap_or("/"));
        let names = d["paths"].as_array().cloned().unwrap_or_default();
        if names
            .iter()
            .filter_map(Value::as_str)
            .any(|p| root.join(p) == path)
        {
            return Ok(Some(agent.unwrap_or_else(|| "an agent".into())));
        }
    }
    Ok(None)
}

/// The view at PATH, as the graph lists it.
async fn view_at(db: &CoordDb, path: &Path) -> villa::Result<ViewEntry> {
    adopt::views(db)
        .await?
        .into_iter()
        .find(|v| v.path == path)
        .ok_or_else(|| villa::Error::invalid(format!("{} is no view", path.display())))
}

/// The view at PATH changed (or may have): the rules above, then the render.
pub async fn on_view_changed(db: &CoordDb, path: &Path) -> villa::Result<ViewOutcome> {
    let view = view_at(db, path).await?;
    let head = view.entity.clone();
    let shown = path.display().to_string();
    let Ok(text) = crate::fsio::read_to_string(path) else {
        render_view(db, &view).await?;
        note(
            db,
            &head,
            "rule",
            format!(
                "{shown} was deleted: written again from its records, which stay (a task is set to dropped, never deleted)"
            ),
        )
        .await?;
        return Ok(ViewOutcome::Deleted);
    };
    let kept = render::kept(db, path).await?;
    let digest = view::digest(&text);
    if kept.renders.first() == Some(&digest) {
        // the file is untouched: a record that changed since reaches it now (written only when its bytes differ)
        render_view(db, &view).await?;
        return Ok(ViewOutcome::Ours);
    }
    if kept.renders.contains(&digest) {
        render_view(db, &view).await?;
        return Ok(ViewOutcome::Checkout);
    }
    if let Some(agent) = claimed(db, path).await? {
        render_view(db, &view).await?;
        note(
            db,
            &head,
            "rule",
            format!(
                "{agent} changed the view {shown} with a command: not applied. Only the user edits a view by hand; \
                 an agent changes the records through the tools (task_write, plan_write, records_write)"
            ),
        )
        .await?;
        return Ok(ViewOutcome::AgentRefused);
    }
    let kind = structure::kind_by_path(path)
        .ok_or_else(|| villa::Error::invalid(format!("{shown} is no record file")))?;
    let live = pieces(db, path).await.map_err(villa_of)?;
    let mut problems = adopt::problems(kind, path, &text);
    if kind == RecordKind::Plans
        && let Ok(p) = record::parse_plan(&text, &shown)
    {
        for t in live.iter().filter(|t| t.kind == "task") {
            let Some(n) = t.data["number"].as_str() else {
                continue;
            };
            if !p.tasks.iter().any(|x| x.number == n) {
                problems.push(ParseProblem {
                    file: shown.clone(),
                    task: Some(n.to_owned()),
                    line: 1,
                    message: format!(
                        "the heading of task {n} is gone: a task is never deleted from its view; set its status to dropped"
                    ),
                });
            }
        }
    }
    if !problems.is_empty() {
        render_view(db, &view).await?;
        let why: Vec<String> = problems.iter().map(ToString::to_string).collect();
        note(
            db,
            &head,
            "rule",
            format!("the edit of {shown} was not applied: {}", why.join("; ")),
        )
        .await?;
        return Ok(ViewOutcome::Refused(problems));
    }
    // which pieces the edit changed, and which of those changed in the graph since the render too
    let ops = structure::ops_of(kind, path, &text, &live)?;
    let by_id: HashMap<&str, _> = live.iter().map(|p| (p.id.as_str(), p)).collect();
    let mut take = Vec::with_capacity(ops.len());
    let mut conflicts: Vec<(String, String)> = Vec::new();
    for op in &ops {
        let Some(p) = by_id.get(op.id.as_str()) else {
            take.push(true);
            continue;
        };
        let (ver, was) = kept
            .pieces
            .get(&p.id)
            .cloned()
            .unwrap_or_else(|| (p.ver, view::digest(&p.body)));
        let edited = view::digest(&op.body) != was;
        if edited && ver != p.ver {
            conflicts.push((p.id.clone(), op.body.clone()));
        }
        take.push(edited && ver == p.ver);
    }
    // the record's text for every piece the edit did not take: the graph's statuses written in first
    sync_bodies(db, path).await.map_err(villa_of)?;
    let now: HashMap<String, String> = pieces(db, path)
        .await
        .map_err(villa_of)?
        .into_iter()
        .map(|p| (p.id, p.body))
        .collect();
    let applied: String = ops
        .iter()
        .zip(&take)
        .map(|(op, t)| match (t, now.get(&op.id)) {
            (false, Some(b)) => b.clone(),
            _ => op.body.clone(),
        })
        .collect();
    let before: HashMap<i64, String> = live
        .iter()
        .filter(|p| p.kind == "task")
        .map(|p| (p.n, p.status.clone().unwrap_or_default()))
        .collect();
    let a = structure::apply_text_as(db, path, kind, &applied, user_meta("records:view")).await?;
    let after: Vec<(i64, String, String)> = pieces(db, path)
        .await
        .map_err(villa_of)?
        .into_iter()
        .filter_map(|p| {
            let old = before.get(&p.n)?;
            let new = p.status.unwrap_or_default();
            (*old != new).then(|| (p.n, old.clone(), new))
        })
        .collect();
    if !after.is_empty() {
        db.write(user_meta("records:view"), move |tx| {
            for (n, old, new) in &after {
                norn::tracker::notices::on_status_changed(tx, &Caller::user(), *n, old, new)?;
            }
            Ok(())
        })
        .await
        .map_err(coord_err)?;
    }
    for (id, body) in &conflicts {
        note(
            db,
            id,
            "records-conflict",
            format!(
                "The edit of {shown} was not applied to this record: it changed since the view was written, and the \
                 record's text stays. The edit's text:\n\n{body}"
            ),
        )
        .await?;
    }
    render_view(db, &view).await?;
    Ok(match conflicts.into_iter().next() {
        Some((id, _)) => ViewOutcome::Conflict(id),
        None => ViewOutcome::AppliedAsUser(a.tx.unwrap_or(0)),
    })
}

/// Every view against its last render, as at the hub's start (an edit made while it was down is applied then).
pub async fn reconcile_all(db: &CoordDb) -> villa::Result<Vec<(PathBuf, ViewOutcome)>> {
    let mut out = Vec::new();
    for v in adopt::views(db).await? {
        let o = on_view_changed(db, &v.path).await?;
        out.push((v.path, o));
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
