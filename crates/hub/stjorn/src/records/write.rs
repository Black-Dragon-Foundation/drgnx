//! `records/write` and a new plan's mirror: specs, decisions and plans written through the graph, one transaction as
//! the caller; a new record's file is created and becomes a mirror in that same transaction
//! ([`super::mirror::create`]), and a change of a mirror's records reaches its file through the mirror's move.  An
//! imported file is the truth and read one way: its records are not written here (adopt it first).

use super::mirror::{self, State};
use super::paths;
use super::{
    Mirrors, Piece, apply_acts, data_of, diff, kind_name, link_structure, pieces, pieces_in,
};
use crate::coord::fail;
use crate::dispatch::Caller;
use crate::host::Host;
use crate::runner::effects::Scope;
use norn::deny::DenyList;
use norn::store::{CoordDb, CoordError, WTx};
use runstav::methods::plans::{PlanWritten, TaskId, WriteParams};
use runstav::methods::records::{DocKind, RecordKind, RecordWrite, RecordWritten, SectionId};
use runstav::wire::{Error, ErrorCode};
use saga::import::{self, AnyDoc, GraphOp};
use saga::spec::{SectionEdit, SpecEdits};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use urdr::graph::TxMeta;
use urdr::graph::entity;

/// Who writes and what they may reach.
pub struct Actor {
    /// The `tx` row of the write.
    pub meta: TxMeta,
    /// An agent (its checks apply); the user's writes are not checked.
    pub agent: bool,
    pub scope: Scope,
    /// The project's root: where a new file may go.
    pub root: Option<PathBuf>,
    /// The matrix lets this agent approve (`task.done`).
    pub may_approve: bool,
    /// What the user keeps out: a record is never written to such a file. The text is the caller's, so a problem of the
    /// user's file stops nothing here.
    pub deny: Arc<DenyList>,
}

impl Actor {
    /// FILE is one this actor may write a record of.
    pub(super) async fn reaches(&self, file: &Path) -> Result<(), Error> {
        self.scope.allows_path(file).map_err(fail)?;
        let (deny, at) = (self.deny.clone(), file.to_path_buf());
        let why = crate::clock::blocking(move |b| deny.refusal(b, &at))
            .await
            .map_err(|e| invalid(format!("the record's place was not read: {e}")))?;
        why.map_or(Ok(()), |why| Err(refuse(why)))
    }
}

fn invalid(msg: impl ToString) -> Error {
    Error::new(ErrorCode::InvalidParams, msg.to_string())
}

fn refuse(msg: impl ToString) -> Error {
    Error::new(ErrorCode::NotAllowed, msg.to_string())
}

/// The actor of caller C writing as METHOD, with SCOPE (`effects::scope_of`) and the project named PROJECT (a user's
/// new record needs one; an agent's is its own).
pub async fn actor_for(
    f: &dyn Host,
    c: &Caller,
    scope: Scope,
    project: Option<&str>,
    method: &str,
) -> Result<Actor, Error> {
    let agent = c.class == runstav::registry::Class::Agent;
    let root = match (&scope, project) {
        (Scope::Project { root, .. }, _) => root.clone(),
        (Scope::Anyone, Some(id)) => {
            let id = id.to_owned();
            let path: Option<String> = f
                .writer()
                .db
                .read(move |c| {
                    Ok(entity::by_id(c, &id)?
                        .filter(|e| e.kind == "project" && e.retired_tx.is_none())
                        .and_then(|e| {
                            e.data
                                .get("path")
                                .and_then(|p| p.as_str().map(str::to_owned))
                        }))
                })
                .await
                .map_err(fail)?;
            path.map(PathBuf::from)
        }
        (Scope::Anyone, None) => None,
    };
    let may_approve = !agent || crate::runner::effects::may_approve(f, c).await.is_ok();
    Ok(Actor {
        meta: crate::coord::tx_meta(c, method),
        agent,
        scope,
        root,
        may_approve,
        deny: super::deny_of(f)?.look().await.now(),
    })
}

