//! The tracker's operations, one function per op (Task 13; storage §6.3). Each runs in the caller's tx; [`super::op`]
//! adds the op's event. Times are the tx's (`tx.at()`).

use std::collections::BTreeSet;

use serde_json::{Value, json};
use urdr::graph::entity::{self, Changes, Ent, EntityNew, Home, Origin, Update};
use urdr::graph::link;
use urdr::graph::schema::SENTINEL;
use urdr::graph::{Class, Tx, WriteError};

use super::{
    CloseRule, LostHow, STATUSES, TaskAnswer, clean_labels, clean_text, clean_title, creator,
    from_a_file, is_parsed, is_ready, job_of, labels_of, live, new_id, of_a_job, refused,
    user_made, visible, writable_task, writable_task_with,
};
use super::{notices, tree};
use crate::grants;
use crate::kinds;
use crate::lifecycle::task::{self, Wrote};
use crate::lifecycle::{Reason, Refused};
use crate::scope::Caller;
use crate::write::notices::{Close, close_card};

/// What `Create` takes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NewTask {
    pub title: String,
    pub body: Option<String>,
    pub priority: Option<i64>,
    pub labels: Vec<String>,
    pub acceptance: Option<String>,
    pub parent: Option<String>,
}

/// What `Update` changes; `None` leaves a field alone.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Fields {
    pub title: Option<String>,
    pub body: Option<String>,
    pub priority: Option<i64>,
    pub acceptance: Option<String>,
    pub status: Option<String>,
}

const NEXT_CONFLICT: &str = "re-read with work op=task_get, then retry with ver";
const NEXT_LOST: &str = "stop work on this task; read your notices";

pub(super) fn done(e: &Ent, ver: i64, lease: Option<i64>) -> TaskAnswer {
    TaskAnswer::Done {
        id: e.id.clone(),
        title: e.title.clone().unwrap_or_default(),
        ver,
        lease,
        parts: Vec::new(),
    }
}

fn conflict(e: &Ent, ver: i64, changed_since: Vec<entity::FieldChange>) -> TaskAnswer {
    TaskAnswer::Conflict {
        id: e.id.clone(),
        ver,
        changed_since,
        next: format!("{NEXT_CONFLICT} {ver}"),
    }
}

/// Write CHANGES to E (with EXPECT a `ver` check): its new version, or the conflict answer.
pub(super) fn apply(
    tx: &mut Tx<'_>,
    e: &Ent,
    expect: Option<i64>,
    changes: Changes,
) -> Result<Result<i64, TaskAnswer>, WriteError> {
    match entity::update(tx, e.n, expect, changes)? {
        Update::Done { ver } => Ok(Ok(ver)),
        Update::Conflict { ver, changed_since } => Ok(Err(conflict(e, ver, changed_since))),
    }
}

/// E is still at VER (nothing written either way).
pub(super) fn check_ver(
    tx: &mut Tx<'_>,
    e: &Ent,
    ver: i64,
) -> Result<Option<TaskAnswer>, WriteError> {
    Ok(apply(tx, e, Some(ver), Changes::default())?.err())
}

/// E as it is now.
fn reload(tx: &Tx<'_>, e: &Ent) -> Result<Ent, WriteError> {
    entity::by_n(tx.sql(), e.n)?
        .ok_or_else(|| WriteError::Missing(format!("no such task: {}", e.id)))
}

/// The fence (storage §6.3): CALLER holds E's lease, LEASE is its epoch and it has not run out. `None` when it holds;
/// else the `lease_lost` answer.
fn fence(
    tx: &Tx<'_>,
    caller: &Caller,
    e: &Ent,
    lease: i64,
) -> Result<Option<TaskAnswer>, WriteError> {
    let holds = e.lease.holder.as_deref() == Some(caller.actor.as_str())
        && e.lease.epoch == lease
        && e.lease.until.is_some_and(|u| u > tx.at());
    if holds {
        return Ok(None);
    }
    // How the lease of epoch LEASE ended: recorded by the reassign or the claim that ended it; else it ran out (the
    // same epoch), or someone claimed after it.
    if let Some(end) = e
        .data
        .get("lease_end")
        .filter(|end| end.get("epoch").and_then(Value::as_i64) == Some(lease))
    {
        let how = match end.get("how").and_then(Value::as_str) {
            Some("reassign") => LostHow::Reassign,
            _ => LostHow::Reclaimed,
        };
        let note = match end.get("note").and_then(Value::as_str) {
            Some(id) => entity::by_id(tx.sql(), id)?.and_then(|n| n.body),
            None => None,
        };
        return Ok(Some(TaskAnswer::LeaseLost {
            by: end.get("by").and_then(Value::as_str).map(str::to_owned),
            how,
            tx: end.get("tx").and_then(Value::as_i64).unwrap_or(0),
            note,
            next: NEXT_LOST.into(),
        }));
    }
    let at = e.field_tx.get("lease").copied().unwrap_or(e.updated_tx);
    let (by, how) = if e.lease.epoch == lease {
        (None, LostHow::Expired)
    } else {
        (e.lease.holder.clone(), LostHow::Reclaimed)
    };
    Ok(Some(TaskAnswer::LeaseLost {
        by,
        how,
        tx: at,
        note: None,
        next: NEXT_LOST.into(),
    }))
}

/// A `note` about E (kind KIND: `progress`, `handoff`, `reassign`, `rule`),
/// linked `about` → E: its id. The text passes the secret check and the limit; an empty one makes nothing.
pub fn add_note(
    tx: &mut Tx<'_>,
    e: &Ent,
    kind: &str,
    text: &str,
) -> Result<Option<String>, WriteError> {
    let body = clean_text("note", text)?;
    if body.is_empty() {
        return Ok(None);
    }
    let id = new_id(tx, "note", e.project)?;
    let note = entity::create(
        tx,
        EntityNew {
            id: id.clone(),
            kind: "note".into(),
            home: Home::like(e),
            title: Some(runstav::text::one_line(&body, 80, false)),
            status: None,
            body: Some(body),
            priority: None,
            assignee: None,
            data: json!({ "kind": kind }),
            origin: Origin::Recorded,
            source: None,
        },
    )?;
    link::add(tx, note.n, "about", e.n, None, Origin::Recorded, None)?;
    Ok(Some(id))
}

