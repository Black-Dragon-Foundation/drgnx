//! The tree of the tasks (`parent_of`): one parent, no circle, no limit of depth, the move of several tasks, the change
//! of several fields of several tasks, and the free type of a task.  A circle or a second parent that is in the store
//! already does no harm: each walk remembers where it was, and the oldest link counts.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use urdr::Connection;
use urdr::graph::entity::{self, Changes, Ent, Origin};
use urdr::graph::link;
use urdr::graph::schema::SENTINEL;
use urdr::graph::{Class, Tx, WriteError};

use super::ops::{self, Why};
use super::{CLOSED, CloseRule, TaskAnswer, labels_of, no_secret, notices, refused, writable_task};
use crate::grants;
use crate::scope::Caller;

/// The most tasks one `move` or `set` takes.
pub const MANY_MAX: usize = 500;

/// The longest type of a task, in characters.
pub const TYPE_MAX: usize = 32;

/// One task of a `move`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MoveOne {
    pub id: String,
    /// The new parent; none: to the top.
    pub parent: Option<String>,
    /// The parent that the caller saw (empty: at the top).  Another one now: refused.
    pub from: Option<String>,
}

/// One task of a `set`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SetItem {
    pub id: String,
    /// The version that the caller read.
    pub ver: i64,
    /// Empty: no type.
    pub word: Option<String>,
    pub priority: Option<i64>,
    pub add: Vec<String>,
    pub remove: Vec<String>,
    pub title: Option<String>,
    pub body: Option<String>,
    pub acceptance: Option<String>,
    pub status: Option<String>,
}

/// A task that a `move` moved, or a `set` wrote.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Touched {
    pub id: String,
    pub ver: i64,
    /// `move`: the parent it had.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
}

/// What a grant reaches more after a move of the user's.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Gain {
    pub grant: String,
    pub who: String,
    pub tasks: usize,
}

/// A field of a `set` that somebody changed since the version the caller read.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Clash {
    pub id: String,
    pub field: String,
    pub value: Value,
    pub by: String,
    pub tx: i64,
}

// ------------------------------------------------------------------------------------------------------ the parents

/// The sources of the live `parent_of` links into N, the oldest link first.
fn parents(conn: &Connection, n: i64) -> Result<Vec<i64>, urdr::SqliteError> {
    let mut stmt = conn.prepare(
        "select src from link where dst = ?1 and kind = 'parent_of' and tx_to = ?2 order by id",
    )?;
    stmt.query_map((n, SENTINEL), |r| r.get(0))?.collect()
}

/// N and its parents, N first, up to the top or to the first one seen twice.
fn line(conn: &Connection, n: i64) -> Result<Vec<i64>, urdr::SqliteError> {
    let mut seen = HashSet::from([n]);
    let mut out = vec![n];
    let mut at = n;
    while let Some(up) = parents(conn, at)?.first().copied() {
        if !seen.insert(up) {
            break;
        }
        out.push(up);
        at = up;
    }
    Ok(out)
}

/// The parents of task N, the top first.
pub fn above(conn: &Connection, n: i64) -> Result<Vec<Ent>, urdr::SqliteError> {
    let mut out = Vec::new();
    for up in line(conn, n)?.into_iter().skip(1).rev() {
        out.extend(entity::by_n(conn, up)?.filter(|e| e.retired_tx.is_none()));
    }
    Ok(out)
}

/// The line that tells an agent where its task is: NAMES, the parents' titles framed, the top first, after the number
/// of MORE parents that it does not name.
pub fn part_of(names: &[String], more: usize) -> String {
    let more = match more {
        0 => String::new(),
        n => format!("({n} more) › "),
    };
    format!("this is a part of: {more}{}", names.join(" › "))
}