fn kinds(k: DocKind) -> (RecordKind, &'static str) {
    match k {
        DocKind::Spec => (RecordKind::Specs, "spec"),
        DocKind::Decision => (RecordKind::Decisions, "decision"),
    }
}

/// The graph's `done` as the file's word for the kind; any other word as given.
fn file_word(status: &str, k: DocKind) -> String {
    match (status, k) {
        ("done", DocKind::Spec) => "approved".into(),
        ("done", DocKind::Decision) => "accepted".into(),
        (w, _) => w.to_owned(),
    }
}

fn approves(word: &str) -> bool {
    import::spec_status(word) == "done"
}

/// The refusal of a text only the user may write (`matrix: …`).
fn user_only(texts: &[&str]) -> Result<(), Error> {
    if texts.iter().any(|t| saga::user_only::touches_user_only(t)) {
        return Err(refuse(
            "that text sets a field only the user may set (`matrix`): an agent does not write it",
        ));
    }
    Ok(())
}

async fn version_of(db: &CoordDb, path: &Path) -> Result<u64, Error> {
    let key = import::source_key(path);
    db.read(move |c| {
        let v: i64 = c.query_row(
            "select coalesce(max(updated_tx), 0) from entity where source = ?1 and retired_tx is null",
            [&key],
            |r| r.get(0),
        )?;
        Ok(v as u64)
    })
    .await
    .map_err(fail)
}

/// The record file and kind a head id names.
pub(super) async fn locate(db: &CoordDb, id: &str) -> Result<(PathBuf, DocKind), Error> {
    let id = id.to_owned();
    let found = db
        .read(move |c| {
            Ok(entity::by_id(c, &id)?
                .filter(|e| e.retired_tx.is_none())
                .map(|e| {
                    (
                        e.kind.clone(),
                        e.data["records"]["role"].as_str().unwrap_or("").to_owned(),
                        e.data["records"]["file"].as_str().unwrap_or("").to_owned(),
                    )
                }))
        })
        .await
        .map_err(fail)?;
    match found {
        Some((kind, role, file)) if role == "head" && !file.is_empty() => match kind.as_str() {
            "spec" => Ok((PathBuf::from(file), DocKind::Spec)),
            "decision" => Ok((PathBuf::from(file), DocKind::Decision)),
            _ => Err(invalid("that is not a spec or a decision record")),
        },
        _ => Err(invalid("no such spec or decision record")),
    }
}

fn key_of(p: &Piece) -> String {
    p.data["records"]["key"].as_str().unwrap_or("").to_owned()
}

async fn written(db: &CoordDb, path: &Path, tx: u64) -> Result<RecordWritten, Error> {
    let ps = pieces(db, path).await?;
    let head = ps
        .first()
        .ok_or_else(|| invalid("the record has no pieces"))?;
    Ok(RecordWritten {
        record: head.id.clone(),
        path: path.to_string_lossy().into_owned(),
        tx,
        version: version_of(db, path).await?,
        sections: ps
            .iter()
            .filter(|p| p.role == "section")
            .map(|p| SectionId {
                key: key_of(p),
                id: p.id.clone(),
            })
            .collect(),
    })
}

/// The graph's text of a record file: its pieces' bodies in order.
fn text_of(ps: &[Piece]) -> String {
    ps.iter().map(|p| p.body.as_str()).collect()
}

/// Make the graph hold TEXT (a record file's text) as the pieces of PATH, in one transaction as ACTOR's meta.
/// Answers the tx id.
async fn apply_text(
    db: &CoordDb,
    actor: &Actor,
    path: &Path,
    rk: RecordKind,
    parse: &'static str,
    text: &str,
) -> Result<u64, Error> {
    let mirror = mirror::head(db, path)
        .await
        .map_err(super::structure::wire_of)?
        .is_some();
    let (ops, data) = graph_of(path, rk, parse, text, mirror)?;
    let home = super::structure::home_of(db, path)
        .await
        .map_err(super::structure::wire_of)?;
    db.write(actor.meta.clone(), move |tx| {
        apply_in(tx, &ops, &data, home)
    })
    .await
    .map_err(fail)
}