/// The lifecycle event an `update`'s status S asks for, from E's state ([`crate::lifecycle::task`]): `None` when E
/// is in it already. `waiting`, `needs-input` and `blocked` name nothing to wait on, so an update cannot set them.
fn status_event(tx: &Tx<'_>, e: &Ent, s: &str) -> Result<Option<task::Event>, WriteError> {
    use task::{Close as As, Event as Ev, State as St};
    let from = task::of_ent(e).map_err(|c| WriteError::from(Refused::Corrupt(c)))?;
    if from.word() == s {
        return Ok(None);
    }
    let note = || reason(&format!("set {s}"), "set");
    Ok(Some(match s {
        "open" => match from {
            St::Claimed { .. } | St::Running { .. } => Ev::Release { note: note()? },
            St::Waiting { .. } => Ev::WaitCleared,
            St::NeedsInput { card } => Ev::Answered { card },
            St::InReview { .. } => Ev::Reassign {
                to: e.assignee.clone(),
                note: note()?,
            },
            _ => Ev::Reopen,
        },
        "running" => Ev::Start,
        "in-review" => Ev::Review,
        "done" => Ev::Close { as_: As::Done },
        "accepted" => Ev::Close { as_: As::Accepted },
        "parked" => Ev::Close { as_: As::Parked },
        "dropped" => Ev::Close {
            as_: As::Dropped(note()?),
        },
        "superseded" => {
            let by: String = tx.sql().query_row(
                &format!(
                    "select s.id from link l join entity s on s.n = l.src where l.kind = 'supersedes' \
                     and l.dst = ?1 and l.tx_to = {SENTINEL} order by l.tx_from desc limit 1"
                ),
                [e.n],
                |r| r.get(0),
            )?;
            Ev::Close {
                as_: As::Superseded { by },
            }
        }
        other => {
            return Err(refused(format!(
                "{other} is not set by an update: it says what the task waits on. Link its blocker \
                 (`work op=task_link` with kind=blocks), ask the user (work op=ask), or write `**Status:** blocked — <a task, \
                 a merge or the user>` in its plan"
            )));
        }
    }))
}

/// E's status changed (E is the row before): the tasks it frees hear of it ([`notices::on_status_changed`]).
fn status_changed(tx: &mut Tx<'_>, caller: &Caller, e: &Ent) -> Result<(), WriteError> {
    let new = reload(tx, e)?.status.unwrap_or_default();
    let old = e.status.clone().unwrap_or_default();
    notices::on_status_changed(tx, caller, e.n, &old, &new)
}

/// E after EVENT by CALLER with EXTRA in the same write ([`task::write`]): its version (a write without an expected
/// version never conflicts).
fn moved(
    tx: &mut Tx<'_>,
    e: &Ent,
    event: task::Event,
    caller: &Caller,
    extra: Changes,
) -> Result<i64, WriteError> {
    let now = tx.at();
    Ok(match task::write(tx, e, event, caller, extra, None, now)? {
        Wrote::Done { ver, .. } | Wrote::Conflict { ver, .. } => ver,
    })
}

/// Whether a record's piece E (a plan's head or a task) may be written: refused while its file is only imported,
/// not adopted ([`task::imported_not_adopted`]).
pub fn piece_writable(e: &Ent) -> Result<(), WriteError> {
    match task::imported_not_adopted(e) {
        Some(r) => Err(r.into()),
        None => Ok(()),
    }
}

/// `plans/write`'s change of a plan's task E, as the tx's writer: STATUS (with REASON) through the task's lifecycle
/// ([`task::write`]; `blocked` is the plan's `**Status:** blocked — REASON`) with CHANGES in the same write, else
/// CHANGES alone.  CHANGES never hold the status.  Refused for a task of a file only imported.
pub fn write_plan_task(
    tx: &mut Tx<'_>,
    e: &Ent,
    status: Option<&str>,
    reason: Option<&str>,
    changes: Changes,
) -> Result<(), WriteError> {
    task::writable(e)?;
    let caller = crate::lifecycle::caller_of(tx);
    let event = match status {
        Some(s) if e.status.as_deref() == Some(s) => None,
        Some("blocked") => Some(task::Event::Blocked {
            reason: reason.unwrap_or_default().to_owned(),
        }),
        Some(s) => status_event(tx, e, s)?,
        None => None,
    };
    match event {
        Some(ev) => {
            moved(tx, e, ev, &caller, changes)?;
            status_changed(tx, &caller, e)?;
        }
        None if changes != Changes::default() => {
            entity::update(tx, e.n, None, changes)?;
        }
        None => {}
    }
    Ok(())
}

/// The `parent_of` link from PARENT to CHILD, a task being born in this tx ([`task::born`]): the link writer's, with
/// a parsed parent admitted for its own new part only (an adopted mirror's or a graph plan; never a file only
/// imported).
pub(crate) fn link_birth(
    tx: &mut Tx<'_>,
    caller: &Caller,
    parent: &Ent,
    child: &Ent,
) -> Result<(), WriteError> {
    let (s, d, _) = ends(tx, caller, &parent.id, "parent_of", &child.id, Why::Birth)?;
    link::add(tx, s.n, "parent_of", d.n, None, Origin::Recorded, None)?;
    Ok(())
}

/// `plans/write`'s `blocks` of a plan's task: TASK waits on DEPS now, as the tx's writer.  The links it had and keeps
/// stay; the others end ([`unlink`]) and the new ones are made ([`link`]: a cycle refused, the notices sent).
pub fn write_plan_blocks(tx: &mut Tx<'_>, task: &Ent, deps: &[Ent]) -> Result<(), WriteError> {
    let caller = crate::lifecycle::caller_of(tx);
    let had: Vec<String> = {
        let mut stmt = tx.sql().prepare(
            "select s.id from link l join entity s on s.n = l.src where l.kind = 'blocks' and l.dst = ?1 \
             and l.tx_to = ?2",
        )?;
        stmt.query_map((task.n, SENTINEL), |r| r.get(0))?
            .collect::<Result<_, _>>()?
    };
    for old in had.iter().filter(|o| !deps.iter().any(|d| &d.id == *o)) {
        unlink(tx, &caller, old, "blocks", &task.id)?;
    }
    for d in deps.iter().filter(|d| !had.contains(&d.id)) {
        link(tx, &caller, &d.id, "blocks", &task.id)?;
    }
    Ok(())
}