/// Of the parts below task N with no part of their own: how many are done, and how many count (not dropped, superseded
/// or parked).
pub fn below(conn: &Connection, n: i64) -> Result<(u64, u64), urdr::SqliteError> {
    let mut stmt = conn.prepare(
        "select c.n, coalesce(c.status, '') from link l join entity c on c.n = l.dst \
         where l.src = ?1 and l.kind = 'parent_of' and l.tx_to = ?2 and c.retired_tx is null and c.kind = 'task'",
    )?;
    let mut parts_of = |at: i64| -> Result<Vec<(i64, String)>, urdr::SqliteError> {
        stmt.query_map((at, SENTINEL), |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect()
    };
    let (mut done, mut all) = (0, 0);
    let mut seen = HashSet::from([n]);
    let mut todo: Vec<(i64, String)> = parts_of(n)?;
    while let Some((at, status)) = todo.pop() {
        if !seen.insert(at) {
            continue;
        }
        let parts = parts_of(at)?;
        if !parts.is_empty() {
            todo.extend(parts);
            continue;
        }
        match status.as_str() {
            "done" | "accepted" => {
                done += 1;
                all += 1;
            }
            "dropped" | "superseded" | "parked" => {}
            _ => all += 1,
        }
    }
    Ok((done, all))
}

fn id_of(conn: &Connection, n: i64) -> Result<String, urdr::SqliteError> {
    Ok(entity::by_n(conn, n)?.map_or_else(|| n.to_string(), |e| e.id))
}

/// Refused when a `parent_of` from S to D would close a circle (the refusal names its path).
pub(super) fn no_circle(tx: &Tx<'_>, s: &Ent, d: &Ent) -> Result<(), WriteError> {
    let up = line(tx.sql(), s.n)?;
    let Some(at) = up.iter().position(|n| *n == d.n) else {
        return Ok(());
    };
    let mut ids = Vec::new();
    for n in up[..=at].iter().rev() {
        ids.push(id_of(tx.sql(), *n)?);
    }
    ids.push(d.id.clone());
    Err(refused(format!(
        "this would make a circle of parents: {}",
        ids.join(" → ")
    )))
}

/// Refused when D has a parent other than S: a task has one.
pub(super) fn one_parent(tx: &Tx<'_>, s: &Ent, d: &Ent) -> Result<(), WriteError> {
    match parents(tx.sql(), d.n)?.into_iter().find(|p| *p != s.n) {
        Some(p) => Err(refused(format!(
            "{} has a parent already: {}; move it (`work` op=task_move), a task has one parent",
            d.id,
            id_of(tx.sql(), p)?
        ))),
        None => Ok(()),
    }
}

// ------------------------------------------------------------------------------------------------------ the move

/// Who changed D's parent last.
fn mover(tx: &Tx<'_>, d: i64) -> Result<String, WriteError> {
    let actor = super::opt(tx.sql().query_row(
        "select t.actor from link l join tx t on t.id = \
         (case when l.tx_to = ?2 then l.tx_from else l.tx_to end) \
         where l.dst = ?1 and l.kind = 'parent_of' order by t.id desc limit 1",
        (d, SENTINEL),
        |r| r.get::<_, String>(0),
    ))?;
    Ok(actor.unwrap_or_else(|| "somebody".into()))
}

/// `move`: each task with all below it goes under its new parent, in one transaction.  One refusal writes nothing (the
/// request rolls back).
pub(super) fn move_tasks(
    tx: &mut Tx<'_>,
    caller: &Caller,
    moves: &[MoveOne],
) -> Result<TaskAnswer, WriteError> {
    bounded(moves.len(), moves.iter().map(|m| m.id.as_str()), "move")?;
    let mut moved = Vec::with_capacity(moves.len());
    let mut gained: BTreeMap<i64, BTreeSet<i64>> = BTreeMap::new();
    for m in moves {
        let e = writable_task(tx, caller, &m.id, false, &["link"])?;
        let old = parents(tx.sql(), e.n)?;
        let mut olds = Vec::with_capacity(old.len());
        for n in &old {
            let Some(p) = entity::by_n(tx.sql(), *n)? else {
                continue;
            };
            if p.kind == "plan" {
                return Err(refused(format!(
                    "{} is a task of the plan {}: change the plan with `work` op=plan_write",
                    e.id, p.id
                )));
            }
            olds.push(p);
        }
        let was = olds.first().map(|p| p.id.clone());
        if let Some(from) = &m.from
            && from.as_str() != was.as_deref().unwrap_or("")
        {
            return Err(refused(format!(
                "{} was moved by {}: it is under {} now",
                e.id,
                mover(tx, e.n)?,
                was.as_deref().unwrap_or("no parent (at the top)")
            )));
        }
        let to = match &m.parent {
            Some(id) => Some(new_parent(tx, caller, id, &e)?),
            None => None,
        };
        let same = match &to {
            Some(p) => olds.len() == 1 && olds[0].n == p.n,
            None => olds.is_empty(),
        };
        if !same {
            let before = grants::branch_reach(tx.sql(), e.n, tx.at())?;
            if before.is_none() && caller.class != Class::User {
                return Err(refused(ops::BRANCH_TOO_LARGE));
            }
            for p in &olds {
                if caller.class != Class::User {
                    ops::ends(tx, caller, &p.id, "parent_of", &e.id, Why::Op)?;
                }
                link::retire(tx, p.n, "parent_of", e.n)?;
            }
            if let Some(p) = &to {
                no_circle(tx, p, &e)?;
                link::add(tx, p.n, "parent_of", e.n, None, Origin::Recorded, None)?;
            }
            if caller.class != Class::User {
                ops::no_new_reach(tx, &e, before)?;
            } else if let (Some(before), Some(after)) =
                (before, grants::branch_reach(tx.sql(), e.n, tx.at())?)
            {
                for (grant, task) in after.difference(&before) {
                    gained.entry(*grant).or_default().insert(*task);
                }
            }
            for p in &olds {
                notices::changed(tx, caller, p, &["parts"], None, None)?;
            }
            if let Some(p) = &to {
                notices::changed(tx, caller, p, &["parts"], None, None)?;
            }
            notices::changed(tx, caller, &e, &["links"], None, None)?;
        }
        moved.push(Touched {
            id: e.id.clone(),
            ver: e.ver,
            from: was,
        });
    }
    let mut gains = Vec::with_capacity(gained.len());
    for (n, tasks) in gained {
        if let Some((grant, who)) = grants::who_of(tx.sql(), n)? {
            gains.push(Gain {
                grant,
                who,
                tasks: tasks.len(),
            });
        }
    }
    Ok(TaskAnswer::Moved {
        moved,
        gained: gains,
    })
}

/// The new parent ID of a move of E: a task that CALLER may write into, open, of E's project.
fn new_parent(tx: &Tx<'_>, caller: &Caller, id: &str, e: &Ent) -> Result<Ent, WriteError> {
    let (p, _, _) = ops::ends(tx, caller, id, "parent_of", &e.id, Why::Op)?;
    if p.kind != "task" {
        return Err(refused(format!(
            "{id} is a {}: change its tasks with `work` op=plan_write",
            p.kind
        )));
    }
    if CLOSED.contains(&p.status.as_deref().unwrap_or("")) {
        return Err(refused(format!(
            "{id} is closed: open it again first, it gains no part"
        )));
    }
    if p.project != e.project {
        return Err(refused(format!("{id} is in another project than {}", e.id)));
    }
    Ok(p)
}

fn bounded<'a>(n: usize, ids: impl Iterator<Item = &'a str>, op: &str) -> Result<(), WriteError> {
    if n == 0 || n > MANY_MAX {
        return Err(refused(format!(
            "{op} takes 1 to {MANY_MAX} tasks, not {n}"
        )));
    }
    let mut seen = HashSet::new();
    for id in ids {
        if !seen.insert(id) {
            return Err(refused(format!("{id} is named twice")));
        }
    }
    Ok(())
}