/// TEXT of PATH (of kind RK, parsed as PARSE) as graph operations and their data (with the mirror mark when MIRROR).
fn graph_of(
    path: &Path,
    rk: RecordKind,
    parse: &'static str,
    text: &str,
    mirror: bool,
) -> Result<(Vec<GraphOp>, Vec<serde_json::Value>), Error> {
    let doc: AnyDoc = import::parse(parse, text).ok_or_else(|| invalid("unknown record kind"))?;
    let ops = import::ops(&doc, path);
    let data = ops
        .iter()
        .map(|o| {
            let mut d = data_of(o, path, rk);
            if mirror {
                d["records"]["mirror"] = serde_json::json!(true);
            }
            d
        })
        .collect();
    Ok((ops, data))
}

/// [`apply_text`]'s transaction: OPS (with DATA) made the graph's, in TX: its id.
fn apply_in(
    tx: &mut WTx<'_>,
    ops: &[GraphOp],
    data: &[serde_json::Value],
    home: urdr::graph::entity::Home,
) -> Result<u64, CoordError> {
    let acts = diff(tx.sql(), ops, data)?;
    apply_acts(acts, ops, data, Some((&mut *tx, home)))?;
    link_structure(tx, ops)?;
    Ok(tx.id() as u64)
}

/// Create the file at REL under the actor's root with TEXT, then put it in the graph and make it a mirror in one
/// transaction as the actor ([`mirror::create`]: a revert of that tx takes the records and the mirror's mark
/// together).  A failed write removes the file again.
async fn create_file(
    lane: &mirror::MirrorLane,
    db: &CoordDb,
    actor: &Actor,
    rel: &str,
    rk: RecordKind,
    text: &str,
) -> Result<(PathBuf, u64), Error> {
    let root = actor
        .root
        .as_deref()
        .ok_or_else(|| invalid("a new record needs a project with a root folder"))?;
    let (at_root, at_rel) = (root.to_path_buf(), rel.to_owned());
    let file = saman::blocking::FS
        .run("stjorn-record-path", move |b| {
            paths::planning_path(b, &at_root, &at_rel, rk)
        })
        .await
        .map_err(|e| invalid(format!("the record's place was not read: {e}")))?
        .map_err(invalid)?;
    actor.reaches(&file).await?;
    let (ops, data) = graph_of(&file, rk, super::parse_of(rk), text, false)?;
    let (r, f, t) = (root.to_path_buf(), file.clone(), text.to_string());
    saman::blocking::FS
        .run("stjorn-record-create", move |b| {
            paths::create_new_file(b, &r, &f, &t)
        })
        .await
        .map_err(|e| invalid(format!("the record file was not made: {e}")))?
        .map_err(invalid)?;
    let home = super::structure::home_of(db, &file)
        .await
        .map_err(super::structure::wire_of)?;
    let at = file.clone();
    let made = mirror::create(
        lane,
        db,
        &file,
        &kind_name(rk),
        Some(root),
        actor.meta.clone(),
        move |tx| {
            let id = apply_in(tx, &ops, &data, home)?;
            let head = pieces_in(tx.sql(), &at)?
                .first()
                .map(|p| p.id.clone())
                .ok_or_else(|| CoordError::Refused("the record has no pieces".into()))?;
            Ok((head, id))
        },
    )
    .await;
    match made {
        Ok((_, tx)) => Ok((file, tx)),
        Err(e) => {
            // only the file that still holds the text that was written here goes: a save since then stays
            let (gone, root) = (file.clone(), root.to_path_buf());
            let had = eitri::safe::id(text.as_bytes());
            let removed = crate::clock::blocking(move |b| {
                eitri::safe::write(
                    b,
                    &eitri::safe::Request {
                        path: &gone,
                        expected: Some(had),
                        new: None,
                        mode: None,
                        op: "records-create",
                        root: Some(&root),
                    },
                )
                .map(|_| ())
                .map_err(villa::Error::from)
            })
            .await
            .and_then(|done| done);
            annall::done(removed, "eitri::safe::write");
            Err(super::structure::wire_of(e))
        }
    }
}