/// TEXT (cut to [`super::REASON_MAX`]) as an event's reason; FALLBACK when it is empty.
fn reason(text: &str, fallback: &str) -> Result<Reason, WriteError> {
    let cut = runstav::text::cut(text, super::REASON_MAX).0;
    Ok(Reason::new(&cut).or_else(|_| Reason::new(fallback))?)
}

/// A required note.
fn need_note(text: &str, op: &str) -> Result<(), WriteError> {
    if text.trim().is_empty() {
        return Err(refused(format!(
            "{op} needs a note: what was done and what is left"
        )));
    }
    Ok(())
}

/// Who a task may be given to: nobody, the user, or an agent's id.
fn check_to(to: &Option<String>) -> Result<(), WriteError> {
    match to.as_deref() {
        None | Some("user") => Ok(()),
        Some(a) if crate::identity::plain_id(a) => Ok(()),
        Some(a) => Err(refused(format!(
            "{a:?} is not an agent's id (letters, digits and . _ : - only)"
        ))),
    }
}

/// CALLER's `session:<sid>` entity (made on first use), for the `works_on` link of a claim.
fn session_entity(tx: &mut Tx<'_>, caller: &Caller) -> Result<Option<i64>, WriteError> {
    let Some(sid) = caller.session.as_deref() else {
        return Ok(None);
    };
    // an outside agent has one record, which its writer made at its first call: the claim uses it
    if sid.starts_with("ext:")
        && let Some(n) = crate::write::agent_ids::record_of_process(tx.sql(), sid)
            .map_err(|e| WriteError::Sql(e.to_string()))?
    {
        return Ok(Some(n));
    }
    let id = format!("session:{sid}");
    if let Some(e) = entity::by_id(tx.sql(), &id)? {
        return Ok(e.retired_tx.is_none().then_some(e.n));
    }
    let e = entity::create(
        tx,
        EntityNew {
            id,
            kind: "session".into(),
            home: caller.home(),
            title: Some(sid.to_owned()),
            status: None,
            body: None,
            priority: None,
            assignee: None,
            data: json!({}),
            origin: Origin::Recorded,
            source: None,
        },
    )?;
    Ok(Some(e.n))
}

/// Why E cannot be claimed: its status, its open blockers, its open parts.
fn not_ready(tx: &Tx<'_>, e: &Ent) -> Result<WriteError, WriteError> {
    let status = e.status.as_deref().unwrap_or("");
    // a held task whose lease ran out is claimed like an open one
    if !matches!(status, "open" | "claimed" | "running") {
        return Ok(refused(format!(
            "{} is {status}, not open: only an open task is claimed",
            e.id
        )));
    }
    // a macro, so each statement reaches `prepare` as a literal
    macro_rules! ids {
        ($sql:literal) => {{
            let mut stmt = tx.sql().prepare($sql)?;
            let rows = stmt
                .query_map((e.n, SENTINEL), |r| r.get(0))?
                .collect::<Result<Vec<String>, _>>()?;
            rows
        }};
    }
    let blockers = ids!(
        "select b.id from link l join entity b on b.n = l.src where l.dst = ?1 and l.kind = 'blocks' \
         and l.tx_to = ?2 and b.retired_tx is null and coalesce(b.status, '') not in ('done', 'dropped', 'accepted', 'parked', 'superseded') order by b.n"
    );
    if !blockers.is_empty() {
        return Ok(refused(format!(
            "{} is not ready: blocked by {} (they finish first)",
            e.id,
            blockers.join(", ")
        )));
    }
    let parts = ids!(
        "select c.id from link l join entity c on c.n = l.dst where l.src = ?1 and l.kind = 'parent_of' \
         and l.tx_to = ?2 and c.retired_tx is null and coalesce(c.status, '') not in ('done', 'dropped', 'accepted', 'parked', 'superseded') order by c.n"
    );
    if !parts.is_empty() {
        return Ok(refused(format!(
            "{} is not ready: it waits for its parts {}",
            e.id,
            parts.join(", ")
        )));
    }
    Ok(refused(format!("{} is not ready", e.id)))
}

// ---------------------------------------------------------------------------------------------------------- the ops

/// `create`: a new open task in CALLER's project (a caller without one writes nothing), under PARENT when given.
pub fn create(tx: &mut Tx<'_>, caller: &Caller, t: NewTask) -> Result<TaskAnswer, WriteError> {
    let Some(project) = caller.project else {
        return Err(refused(
            "you have no project: tasks are made in the project (git repository) you work in",
        ));
    };
    let title = clean_title(&t.title)?;
    let body = t
        .body
        .as_deref()
        .map(|b| clean_text("body", b))
        .transpose()?;
    let acceptance = t
        .acceptance
        .as_deref()
        .map(|a| clean_text("acceptance", a))
        .transpose()?;
    let labels = clean_labels(&t.labels)?;
    let parent = match &t.parent {
        Some(p) => Some(writable_task(tx, caller, p, false, &["create"])?),
        None => None,
    };
    let mut data = json!({});
    if !labels.is_empty() {
        data["labels"] = json!(labels);
    }
    if let Some(a) = &acceptance {
        data["acceptance"] = json!(a);
    }
    let id = new_id(tx, "task", Some(project))?;
    let under = parent.clone();
    let (e, _) = task::born(
        tx,
        task::Birth {
            id,
            home: Home::project(project),
            title: Some(title),
            body,
            priority: t.priority,
            data,
            parent,
            source: None,
            from: task::BirthFrom::Tracker,
        },
        caller,
    )?;
    if let Some(p) = under {
        notices::changed(tx, caller, &p, &["parts"], None, None)?;
    }
    Ok(done(&e, e.ver, None))
}