// ------------------------------------------------------------------------------------------------------ the type

/// E's type (`data.type`).
pub fn type_of(e: &Ent) -> Option<&str> {
    e.data.get("type").and_then(Value::as_str)
}

/// A type as it is kept: no secret, one line of at most [`TYPE_MAX`]; empty is none.
fn clean_type(text: &str) -> Result<Option<String>, WriteError> {
    no_secret("type", text)?;
    let t = runstav::text::one_line(text, usize::MAX, false)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if t.chars().count() > TYPE_MAX {
        return Err(refused(format!(
            "a type has at most {TYPE_MAX} characters: one word or a short name"
        )));
    }
    Ok((!t.is_empty()).then_some(t))
}

/// WORD as the project of E spells it, when one of its other tasks has it in other large and small letters.
fn spelled(tx: &Tx<'_>, e: &Ent, word: String) -> Result<String, WriteError> {
    let mut stmt = tx.sql().prepare(
        "select json_extract(data, '$.type') from entity where kind = 'task' and retired_tx is null \
         and project is ?1 and n != ?2 and json_extract(data, '$.type') is not null order by n",
    )?;
    let lower = word.to_lowercase();
    for have in stmt.query_map((e.project, e.n), |r| r.get::<_, String>(0))? {
        let have = have?;
        if have.to_lowercase() == lower {
            return Ok(have);
        }
    }
    Ok(word)
}