/// The record file at PATH may take a write: it is a mirror (an imported file is read one way, never written by the
/// hub: Q2).
async fn writable(db: &CoordDb, path: &Path) -> Result<(), Error> {
    if mirror::head(db, path)
        .await
        .map_err(super::structure::wire_of)?
        .is_none()
    {
        return Err(refuse(format!(
            "{} is an imported file, read one way: edit the file, or adopt it (`drgnx records adopt`) to write \
             its records",
            path.display()
        )));
    }
    Ok(())
}

/// After a write of a mirror's records: the mirror's move (a clean mirror is rendered).  Its state.
async fn after_write(
    lane: &mirror::MirrorLane,
    db: &CoordDb,
    path: &Path,
) -> Result<(PathBuf, State), Error> {
    let s = mirror::records_changed(lane, db, path)
        .await
        .map_err(super::structure::wire_of)?;
    Ok((path.to_path_buf(), s))
}

/// The review gate (work tracking §5.10): a spec that follows a template (`saga::templates::for_spec`) moves to
/// proposed (OLD's status is not proposed, NEW's is) only with every section the template requires and a live
/// `reviews` link to its head HEAD (a new record has none yet, so it starts as a draft).  Any other spec, and any
/// other move, passes.  For every caller: the user's own proposal is reviewed too.
async fn proposal_gate(
    db: &CoordDb,
    file: &Path,
    kind: DocKind,
    head: Option<&str>,
    old: &str,
    new: &str,
) -> Result<(), Error> {
    if kind != DocKind::Spec {
        return Ok(());
    }
    let Some(t) = saga::templates::for_spec(file) else {
        return Ok(());
    };
    let proposed = file_word("proposed", kind);
    let status = |text: &str| saga::spec::parse(text).status;
    if status(new).as_deref() != Some(proposed.as_str())
        || status(old).as_deref() == Some(proposed.as_str())
    {
        return Ok(());
    }
    let missing = saga::templates::missing(t, new);
    if !missing.is_empty() {
        return Err(invalid(format!(
            "a {} spec is proposed with every section its template requires; missing: {}",
            t.name,
            missing.join(", ")
        )));
    }
    let reviewed = match head {
        None => false,
        Some(h) => {
            let h = h.to_owned();
            db.read(move |c| {
                Ok(c.query_row(
                    "select count(*) from link l join entity r on r.n = l.src join entity s on s.n = l.dst \
                     where l.kind = 'reviews' and l.tx_to = 4611686018427387904 and r.kind = 'review' \
                     and r.retired_tx is null and s.id = ?1",
                    [&h],
                    |r| r.get::<_, i64>(0),
                )?)
            })
            .await
            .map_err(fail)?
                > 0
        }
    };
    if !reviewed {
        return Err(refuse(
            "a spec moves from draft to proposed only after a review: link a `review` record to it \
             (`reviews`, with its findings and how each was settled), then propose it",
        ));
    }
    Ok(())
}

/// `records/write`: as [`write_core_states`], the mirror's state dropped (tests).
#[cfg(any(test, feature = "test-support"))]
pub async fn write_core(
    db: &CoordDb,
    mirrors: &Mirrors,
    actor: &Actor,
    p: RecordWrite,
) -> Result<RecordWritten, Error> {
    write_core_states(db, mirrors, actor, p).await.map(|x| x.0)
}