/// Whether a task has replaced E: a live `supersedes` link ends at it (`superseded` needs one).
pub(crate) fn replaced(tx: &Tx<'_>, e: &Ent) -> Result<bool, WriteError> {
    super::replaced_by_link(tx.sql(), e.n)
}

/// `update`: fields of task ID at VER. The user's rules on a user-made task (answer 4, call 17); a status change
/// while another holds the lease is refused.
pub fn update(
    tx: &mut Tx<'_>,
    caller: &Caller,
    closes: &CloseRule,
    id: &str,
    ver: i64,
    f: Fields,
) -> Result<TaskAnswer, WriteError> {
    let mut needs: Vec<String> = Vec::new();
    for (set, op) in [
        (f.title.is_some(), "update.title"),
        (f.body.is_some(), "update.body"),
        (f.acceptance.is_some(), "update.acceptance"),
        (f.priority.is_some(), "update.priority"),
    ] {
        if set {
            needs.push(op.into());
        }
    }
    if let Some(s) = &f.status {
        needs.push(format!("status.{s}"));
    }
    let needs: Vec<&str> = needs.iter().map(String::as_str).collect();
    let e = writable_task_with(tx, caller, closes, id, false, &needs)?;
    let now = tx.at();
    let agent = caller.class != Class::User;
    let users = agent && user_made(tx, &e)?;
    let grant = users && grants::may_edit_user_task(tx.sql(), caller, e.n, now)?;
    // a `task-write` grant for an operation lifts the user's-task rule for that operation only
    let written = |op: &str| grants::may_write_task(tx.sql(), caller, closes, e.n, &[op], now);
    for (set, op) in [
        (f.title.is_some(), "update.title"),
        (f.body.is_some(), "update.body"),
        (f.acceptance.is_some(), "update.acceptance"),
    ] {
        if users && set && !grant && !written(op)? {
            return Err(refused(format!(
                "{id} is the user's task: its title, body and acceptance change only with the user's permission; add a note instead"
            )));
        }
    }
    let mut propose = false;
    if let Some(s) = f.status.as_deref() {
        if !STATUSES.contains(&s) {
            return Err(refused(format!(
                "{s:?} is not a status to set: one of {} (claim a task to work on it; ready is computed)",
                STATUSES.join(", ")
            )));
        }
        if live(&e, now) && e.lease.holder.as_deref() != Some(caller.actor.as_str()) {
            return Err(refused(format!(
                "{id} is claimed by {}: only the holder changes its status (or reassign it, with a note)",
                e.lease.holder.as_deref().unwrap_or("someone")
            )));
        }
        if agent && s == "parked" {
            // never grantable: [`grants::op_ok`] refuses `status.parked`
            return Err(refused(
                "parked is the user's own choice: agents never defer (set blocked, or add a note)",
            ));
        }
        if s == "superseded" && !replaced(tx, &e)? {
            return Err(refused(format!(
                "{id} is replaced by another task: link that task first (link REPLACEMENT supersedes {id}), then set superseded"
            )));
        }
        if users {
            if s == "dropped" && !written("status.dropped")? {
                return Err(refused(format!(
                    "{id} is the user's task: only the user drops it"
                )));
            }
            let written_status = written(&format!("status.{s}"))?;
            if s == "done" && !grant && !written_status {
                return Err(refused(format!(
                    "the user closes this task; set it in-review (or complete it) and the user will close it ({id})"
                )));
            }
            if !grant && !written_status && s != "in-review" {
                return Err(refused(format!(
                    "{id} is the user's task: without the user's permission an agent sets only in-review"
                )));
            }
            propose = s == "done" && closes.only_user_closes();
        }
    }
    let title = f.title.as_deref().map(clean_title).transpose()?;
    let body = f
        .body
        .as_deref()
        .map(|b| clean_text("body", b))
        .transpose()?;
    let acceptance = f
        .acceptance
        .as_deref()
        .map(|a| clean_text("acceptance", a))
        .transpose()?;
    let status = if propose { None } else { f.status.clone() };
    let event = match status.as_deref() {
        Some(s) => status_event(tx, &e, s)?,
        None => None,
    };
    let mut fields: Vec<&str> = Vec::new();
    let mut changes = Changes::default();
    if let Some(t) = title {
        changes.title = Some(Some(t));
        fields.push("title");
    }
    if let Some(b) = body {
        changes.body = Some(Some(b));
        fields.push("body");
    }
    if let Some(p) = f.priority {
        changes.priority = Some(Some(p));
        fields.push("priority");
    }
    if let Some(a) = acceptance {
        changes.data_patch = Some(json!({ "acceptance": a }));
        fields.push("acceptance");
    }
    let ver = match event {
        Some(ev) => {
            fields.push("status");
            match task::write(tx, &e, ev, caller, changes, Some(ver), now)? {
                Wrote::Done { ver, .. } => ver,
                Wrote::Conflict { ver, changed_since } => {
                    return Ok(conflict(&e, ver, changed_since));
                }
            }
        }
        None => match apply(tx, &e, Some(ver), changes)? {
            Ok(v) => v,
            Err(c) => return Ok(c),
        },
    };
    if !fields.is_empty() {
        notices::changed(tx, caller, &e, &fields, None, None)?;
    }
    if fields.contains(&"status") {
        status_changed(tx, caller, &e)?;
    }
    if propose {
        return propose_close(tx, caller, &reload(tx, &e)?, None);
    }
    Ok(done(&e, ver, None))
}

/// "Only I close my tasks" (call 17): a close card (or the open one, merged) and a notice to the user; the task
/// itself is not changed.
fn propose_close(
    tx: &mut Tx<'_>,
    caller: &Caller,
    e: &Ent,
    note: Option<&str>,
) -> Result<TaskAnswer, WriteError> {
    let now = tx.at();
    let card = close_card(
        tx,
        Close {
            entity: e.n,
            task: &e.id,
            title: e.title.as_deref().unwrap_or(""),
            ver: e.ver,
            by: &caller.actor,
            note,
        },
        now,
    )?;
    notices::tell(
        tx,
        caller,
        e,
        "user",
        &["status"],
        note,
        Some("close proposed"),
    )?;
    Ok(TaskAnswer::Proposed { card })
}