/// Give task ID the type WORD (empty: none), with VER a check of the version: its version after.  A type is as free
/// as a label: also on a task that the user made.
pub(super) fn set_type(
    tx: &mut Tx<'_>,
    caller: &Caller,
    id: &str,
    ver: Option<i64>,
    word: &str,
) -> Result<TaskAnswer, WriteError> {
    let e = writable_task(tx, caller, id, false, &["update.labels"])?;
    if let Some(v) = ver
        && let Some(conflict) = ops::check_ver(tx, &e, v)?
    {
        return Ok(conflict);
    }
    let word = match clean_type(word)? {
        Some(w) => Some(spelled(tx, &e, w)?),
        None => None,
    };
    if word.as_deref() == type_of(&e) {
        return Ok(ops::done(&e, e.ver, None));
    }
    let changes = Changes {
        data_patch: Some(json!({ "type": word })),
        ..Changes::default()
    };
    let ver = ops::apply(tx, &e, None, changes)?.unwrap_or(e.ver);
    notices::changed(tx, caller, &e, &["type"], None, None)?;
    Ok(ops::done(&e, ver, None))
}

// ------------------------------------------------------------------------------------------------------ the set

/// What of ITEM was changed in E since the version it names.
fn clashes(tx: &Tx<'_>, e: &Ent, item: &SetItem, out: &mut Vec<Clash>) -> Result<(), WriteError> {
    if item.ver == e.ver {
        return Ok(());
    }
    // a version that history has no more counts everything as newer
    let base: i64 = super::opt(tx.sql().query_row(
        "select tx_from from entity_hist where n = ?1 and ver = ?2",
        (e.n, item.ver),
        |r| r.get(0),
    ))?
    .unwrap_or(0);
    let labels = !item.add.is_empty() || !item.remove.is_empty();
    let asked: [(bool, &str, &[&str], Value); 7] = [
        (item.title.is_some(), "title", &["title"], json!(e.title)),
        (item.body.is_some(), "body", &["body"], json!(e.body)),
        (
            item.priority.is_some(),
            "priority",
            &["priority"],
            json!(e.priority),
        ),
        (
            item.acceptance.is_some(),
            "acceptance",
            &["data.acceptance"],
            json!(e.data.get("acceptance")),
        ),
        (
            item.word.is_some(),
            "type",
            &["data.type"],
            json!(type_of(e)),
        ),
        (labels, "labels", &["data.labels"], json!(labels_of(e))),
        // a state is strict: any change of the state or of who has the task
        (
            item.status.is_some(),
            "status",
            &["status", "assignee"],
            json!(e.status),
        ),
    ];
    for (set, field, keys, value) in asked {
        let Some(at) = keys
            .iter()
            .filter_map(|k| e.field_tx.get(*k))
            .max()
            .copied()
        else {
            continue;
        };
        if !set || at <= base {
            continue;
        }
        let by = super::opt(
            tx.sql()
                .query_row("select actor from tx where id = ?1", [at], |r| {
                    r.get::<_, String>(0)
                }),
        )?;
        out.push(Clash {
            id: e.id.clone(),
            field: field.into(),
            value,
            by: by.unwrap_or_else(|| "unknown".into()),
            tx: at,
        });
    }
    Ok(())
}

/// `set`: fields of 1 to [`MANY_MAX`] tasks in one transaction, the user's only, all or nothing.
pub(super) fn set(
    tx: &mut Tx<'_>,
    caller: &Caller,
    closes: &CloseRule,
    items: &[SetItem],
) -> Result<TaskAnswer, WriteError> {
    if caller.class != Class::User {
        return Err(refused("only the user sets several tasks at once"));
    }
    bounded(items.len(), items.iter().map(|i| i.id.as_str()), "set")?;
    let mut clash = Vec::new();
    for item in items {
        let e = writable_task(tx, caller, &item.id, false, &[])?;
        clashes(tx, &e, item, &mut clash)?;
    }
    if !clash.is_empty() {
        return Ok(TaskAnswer::SetConflict { conflicts: clash });
    }
    let mut wrote = Vec::with_capacity(items.len());
    for item in items {
        let at = |tx: &Tx<'_>| writable_task(tx, caller, &item.id, false, &[]);
        if item.title.is_some()
            || item.body.is_some()
            || item.priority.is_some()
            || item.acceptance.is_some()
            || item.status.is_some()
        {
            let e = at(tx)?;
            let fields = ops::Fields {
                title: item.title.clone(),
                body: item.body.clone(),
                priority: item.priority,
                acceptance: item.acceptance.clone(),
                status: item.status.clone(),
            };
            ops::update(tx, caller, closes, &item.id, e.ver, fields)?;
        }
        if let Some(word) = &item.word {
            set_type(tx, caller, &item.id, None, word)?;
        }
        if !item.add.is_empty() || !item.remove.is_empty() {
            ops::label(tx, caller, &item.id, &item.add, &item.remove)?;
        }
        wrote.push(Touched {
            id: item.id.clone(),
            ver: at(tx)?.ver,
            from: None,
        });
    }
    Ok(TaskAnswer::Set { set: wrote })
}