/// `records/write` on DB: the answer, and the mirror's state after it (the hub broadcasts it as `mirror-state`).
pub async fn write_core_states(
    db: &CoordDb,
    mirrors: &Mirrors,
    actor: &Actor,
    p: RecordWrite,
) -> Result<(RecordWritten, Option<(PathBuf, State)>), Error> {
    let (rk, parse) = kinds(p.kind);
    if actor.agent {
        let mut texts: Vec<&str> = p
            .sections
            .0
            .iter()
            .flat_map(|s| [s.heading.as_str(), s.body.as_str()])
            .collect();
        texts.extend(p.title.iter().map(|t| t.as_str()));
        user_only(&texts)?;
    }
    let sections: Vec<(String, String)> = p
        .sections
        .0
        .iter()
        .map(|s| (s.heading.as_str().to_owned(), s.body.as_str().to_owned()))
        .collect();
    match &p.record {
        None => {
            if p.base_version != 0 {
                return Err(invalid("a new record has base_version 0"));
            }
            let rel = p
                .path
                .as_ref()
                .ok_or_else(|| invalid("a new record needs a path"))?;
            let title = p
                .title
                .as_ref()
                .ok_or_else(|| invalid("a new record needs a title"))?;
            let status = p.status.as_ref().map_or("proposed", |s| s.as_str());
            if actor.agent && !actor.may_approve && approves(status) {
                return Err(refuse(
                    "an agent may not approve a record: it starts proposed and the user approves it",
                ));
            }
            let word = file_word(status, p.kind);
            // the sections are checked as an edit of an empty spec would check them
            let blank = saga::spec::new_text(title.as_str(), &word, &[]);
            let edits = SpecEdits {
                sections: p
                    .sections
                    .0
                    .iter()
                    .map(|s| SectionEdit {
                        key: None,
                        heading: s.heading.as_str().to_owned(),
                        body: s.body.as_str().to_owned(),
                        after: None,
                    })
                    .collect(),
                ..Default::default()
            };
            saga::spec::edit(&blank, &edits).map_err(|e| invalid(e.to_string()))?;
            let text = saga::spec::new_text(title.as_str(), &word, &sections);
            proposal_gate(db, Path::new(rel.as_str()), p.kind, None, "", &text).await?;
            let (file, tx) =
                create_file(mirrors.lane(), db, actor, rel.as_str(), rk, &text).await?;
            let state = mirror::state(db, &file)
                .await
                .map_err(super::structure::wire_of)?
                .map(|s| (file.clone(), s));
            Ok((written(db, &file, tx).await?, state))
        }
        Some(id) => {
            let (file, kind) = locate(db, id.as_str()).await?;
            if kind != p.kind {
                return Err(invalid("that record is of the other kind"));
            }
            actor.reaches(&file).await?;
            writable(db, &file).await?;
            let ps = pieces(db, &file).await?;
            let current = version_of(db, &file).await?;
            if p.base_version != current {
                return Err(invalid(format!(
                    "held: the record changed since version {} (now {current}); read it again",
                    p.base_version
                )));
            }
            let old = text_of(&ps);
            let old_done = ps.first().and_then(|h| h.status.as_deref()) == Some("done");
            let edits = SpecEdits {
                title: p.title.as_ref().map(|t| t.as_str().to_owned()),
                status: p.status.as_ref().map(|s| file_word(s.as_str(), p.kind)),
                sections: p
                    .sections
                    .0
                    .iter()
                    .map(|s| SectionEdit {
                        key: s.key.as_ref().map(|k| k.as_str().to_owned()),
                        heading: s.heading.as_str().to_owned(),
                        body: s.body.as_str().to_owned(),
                        after: s.after.as_ref().map(|a| a.as_str().to_owned()),
                    })
                    .collect(),
                remove: p
                    .remove
                    .iter()
                    .flat_map(|r| r.0.iter().map(|k| k.as_str().to_owned()))
                    .collect(),
            };
            let new = saga::spec::edit(&old, &edits).map_err(|e| invalid(e.to_string()))?;
            let head = ps.first().map(|h| h.id.as_str());
            proposal_gate(db, &file, kind, head, &old, &new).await?;
            if actor.agent && !actor.may_approve && !old_done {
                let now = saga::spec::parse(&new).status;
                if now.as_deref().is_some_and(approves) {
                    return Err(refuse(
                        "an agent may not approve a record: the user does (the status stays proposed)",
                    ));
                }
            }
            let tx = apply_text(db, actor, &file, rk, parse, &new).await?;
            let state = after_write(mirrors.lane(), db, &file).await?;
            Ok((written(db, &file, tx).await?, Some(state)))
        }
    }
}