/// The user accepts a close card (call 17, Urdr Task 15b): task ID done if it is still at VER (the proposal's), the
/// proposer's lease ended with it; else the conflict, nothing written.
pub fn accept_close(
    tx: &mut Tx<'_>,
    caller: &Caller,
    id: &str,
    ver: i64,
) -> Result<TaskAnswer, WriteError> {
    if caller.class != Class::User {
        return Err(refused("only the user accepts a close"));
    }
    let e = writable_task(tx, caller, id, false, &[])?;
    let close = task::Event::Close {
        as_: task::Close::Done,
    };
    let now = tx.at();
    let ver = match task::write(tx, &e, close, caller, Changes::default(), Some(ver), now)? {
        Wrote::Done { ver, .. } => ver,
        Wrote::Conflict { ver, changed_since } => return Ok(conflict(&e, ver, changed_since)),
    };
    notices::changed(tx, caller, &e, &["status"], None, None)?;
    status_changed(tx, caller, &e)?;
    Ok(done(&e, ver, None))
}

/// `claim`: a ready task, or one whose lease ran out, becomes CALLER's (lease epoch + 1, 15 minutes, status
/// `claimed`, assignee CALLER, a `works_on` link from its session).
pub fn claim(tx: &mut Tx<'_>, caller: &Caller, id: &str) -> Result<TaskAnswer, WriteError> {
    let e = writable_task(tx, caller, id, false, &["claim"])?;
    let now = tx.at();
    if live(&e, now) {
        let holder = e.lease.holder.as_deref().unwrap_or("");
        return Err(if holder == caller.actor {
            refused(format!(
                "you hold {id} already (lease {}): heartbeat to keep it",
                e.lease.epoch
            ))
        } else {
            refused(format!(
                "{id} is claimed by {holder}: reassign it (with a note) to take it over"
            ))
        });
    }
    let expired = e.lease.holder.is_some();
    // the one readiness check, whether the task was open or its lease ran out (C6)
    if !is_ready(tx.sql(), e.n, now)? {
        return Err(not_ready(tx, &e)?);
    }
    let epoch = e.lease.epoch + 1;
    let ver = moved(tx, &e, task::Event::Claim, caller, Changes::default())?;
    if let Some(s) = session_entity(tx, caller)? {
        link::add(tx, s, "works_on", e.n, None, Origin::Recorded, None)?;
    }
    let says = expired.then_some("lease lost");
    notices::changed(tx, caller, &e, &["status", "assignee"], None, says)?;
    Ok(done(&e, ver, Some(epoch)))
}

/// `heartbeat`: the holder's lease runs 15 minutes from now.
pub fn heartbeat(
    tx: &mut Tx<'_>,
    caller: &Caller,
    id: &str,
    lease: i64,
) -> Result<TaskAnswer, WriteError> {
    let e = writable_task(tx, caller, id, false, &["claim"])?;
    if let Some(lost) = fence(tx, caller, &e, lease)? {
        return Ok(lost);
    }
    let ver = moved(tx, &e, task::Event::Heartbeat, caller, Changes::default())?;
    Ok(done(&e, ver, Some(lease)))
}

/// `release`: the holder gives the task back (status `open`, no holder), with a note.
pub fn release(
    tx: &mut Tx<'_>,
    caller: &Caller,
    id: &str,
    lease: i64,
    note: Option<&str>,
) -> Result<TaskAnswer, WriteError> {
    let e = writable_task(tx, caller, id, false, &["claim"])?;
    if let Some(lost) = fence(tx, caller, &e, lease)? {
        return Ok(lost);
    }
    let why = reason(note.unwrap_or(""), "released")?;
    let note = match note {
        Some(t) => add_note(tx, &e, "progress", t)?,
        None => None,
    };
    let ver = moved(
        tx,
        &e,
        task::Event::Release { note: why },
        caller,
        Changes::default(),
    )?;
    notices::changed(tx, caller, &e, &["status"], note.as_deref(), None)?;
    status_changed(tx, caller, &e)?;
    Ok(done(&e, ver, None))
}

/// `handoff`: the holder gives the task to TO (an agent, the user or nobody), status `open`, with a `handoff` note.
pub fn handoff(
    tx: &mut Tx<'_>,
    caller: &Caller,
    id: &str,
    lease: i64,
    to: Option<String>,
    note: &str,
) -> Result<TaskAnswer, WriteError> {
    let e = writable_task(tx, caller, id, false, &["claim"])?;
    if let Some(lost) = fence(tx, caller, &e, lease)? {
        return Ok(lost);
    }
    need_note(note, "a handoff")?;
    check_to(&to)?;
    let why = reason(note, "handed off")?;
    let note = add_note(tx, &e, "handoff", note)?;
    let ver = moved(
        tx,
        &e,
        task::Event::Handoff { to, note: why },
        caller,
        Changes::default(),
    )?;
    notices::changed(
        tx,
        caller,
        &e,
        &["status", "assignee"],
        note.as_deref(),
        None,
    )?;
    Ok(done(&e, ver, None))
}

/// `reassign`: anyone in the project ends the lease (epoch + 1, no holder), gives the task to TO and sets it `open`;
/// the note is required and the old holder's next holder op answers `lease_lost` with it.
pub fn reassign(
    tx: &mut Tx<'_>,
    caller: &Caller,
    id: &str,
    ver: i64,
    to: Option<String>,
    note: &str,
) -> Result<TaskAnswer, WriteError> {
    let e = writable_task(tx, caller, id, false, &["claim"])?;
    need_note(note, "a reassign")?;
    check_to(&to)?;
    if let Some(c) = check_ver(tx, &e, ver)? {
        return Ok(c);
    }
    let why = reason(note, "reassigned")?;
    let note = add_note(tx, &e, "reassign", note)?;
    let mut changes = Changes::default();
    if e.lease.holder.is_some() {
        changes.data_patch = Some(json!({"lease_end": {
            "epoch": e.lease.epoch, "how": "reassign", "by": caller.actor, "tx": tx.id(), "note": note,
        }}));
    }
    let ver = moved(
        tx,
        &e,
        task::Event::Reassign { to, note: why },
        caller,
        changes,
    )?;
    status_changed(tx, caller, &e)?;
    let says = e.lease.holder.is_some().then_some("lease lost");
    notices::changed(
        tx,
        caller,
        &e,
        &["status", "assignee"],
        note.as_deref(),
        says,
    )?;
    Ok(done(&e, ver, None))
}