/// A new plan with a mirror at REL: the file made from the tasks (`saga::plan::new_text`), imported as the caller and
/// made a mirror; the answer names the imported ids.
pub async fn create_plan_core(
    db: &CoordDb,
    mirrors: &Mirrors,
    actor: &Actor,
    p: &WriteParams,
    rel: &str,
) -> Result<PlanWritten, Error> {
    let title = p
        .title
        .as_ref()
        .ok_or_else(|| invalid("a new plan needs a title"))?;
    // a task that exists is no new text of the file: it is taken as a step once the plan is there
    let tasks: Vec<saga::plan::NewTask> = p
        .tasks
        .0
        .iter()
        .filter(|t| t.id.is_none())
        .map(|t| saga::plan::NewTask {
            number: t.number.as_str().to_owned(),
            title: t
                .title
                .as_ref()
                .map(|x| x.as_str().to_owned())
                .unwrap_or_default(),
            body: t
                .body
                .as_ref()
                .map(|b| b.as_str().to_owned())
                .unwrap_or_default(),
            steps: t
                .steps
                .iter()
                .flat_map(|s| s.0.iter().map(|s| (s.done, s.text.as_str().to_owned())))
                .collect(),
            depends: t
                .blocks
                .iter()
                .flat_map(|b| b.0.iter().map(|n| n.as_str().to_owned()))
                .collect(),
            role: t.role.as_ref().map(|r| r.as_str().to_owned()),
            model: t.model.as_ref().map(|m| m.as_str().to_owned()),
            interfaces: t.interfaces.as_ref().map(|i| i.as_str().to_owned()),
        })
        .collect();
    // a plan made from a spec needs the user's approval of it first: the gate `spec_approved`
    let spec = p.spec.as_ref().map(|s| s.as_str().to_owned());
    if let Some(spec) = spec.clone() {
        let id = spec.clone();
        let status = db
            .read(move |c| {
                Ok(urdr::graph::entity::by_id(c, &id)?
                    .filter(|e| e.retired_tx.is_none())
                    .map(|e| e.status.unwrap_or_default()))
            })
            .await
            .map_err(fail)?;
        match status.as_deref() {
            None => return Err(invalid(format!("no such spec: {spec}"))),
            Some("done") => {}
            Some(_) => {
                return Err(refuse(format!(
                    "the gate `spec_approved` is not met: {spec} is still a draft, and the user approves it first"
                )));
            }
        }
    }
    let text = saga::plan::new_text(title.as_str(), &tasks);
    let (file, tx) = create_file(mirrors.lane(), db, actor, rel, RecordKind::Plans, &text).await?;
    let ps = pieces(db, &file).await?;
    let plan = ps
        .first()
        .ok_or_else(|| invalid("the plan has no pieces"))?
        .id
        .clone();
    if let Some(spec) = spec {
        let (plan_id, meta) = (plan.clone(), crate::records::meta());
        db.write(meta, move |tx| {
            let n = |id: &str| urdr::graph::entity::by_id(tx.sql(), id).map(|e| e.map(|e| e.n));
            if let (Some(p), Some(s)) = (n(&plan_id)?, n(&spec)?) {
                norn::recorded::link(
                    tx,
                    p,
                    "derives",
                    s,
                    urdr::graph::entity::Origin::Recorded,
                    None,
                )?;
            }
            Ok(())
        })
        .await
        .map_err(fail)?;
    }
    let mut written: Vec<TaskId> = ps
        .iter()
        .filter(|p| p.role == "task")
        .map(|p| TaskId {
            number: p.number().unwrap_or("").to_owned(),
            id: p.id.clone(),
        })
        .collect();
    let steps: Vec<_> = p
        .tasks
        .0
        .iter()
        .filter(|t| t.id.is_some())
        .cloned()
        .collect();
    let mut tx = tx;
    if !steps.is_empty() || p.mutations.is_some() {
        let mut rest: WriteParams = serde_json::from_value(serde_json::json!({"plan": plan}))
            .map_err(|e| invalid(e.to_string()))?;
        rest.tasks = runstav::types::Bounded(steps);
        rest.mutations = p.mutations.clone();
        let scope = actor.scope.clone();
        let more = db
            .write(actor.meta.clone(), move |w| {
                crate::runner::effects::write_plan(w, &rest, &scope)
            })
            .await
            .map_err(fail)?;
        written.extend(more.tasks);
        tx = more.tx;
    }
    Ok(PlanWritten {
        plan,
        tx,
        tasks: written,
    })
}

/// Whether the record write P is in SCOPE (refused when not), and whether every piece of the record it changes was
/// created by C itself (an outside agent's own record: [`crate::runner::effects::may_change`]).  A new record is the
/// caller's own.
async fn own_of_record(
    f: &dyn Host,
    c: &Caller,
    p: &RecordWrite,
    scope: &Scope,
) -> Result<bool, Error> {
    let Some(id) = &p.record else {
        scope
            .allows_project(p.project.as_ref().map(|i| i.as_str()))
            .map_err(fail)?;
        return Ok(true);
    };
    let (file, _) = locate(&f.writer().db, id.as_str()).await?;
    scope.allows_path(&file).map_err(fail)?;
    let Some(sid) = c.sid.as_deref().filter(|s| crate::outside::is_ext(s)) else {
        return Ok(true);
    };
    let me = crate::outside::ownership_of(f, sid).await?;
    let key = import::source_key(&file);
    f.writer()
        .db
        .read(move |conn| {
            let mut st =
                conn.prepare("select n from entity where source = ?1 and retired_tx is null")?;
            let ns = st
                .query_map([&key], |r| r.get(0))?
                .collect::<Result<Vec<i64>, _>>()?;
            crate::outside::own_record(conn, &ns, &me)
        })
        .await
        .map_err(fail)
}

pub async fn records_write(
    f: &dyn Host,
    c: &Caller,
    p: RecordWrite,
) -> Result<RecordWritten, Error> {
    let scope = crate::runner::effects::scope_of(f, c).await?;
    // the scope first: a record outside the caller's project is refused before the matrix is asked (no card)
    let own = own_of_record(f, c, &p, &scope).await?;
    let record = p
        .record
        .as_ref()
        .map(|i| i.as_str())
        .or(p.path.as_ref().map(|r| r.as_str()))
        .unwrap_or_default();
    let change = norn::grants::Change::of("records/write", record, &p);
    crate::runner::effects::may_change(f, c, None, own, change).await?;
    let actor = actor_for(
        f,
        c,
        scope,
        p.project.as_ref().map(|i| i.as_str()),
        "records/write",
    )
    .await?;
    let (out, state) = write_core_states(&f.writer().db, f.records(), &actor, p).await?;
    if let Some((path, s)) = state {
        f.broadcast("mirror-state", super::worker::state_body(&path, &s));
    }
    Ok(out)
}