/// `split`: PARTS become tasks (`split_from` the original; project, labels and priority inherited). `children`
/// (default) adds `parent_of`, so the original waits for its parts; `replace` drops the original with `duplicates`
/// links.
pub fn split(
    tx: &mut Tx<'_>,
    caller: &Caller,
    id: &str,
    ver: i64,
    parts: &[String],
    mode: Option<&str>,
) -> Result<TaskAnswer, WriteError> {
    let e = writable_task(tx, caller, id, false, &["split"])?;
    let replace = match mode.unwrap_or("children") {
        "children" => false,
        "replace" => true,
        m => {
            return Err(refused(format!(
                "{m:?} is not a split mode: children or replace"
            )));
        }
    };
    if parts.is_empty() {
        return Err(refused("a split needs its parts' titles"));
    }
    let titles = parts
        .iter()
        .map(|p| clean_title(p))
        .collect::<Result<Vec<_>, _>>()?;
    let now = tx.at();
    if replace {
        if caller.class != Class::User && user_made(tx, &e)? {
            return Err(refused(format!(
                "{id} is the user's task: only the user drops it (split it into children instead)"
            )));
        }
        if live(&e, now) && e.lease.holder.as_deref() != Some(caller.actor.as_str()) {
            return Err(refused(format!(
                "{id} is claimed by {}: only the holder replaces it (or reassign it, with a note)",
                e.lease.holder.as_deref().unwrap_or("someone")
            )));
        }
    }
    if let Some(c) = check_ver(tx, &e, ver)? {
        return Ok(c);
    }
    let labels = labels_of(&e);
    let mut made = Vec::with_capacity(titles.len());
    for title in titles {
        let mut data = json!({});
        if !labels.is_empty() {
            data["labels"] = json!(labels);
        }
        let part_id = new_id(tx, "task", e.project)?;
        // a part of the split (children) is born under it; a replacement duplicates it
        let (part, _) = task::born(
            tx,
            task::Birth {
                id: part_id,
                home: Home::like(&e),
                title: Some(title),
                body: None,
                priority: e.priority,
                data,
                parent: (!replace).then(|| e.clone()),
                source: None,
                from: task::BirthFrom::Tracker,
            },
            caller,
        )?;
        link::add(tx, part.n, "split_from", e.n, None, Origin::Recorded, None)?;
        if replace {
            link::add(tx, e.n, "duplicates", part.n, None, Origin::Recorded, None)?;
        }
        made.push(part.id);
    }
    let mut ver = ver;
    if replace {
        ver = moved(
            tx,
            &e,
            task::Event::Split {
                parts: made.clone(),
            },
            caller,
            Changes::default(),
        )?;
        notices::changed(tx, caller, &e, &["status", "parts"], None, None)?;
        status_changed(tx, caller, &e)?;
    } else {
        notices::changed(tx, caller, &e, &["parts"], None, None)?;
    }
    Ok(TaskAnswer::Done {
        id: e.id.clone(),
        title: e.title.clone().unwrap_or_default(),
        ver,
        lease: None,
        parts: made,
    })
}

/// `complete`: the holder is done. An agent-made task goes `in-review` (the user's own completion: `done`); a
/// user-made one `done` with the user's grant (or a close card while "only I close my tasks" is on), `in-review`
/// without it. The task's maker hears of it.
pub fn complete(
    tx: &mut Tx<'_>,
    caller: &Caller,
    closes: &CloseRule,
    id: &str,
    lease: i64,
    note: Option<&str>,
) -> Result<TaskAnswer, WriteError> {
    let e = writable_task_with(tx, caller, closes, id, false, &["status.in-review"])?;
    if let Some(lost) = fence(tx, caller, &e, lease)? {
        return Ok(lost);
    }
    let now = tx.at();
    let status = if grants::may_write_task(tx.sql(), caller, closes, e.n, &["status.done"], now)? {
        "done"
    } else if user_made(tx, &e)? {
        if grants::may_edit_user_task(tx.sql(), caller, e.n, now)? {
            if closes.only_user_closes() {
                let note = match note {
                    Some(t) => add_note(tx, &e, "progress", t)?,
                    None => None,
                };
                return propose_close(tx, caller, &e, note.as_deref());
            }
            "done"
        } else {
            "in-review"
        }
    } else {
        "in-review"
    };
    let note = match note {
        Some(t) => add_note(tx, &e, "progress", t)?,
        None => None,
    };
    // an agent's complete is a review; done (the user's own, or by a grant) closes it
    let event = if status == "done" && caller.class != Class::User {
        task::Event::Close {
            as_: task::Close::Done,
        }
    } else {
        task::Event::Complete
    };
    let ver = moved(tx, &e, event, caller, Changes::default())?;
    notices::changed(tx, caller, &e, &["status"], note.as_deref(), None)?;
    if let Some(maker) = creator(tx, &e)? {
        notices::tell(tx, caller, &e, &maker, &["status"], note.as_deref(), None)?;
    }
    status_changed(tx, caller, &e)?;
    Ok(done(&e, ver, None))
}

/// `note`: a progress note about task ID (the user's door; an empty text writes nothing).
pub fn note(
    tx: &mut Tx<'_>,
    caller: &Caller,
    id: &str,
    text: &str,
) -> Result<TaskAnswer, WriteError> {
    let e = writable_task(tx, caller, id, false, &["note"])?;
    let note = add_note(tx, &e, "progress", text)?;
    notices::changed(tx, caller, &e, &["notes"], note.as_deref(), None)?;
    Ok(done(&e, e.ver, None))
}

/// `label`: add and remove labels (idempotent, never a whole-list replace; no `ver`).
pub fn label(
    tx: &mut Tx<'_>,
    caller: &Caller,
    id: &str,
    add: &[String],
    remove: &[String],
) -> Result<TaskAnswer, WriteError> {
    let e = writable_task(tx, caller, id, false, &["update.labels"])?;
    let add = clean_labels(add)?;
    let remove = clean_labels(remove)?;
    let mut labels = labels_of(&e);
    labels.retain(|l| !remove.contains(l));
    for l in add {
        if !labels.contains(&l) {
            labels.push(l);
        }
    }
    if labels == labels_of(&e) {
        return Ok(done(&e, e.ver, None));
    }
    let patch = if labels.is_empty() {
        json!({ "labels": null })
    } else {
        json!({ "labels": labels })
    };
    let changes = Changes {
        data_patch: Some(patch),
        ..Changes::default()
    };
    let ver = apply(tx, &e, None, changes)?.unwrap_or(e.ver);
    notices::changed(tx, caller, &e, &["labels"], None, None)?;
    Ok(done(&e, ver, None))
}

/// Why a link is made ([`ends`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Why {
    /// A link op of the tracker (`link`, `unlink`, a wait, plans/write's blocks).
    Op,
    /// A task's birth ([`task::born`], through [`link_birth`] only): `parent_of` from its parent to it, the child made
    /// in this tx.  It admits a parsed parent (a plan, a file's task) for its own new part, never one of a file only
    /// imported; the birth's door checked the caller's scope.
    Birth,
}

/// The two ends of a link: SRC (CALLER's to change: in its project, not parsed, no job's task) and DST (in scope;
/// for a link that changes readiness, in CALLER's project, not parsed and no job's task).  A [`Why::Birth`] link
/// admits a parsed SRC only as `parent_of` to a DST born in this tx.
pub(super) fn ends(
    tx: &Tx<'_>,
    caller: &Caller,
    src: &str,
    kind: &str,
    dst: &str,
    why: Why,
) -> Result<(Ent, Ent, &'static kinds::LinkKind), WriteError> {
    let Some(lk) = kinds::link_kind(kind) else {
        let names: Vec<&str> = kinds::LINKS.iter().map(|l| l.name).collect();
        return Err(refused(format!(
            "{kind:?} is not a link kind: one of {}",
            names.join(", ")
        )));
    };
    // an adopted file's tasks are records the file only mirrors: they link like tracker tasks (wait points across
    // plans); an imported file's, not adopted, are read-only
    let view = |e: &Ent| e.kind == "task" && e.data["records"]["mirror"] == json!(true);
    let birth = why == Why::Birth;
    // a birth's ends are the entities its door already holds (and checked the scope of)
    let end = |id: &str| -> Result<(Ent, bool), WriteError> {
        if birth {
            let e = entity::by_id(tx.sql(), id)?
                .filter(|e| e.retired_tx.is_none())
                .ok_or_else(|| WriteError::Missing(format!("no such entity: {id}")))?;
            Ok((e, true))
        } else {
            visible(tx, caller, id, "entity")
        }
    };
    // the child of a birth's `parent_of`, born in this tx
    let own_part = |d: &Ent| birth && kind == "parent_of" && d.created_tx == tx.id();
    let (s, full) = end(src)?;
    if let Some(r) = crate::lifecycle::task::imported_not_adopted(&s) {
        return Err(r.into());
    }
    if is_parsed(&s) && !view(&s) && !(birth && own_part(&end(dst)?.0)) {
        return Err(from_a_file(&s, full));
    }
    if let Some(job) = job_of(&s) {
        return Err(of_a_job(&job));
    }
    if !birth
        && !caller.may_write_into(s.project)
        && !(s.kind == "task"
            && grants::may_write_task(
                tx.sql(),
                caller,
                &CloseRule::default(),
                s.n,
                &["link"],
                tx.at(),
            )?)
    {
        return Err(refused(format!(
            "{src} is in another project: a read grant opens reading only; link from a task of your project, or ask the user for a write grant"
        )));
    }
    let (d, full) = end(dst)?;
    if lk.affects_ready {
        if is_parsed(&d) && !view(&d) && !own_part(&d) {
            return Err(from_a_file(&d, full));
        }
        if let Some(job) = job_of(&d) {
            return Err(of_a_job(&job));
        }
        if !birth && !caller.may_write_into(d.project) {
            return Err(refused(format!(
                "a {kind} link changes what is ready in {dst}'s project, and writes into another project are not \
                 grantable; link with relates instead"
            )));
        }
        if s.n == d.n {
            return Err(refused(format!("a task cannot {kind} itself")));
        }
    }
    if !kinds::link_allowed(kind, &s.kind, &d.kind) {
        return Err(refused(format!(
            "a {kind} link joins {} to {}, not a {} to a {}",
            lk.from.join("/"),
            lk.to.join("/"),
            s.kind,
            d.kind
        )));
    }
    Ok((s, d, lk))
}

/// The path DST → … → SRC over current `blocks` links, if there is one (adding SRC blocks DST would close it): a
/// breadth-first walk of at most 10,000 tasks.
fn blocks_path(tx: &Tx<'_>, src: i64, dst: i64) -> Result<Option<Vec<i64>>, WriteError> {
    const MAX: usize = 10_000;
    let mut parent: std::collections::HashMap<i64, i64> = std::collections::HashMap::new();
    let mut frontier = vec![dst];
    parent.insert(dst, dst);
    let mut stmt = tx
        .sql()
        .prepare("select dst from link where src = ?1 and kind = 'blocks' and tx_to = ?2")?;
    while !frontier.is_empty() {
        let mut next = Vec::new();
        for n in frontier {
            let outs: Vec<i64> = stmt
                .query_map((n, SENTINEL), |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            for m in outs {
                if parent.contains_key(&m) {
                    continue;
                }
                parent.insert(m, n);
                if m == src {
                    let mut path = vec![m];
                    let mut at = m;
                    while at != dst {
                        at = parent[&at];
                        path.push(at);
                    }
                    path.reverse();
                    return Ok(Some(path));
                }
                if parent.len() > MAX {
                    return Err(refused(
                        "too many tasks to check this blocks link for a cycle",
                    ));
                }
                next.push(m);
            }
        }
        frontier = next;
    }
    Ok(None)
}

/// `link`: SRC KIND DST (`norn::kinds`' ends); a `blocks` cycle is refused with its path.
pub fn link(
    tx: &mut Tx<'_>,
    caller: &Caller,
    src: &str,
    kind: &str,
    dst: &str,
) -> Result<TaskAnswer, WriteError> {
    let (s, d, _) = ends(tx, caller, src, kind, dst, Why::Op)?;
    if kind == "blocks" {
        no_cycle(tx, &s, &d)?;
    }
    if kind == "parent_of" {
        tree::one_parent(tx, &s, &d)?;
        tree::no_circle(tx, &s, &d)?;
    }
    let reached = reach_before(tx, caller, kind, &d)?;
    let added = link::add(tx, s.n, kind, d.n, None, Origin::Recorded, None)?;
    no_new_reach(tx, &d, reached)?;
    if !added.existed {
        notices::changed(tx, caller, &s, &["links"], None, None)?;
        if d.kind == "task" {
            notices::changed(tx, caller, &d, &["links"], None, None)?;
        }
    }
    Ok(done(&s, s.ver, None))
}

pub(super) const BRANCH_TOO_LARGE: &str =
    "too many tasks below to check that no grant gains one: ask the user to change this link";

/// What the grants reach below DST before a parent link of CALLER's changes: nothing to keep for the user or for
/// another kind of link.
fn reach_before(
    tx: &Tx<'_>,
    caller: &Caller,
    kind: &str,
    dst: &Ent,
) -> Result<Option<BTreeSet<(i64, i64)>>, WriteError> {
    if kind != "parent_of" || caller.class == Class::User {
        return Ok(None);
    }
    grants::branch_reach(tx.sql(), dst.n, tx.at())?
        .map(Some)
        .ok_or_else(|| refused(BRANCH_TOO_LARGE))
}

/// Refused when the change made a grant reach a task below DST that it did not reach BEFORE: a grant is the user's
/// word about the tasks under a parent, so only the user puts a task there.
pub(super) fn no_new_reach(
    tx: &Tx<'_>,
    dst: &Ent,
    before: Option<BTreeSet<(i64, i64)>>,
) -> Result<(), WriteError> {
    let Some(before) = before else {
        return Ok(());
    };
    let after =
        grants::branch_reach(tx.sql(), dst.n, tx.at())?.ok_or_else(|| refused(BRANCH_TOO_LARGE))?;
    if after.is_subset(&before) {
        return Ok(());
    }
    Err(refused(format!(
        "this would put {} under a task that a task-write grant covers: only the user does that; ask the user",
        dst.id
    )))
}

/// Refused when S blocks D would close a `blocks` cycle (the refusal names its path).
fn no_cycle(tx: &Tx<'_>, s: &Ent, d: &Ent) -> Result<(), WriteError> {
    let Some(path) = blocks_path(tx, s.n, d.n)? else {
        return Ok(());
    };
    let mut ids = vec![s.id.clone()];
    for n in path {
        ids.push(
            entity::by_n(tx.sql(), n)?
                .map(|e| e.id)
                .unwrap_or_else(|| n.to_string()),
        );
    }
    Err(refused(format!(
        "this would make a blocks cycle: {}",
        ids.join(" → ")
    )))
}

/// `link kind=blocks` with a wait: SRC blocks DST until WAIT, in or across plans (a link already there takes the new
/// wait).
pub fn wait_link(
    tx: &mut Tx<'_>,
    caller: &Caller,
    src: &str,
    dst: &str,
    wait: &super::Wait,
) -> Result<TaskAnswer, WriteError> {
    let (s, d, _) = ends(tx, caller, src, "blocks", dst, Why::Op)?;
    no_cycle(tx, &s, &d)?;
    let want = wait.data();
    let had: Option<Option<String>> = super::opt(tx.sql().query_row(
        "select data from link where src = ?1 and kind = 'blocks' and dst = ?2 and tx_to = ?3",
        (s.n, d.n, SENTINEL),
        |r| r.get(0),
    ))?;
    let same = had
        .as_ref()
        .and_then(|t| t.as_deref())
        .and_then(|t| serde_json::from_str::<Value>(t).ok())
        .is_some_and(|v| v == want);
    if same {
        return Ok(done(&s, s.ver, None));
    }
    if had.is_some() {
        link::retire(tx, s.n, "blocks", d.n)?;
    }
    link::add(tx, s.n, "blocks", d.n, Some(want), Origin::Recorded, None)?;
    notices::changed(tx, caller, &s, &["links"], None, None)?;
    notices::changed(tx, caller, &d, &["links"], None, None)?;
    Ok(done(&s, s.ver, None))
}

/// `unlink`: retire SRC KIND DST; a `blocks` gone tells the dependent's assignee when it is ready now.
pub fn unlink(
    tx: &mut Tx<'_>,
    caller: &Caller,
    src: &str,
    kind: &str,
    dst: &str,
) -> Result<TaskAnswer, WriteError> {
    let (s, d, _) = ends(tx, caller, src, kind, dst, Why::Op)?;
    let reached = reach_before(tx, caller, kind, &d)?;
    let retired = link::retire(tx, s.n, kind, d.n)?;
    no_new_reach(tx, &d, reached)?;
    if retired {
        notices::changed(tx, caller, &s, &["links"], None, None)?;
        if d.kind == "task" {
            let says =
                (kind == "blocks" && is_ready(tx.sql(), d.n, tx.at())?).then_some("now ready");
            notices::changed(tx, caller, &d, &["links"], None, says)?;
        }
    }
    Ok(done(&s, s.ver, None))
}

/// `tools` (call 16, user class only): set or clear a task's `data.tracker_tools`, on tracker and job tasks.
pub fn tools(
    tx: &mut Tx<'_>,
    caller: &Caller,
    id: &str,
    tracker: Option<bool>,
) -> Result<TaskAnswer, WriteError> {
    if caller.class != Class::User {
        return Err(refused("only the user sets a task's tools"));
    }
    let e = writable_task(tx, caller, id, true, &[])?;
    let changes = Changes {
        data_patch: Some(json!({ "tracker_tools": tracker })),
        ..Changes::default()
    };
    let ver = apply(tx, &e, None, changes)?.unwrap_or(e.ver);
    Ok(done(&e, ver, None))
}
