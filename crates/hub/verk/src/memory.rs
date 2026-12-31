//! The memory tools of a bound outside agent (work tracking §5.12, "explicit writes"): `memory_write`, `memory_forget`,
//! `memory_read`, `recap_write`, `dead_end_add` and `entity_write`. Memories are records; the file in `kb/memory/` is
//! their mirror. The writer's class comes from its identity, never from an argument: an agent's write is checked by the
//! self-contained rule and cannot make a rule without the user's words (see [`norn::write::memory`]).

use std::sync::{Arc, Mutex};

use mimir::Fail;
use mimir::{BoxFuture, Tool};
use runstav::registry::Class;
use serde_json::{Value, json};

use super::guard::{CoordTool, guarded};
use super::{Coord, Identity, Who};
use norn::lifecycle;
use norn::lifecycle::validity::CandidateWhy;
use norn::write::memory::{
    self as mem, Anchor, Authority, MemType, MemoryFields, Recap, Scope, Source,
};

fn parse_scope(t: &str) -> Result<Scope, Fail> {
    Scope::parse(t)
        .ok_or_else(|| Fail::args(format!("scope is `org` or `project:NAME`, not {t:?}")))
}

async fn own_scope(coord: &Coord, who: &Identity) -> Result<Option<Scope>, Fail> {
    let home = who.home().map(|h| h.to_path_buf());
    let project = coord.hub().project_scope(home).await?;
    Ok(project.map(Scope::Project))
}

/// Where a record that is written goes: the scope TEXT names, else the caller's project. A record stays in its project;
/// every project of the user reads `org`, so only a caller that names it writes there.
pub(super) async fn write_scope(
    coord: &Coord,
    who: &Identity,
    text: Option<&str>,
) -> Result<Scope, Fail> {
    if let Some(t) = text {
        return parse_scope(t);
    }
    own_scope(coord, who).await?.ok_or_else(|| {
        Fail::args("this folder is in no project: name the `scope`, `project:NAME` or `org`")
    })
}

/// Where a name is looked for, in this order: the scope TEXT names, else the caller's project and then `org`.
async fn read_scopes(
    coord: &Coord,
    who: &Identity,
    text: Option<&str>,
) -> Result<Vec<Scope>, Fail> {
    if let Some(t) = text {
        return Ok(vec![parse_scope(t)?]);
    }
    let own = own_scope(coord, who).await?;
    Ok(own.into_iter().chain([Scope::Org]).collect())
}

fn find_in(
    conn: &urdr::Connection,
    scopes: &[Scope],
    name: &str,
) -> Result<Option<mem::Memory>, norn::store::CoordError> {
    for scope in scopes {
        if let Some(m) = mem::find(conn, scope, name)? {
            return Ok(Some(m));
        }
    }
    Ok(None)
}

/// `memory_write`'s arguments.
#[derive(serde::Deserialize, schemars::JsonSchema)]
pub struct MemoryWriteArgs {
    /// Lower case name, the file name: a-z 0-9 - _ .
    name: String,
    /// One line for recall
    description: String,
    /// What to remember; it must stand alone
    body: String,
    /// user, feedback, project or reference
    #[serde(rename = "type")]
    mem_type: Option<String>,
    /// Why (a rule or a correction)
    why: Option<String>,
    /// How to apply it
    how: Option<String>,
    /// The caller's project (default), project:NAME, or org: every project reads it
    scope: Option<String>,
    /// Files, crates or commits it rests on
    anchors: Option<Vec<String>>,
    /// The user's own words: a feedback memory with them is a rule
    words: Option<String>,
    /// Only propose it: the user confirms before it is recalled
    candidate: Option<bool>,
    /// Keep it out of recall
    do_not_recall: Option<bool>,
    /// Another fact, not an update: keep it though a memory like it exists
    new: Option<bool>,
}

pub struct MemoryWrite;

impl CoordTool for MemoryWrite {
    type Args = MemoryWriteArgs;
    const NAME: &'static str = "memory_write";
    const DESCRIPTION: &'static str = "Save a memory: name, description, body that stands alone, type, why, how, anchors. Words (the user's own) make a feedback memory a rule.";
    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        a: MemoryWriteArgs,
    ) -> BoxFuture<'a, Result<String, Fail>> {
        Box::pin(async move {
            who.me()?;
            let scope = write_scope(coord, who, a.scope.as_deref()).await?;
            let mem_type = match a.mem_type.as_deref() {
                None => MemType::Project,
                Some(t) => MemType::parse(t).ok_or_else(|| {
                    Fail::args(format!(
                        "type is user, feedback, project or reference, not {t:?}"
                    ))
                })?,
            };
            let candidate = a.candidate.unwrap_or(false);
            let another = a.new.unwrap_or(false);
            let has_words = a.words.as_deref().is_some_and(|w| !w.trim().is_empty());
            let authority = if candidate {
                Authority::Observation
            } else if mem_type == MemType::Feedback && has_words {
                Authority::Rule
            } else {
                Authority::Fact
            };
            let anchors: Vec<Anchor> = a
                .anchors
                .unwrap_or_default()
                .iter()
                .map(|t| {
                    Anchor::parse(t).ok_or_else(|| Fail::args(format!("not an anchor: {t:?}")))
                })
                .collect::<Result<_, _>>()?;
            // the memory that a refusal would quote: judged before it is said
            let near = Arc::new(Mutex::new(None));
            let found = near.clone();
            let w = coord
                .db()
                .write(who.tx_meta("mcp:memory_write"), move |tx| {
                    let caller = lifecycle::caller_of(tx);
                    let f = MemoryFields {
                        name: a.name,
                        mem_type,
                        description: a.description,
                        body: a.body,
                        why: a.why,
                        how: a.how,
                        source: Source {
                            session: caller.session.clone(),
                            actor: caller.actor.clone(),
                            words: a.words,
                        },
                        scope,
                        authority,
                        anchors,
                        do_not_recall: a.do_not_recall.unwrap_or(false),
                        derived_from: Vec::new(),
                    };
                    // one fact, one record: a write under a new name that says what an active memory says is refused
                    // with that memory's name (write that name to update it, or `new` to keep both)
                    if !another
                        && mem::find(tx.sql(), &f.scope, &f.name)?.is_none()
                        && let Some(like) = mem::near(tx.sql(), &f)?
                    {
                        *saman::lock(&found) =
                            Some((like.id, like.fields.name, like.fields.description));
                        return Err(norn::store::CoordError::Refused(LIKE_ANOTHER.into()));
                    }
                    Ok(mem::write(
                        tx,
                        f,
                        candidate.then_some(CandidateWhy::UserCorrection),
                        &caller,
                    )?)
                })
                .await;
            let like = saman::lock(&near).take();
            if let Some((id, name, description)) = like {
                let kept = super::kept::of_answer(coord).await?;
                kept.judge(vec![id.clone()])
                    .await
                    .map_err(crate::fail::of_coord)?;
                let which = if kept.keeps(&id) {
                    "that the deny list keeps from agents".to_owned()
                } else {
                    format!(": {name} ({description}). Write under that name to update it")
                };
                return Err(Fail::refused(format!(
                    "{LIKE_ANOTHER} {which}, or set new=true to keep both"
                )));
            }
            let w = w.map_err(crate::fail::of_coord)?;
            coord.hub().notify();
            Ok(json!({"id": w.id, "created": w.created}).to_string())
        })
    }
}

const LIKE_ANOTHER: &str = "a memory like this one exists";

/// `memory_forget`'s arguments.
#[derive(serde::Deserialize, schemars::JsonSchema)]
pub struct MemoryForgetArgs {
    /// The memory's id
    id: Option<String>,
    /// Or its name (with scope)
    name: Option<String>,
    /// project:NAME or org; none: the caller's project, then org
    scope: Option<String>,
    /// Why it is not true or not wanted
    reason: String,
}

pub struct MemoryForget;

impl CoordTool for MemoryForget {
    type Args = MemoryForgetArgs;
    const NAME: &'static str = "memory_forget";
    const DESCRIPTION: &'static str = "Forget a memory (it keeps its history and is not recalled) or drop a candidate, with a reason. A rule is the user's to forget.";
    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        a: MemoryForgetArgs,
    ) -> BoxFuture<'a, Result<String, Fail>> {
        Box::pin(async move {
            who.me()?;
            let scopes = read_scopes(coord, who, a.scope.as_deref()).await?;
            // a memory that is kept out is not an agent's to change
            let (id, name, at) = (a.id.clone(), a.name.clone(), scopes.clone());
            let target = coord
                .db()
                .read(move |c| {
                    Ok(match (&id, &name) {
                        (Some(id), _) => Some(id.clone()),
                        (None, Some(n)) => find_in(c, &at, n)?.map(|m| m.id),
                        _ => None,
                    })
                })
                .await
                .map_err(crate::fail::of_coord)?;
            if let Some(target) = target {
                let kept = super::kept::of_answer(coord).await?;
                kept.judge(vec![target.clone()])
                    .await
                    .map_err(crate::fail::of_coord)?;
                if kept.keeps(&target) {
                    return Err(Fail::refused("this memory is not open to an agent"));
                }
            }
            let state = coord
                .db()
                .write(who.tx_meta("mcp:memory_forget"), move |tx| {
                    let caller = lifecycle::caller_of(tx);
                    let m = match (&a.id, &a.name) {
                        (Some(id), _) => mem::read(tx.sql(), id)?,
                        (None, Some(n)) => find_in(tx.sql(), &scopes, n)?,
                        _ => None,
                    }
                    .ok_or_else(|| norn::store::CoordError::Missing("no such memory".into()))?;
                    let state =
                        if matches!(m.state, norn::lifecycle::validity::State::Candidate { .. }) {
                            mem::drop_candidate(tx, &m.id, &a.reason, &caller)?
                        } else {
                            mem::forget(tx, &m.id, &a.reason, &caller)?
                        };
                    Ok((m.id, state.word()))
                })
                .await
                .map_err(crate::fail::of_coord)?;
            coord.hub().notify();
            Ok(json!({"id": state.0, "state": state.1}).to_string())
        })
    }
}

/// A memory in the list: what names and describes it, with no body. A read of one memory gives the rest.
fn line_of(m: &mem::Memory) -> Value {
    let f = &m.fields;
    json!({
        "id": m.id, "name": f.name, "type": f.mem_type.as_str(), "scope": f.scope.as_text(),
        "authority": f.authority.as_str(), "state": m.state.word(), "description": f.description,
    })
}

/// `memory_read`'s arguments.
#[derive(serde::Deserialize, schemars::JsonSchema)]
pub struct MemoryReadArgs {
    /// The memory's id
    id: Option<String>,
    /// Or its name (with scope)
    name: Option<String>,
    /// project:NAME or org; none: the caller's project, then org
    scope: Option<String>,
    /// List the candidates waiting for the user
    candidates: Option<bool>,
    /// Confirm the memory (the user's; an agent's call is refused)
    confirm: Option<bool>,
}

pub struct MemoryRead;

impl CoordTool for MemoryRead {
    type Args = MemoryReadArgs;
    const NAME: &'static str = "memory_read";
    const DESCRIPTION: &'static str = "One memory by id or name with its state, or the list (candidates: only those waiting). Confirm is the user's.";
    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        a: MemoryReadArgs,
    ) -> BoxFuture<'a, Result<String, Fail>> {
        Box::pin(async move {
            who.me()?;
            let scopes = read_scopes(coord, who, a.scope.as_deref()).await?;
            if a.confirm.unwrap_or(false) {
                let id =
                    a.id.clone()
                        .ok_or(Fail::args("confirm needs the memory's id"))?;
                let state = coord
                    .db()
                    .write(who.tx_meta("mcp:memory_read"), move |tx| {
                        let caller = lifecycle::caller_of(tx);
                        Ok(mem::confirm(tx, &id, &caller)?.word())
                    })
                    .await
                    .map_err(crate::fail::of_coord)?;
                coord.hub().notify();
                return Ok(json!({"state": state}).to_string());
            }
            let kept = super::kept::of_answer(coord).await?;
            kept.read(coord.db(), move |c, kept| {
                let one = match (&a.id, &a.name) {
                    (Some(id), _) => Some(mem::read(c, id)?),
                    (None, Some(n)) => Some(find_in(c, &scopes, n)?),
                    _ => None,
                };
                if let Some(m) = one {
                    let m = m.ok_or_else(|| {
                        let what = match (&a.id, &a.name) {
                            (Some(id), _) => format!("with id `{id}`"),
                            (None, n) => format!(
                                "named `{}` in scope {}",
                                n.as_deref().unwrap_or_default(),
                                a.scope.as_deref().unwrap_or("of your project or org")
                            ),
                        };
                        norn::store::CoordError::Missing(format!(
                            "no memory {what}: `memory` op `read` with no id or name lists them"
                        ))
                    })?;
                    let shown = (!kept.keeps(&m.id)).then(|| m.to_json());
                    return Ok(json!({"memory": shown}));
                }
                let state = a.candidates.unwrap_or(false).then_some("candidate");
                // the list is the caller's: what its project wrote and `org`, or the one scope that it named
                let list = mem::list(c, None, state)?;
                let rows: Vec<Value> = list
                    .iter()
                    .filter(|m| scopes.contains(&m.fields.scope) && !kept.keeps(&m.id))
                    .map(line_of)
                    .collect();
                Ok(json!({"memories": rows}))
            })
            .await
            .map(|v| v.to_string())
            .map_err(crate::fail::of_coord)
        })
    }
}

/// `recap_write`'s arguments.
#[derive(serde::Deserialize, schemars::JsonSchema)]
pub struct RecapWriteArgs {
    /// The task's id
    task: String,
    /// What the task is for
    objective: String,
    verified: Option<Vec<String>>,
    assumptions: Option<Vec<String>>,
    changes: Option<Vec<String>>,
    verification: Option<Vec<String>>,
    /// Approaches tried and rejected: each becomes a dead end
    dead_ends: Option<Vec<String>>,
    remaining: Option<Vec<String>>,
    /// The recap this follows (the task's latest)
    after: Option<String>,
    /// First and last transcript entry the recap covers
    segment: Option<Vec<u64>>,
}

pub struct RecapWrite;

impl CoordTool for RecapWrite {
    type Args = RecapWriteArgs;
    const NAME: &'static str = "recap_write";
    const DESCRIPTION: &'static str = "Write a task's recap (objective, verified, changes, dead ends, remaining); it follows the task's latest recap.";
    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        a: RecapWriteArgs,
    ) -> BoxFuture<'a, Result<String, Fail>> {
        Box::pin(async move {
            who.me()?;
            let id = coord
                .db()
                .write(who.tx_meta("mcp:recap_write"), move |tx| {
                    let caller = lifecycle::caller_of(tx);
                    let latest = mem::latest_recap(tx.sql(), &a.task)?;
                    let segment = match a.segment.as_deref() {
                        Some([x, y]) => (*x, *y),
                        Some(_) => {
                            return Err(norn::store::CoordError::Refused(
                                "a segment is two numbers: its first and last entry".into(),
                            ));
                        }
                        None => {
                            let at = latest.as_ref().map_or(0, |(_, end)| end + 1);
                            (at, at)
                        }
                    };
                    let after = a.after.or(latest.map(|(id, _)| id));
                    Ok(mem::recap_write(
                        tx,
                        Recap {
                            task: a.task,
                            objective: a.objective,
                            verified: a.verified.unwrap_or_default(),
                            assumptions: a.assumptions.unwrap_or_default(),
                            changes: a.changes.unwrap_or_default(),
                            verification: a.verification.unwrap_or_default(),
                            dead_ends: a.dead_ends.unwrap_or_default(),
                            remaining: a.remaining.unwrap_or_default(),
                            after,
                            segment,
                        },
                        &caller,
                    )?)
                })
                .await
                .map_err(crate::fail::of_coord)?;
            coord.hub().notify();
            Ok(json!({"id": id}).to_string())
        })
    }
}

/// `dead_end_add`'s arguments.
#[derive(serde::Deserialize, schemars::JsonSchema)]
pub struct DeadEndArgs {
    /// The task's id
    task: String,
    /// What was tried and why it failed
    text: String,
    /// Ids of runs or findings that show it
    evidence: Option<Vec<String>>,
}

pub struct DeadEndAdd;

impl CoordTool for DeadEndAdd {
    type Args = DeadEndArgs;
    const NAME: &'static str = "dead_end_add";
    const DESCRIPTION: &'static str = "Record an approach of a task that was tried and rejected, so the next agent does not try it again.";
    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        a: DeadEndArgs,
    ) -> BoxFuture<'a, Result<String, Fail>> {
        Box::pin(async move {
            who.me()?;
            let id = coord
                .db()
                .write(who.tx_meta("mcp:dead_end_add"), move |tx| {
                    let caller = lifecycle::caller_of(tx);
                    Ok(mem::dead_end_add(
                        tx,
                        &a.task,
                        &a.text,
                        &a.evidence.unwrap_or_default(),
                        &caller,
                    )?)
                })
                .await
                .map_err(crate::fail::of_coord)?;
            coord.hub().notify();
            Ok(json!({"id": id}).to_string())
        })
    }
}

/// `entity_write`'s arguments.
#[derive(serde::Deserialize, schemars::JsonSchema)]
pub struct EntityArgs {
    /// The thing's name (a crate, a service, a person)
    name: String,
    /// Other names it goes by
    aliases: Option<Vec<String>>,
    /// What it does, one line each
    attributes: Option<Vec<String>>,
}

pub struct EntityWrite;

impl CoordTool for EntityWrite {
    type Args = EntityArgs;
    const NAME: &'static str = "entity_write";
    const DESCRIPTION: &'static str = "Name a thing memories talk about, with its aliases and attributes, so recall finds it by a description.";
    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        a: EntityArgs,
    ) -> BoxFuture<'a, Result<String, Fail>> {
        Box::pin(async move {
            who.me()?;
            let rec = coord
                .db()
                .write(who.tx_meta("mcp:entity_write"), move |tx| {
                    let caller = lifecycle::caller_of(tx);
                    Ok(mem::entity_write(
                        tx,
                        &a.name,
                        a.aliases.unwrap_or_default(),
                        a.attributes.unwrap_or_default(),
                        &caller,
                    )?)
                })
                .await
                .map_err(crate::fail::of_coord)?;
            coord.hub().notify();
            Ok(rec.to_json().to_string())
        })
    }
}

/// `memory_recall`'s arguments.
#[derive(serde::Deserialize, schemars::JsonSchema)]
pub struct RecallArgs {
    /// What you want to remember: a question or a description
    query: String,
    /// A task's id: its dead ends come first
    task: Option<String>,
    /// How many answers (5 by default)
    limit: Option<u32>,
    /// Not offered: `records` is the one tier of an agent. It is read so that `episodic` gets its refusal in words.
    #[schemars(skip)]
    tier: Option<String>,
}

pub struct MemoryRecall;

impl CoordTool for MemoryRecall {
    type Args = RecallArgs;
    const NAME: &'static str = "memory_recall";
    const DESCRIPTION: &'static str = "Recall memories for a question: rules, facts and a task's dead ends, with their authority.";
    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        a: RecallArgs,
    ) -> BoxFuture<'a, Result<String, Fail>> {
        Box::pin(async move {
            who.me()?;
            let args = json!({"query": a.query, "task": a.task, "k": a.limit.unwrap_or(5), "tier": a.tier});
            coord
                .hub()
                .memory_op(
                    Class::Agent,
                    "recall",
                    args,
                    who.home().map(|h| h.to_path_buf()),
                )
                .await
        })
    }
}

/// `why`'s arguments.
#[derive(serde::Deserialize, schemars::JsonSchema)]
pub struct WhyArgs {
    /// A record's id: a spec, decision, memory, finding
    id: String,
}

pub struct Why;

impl CoordTool for Why {
    type Args = WhyArgs;
    const NAME: &'static str = "why";
    const DESCRIPTION: &'static str = "The tree of what a record rests on: findings, their grades and sources, and what they were derived from.";
    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        a: WhyArgs,
    ) -> BoxFuture<'a, Result<String, Fail>> {
        Box::pin(async move {
            who.me()?;
            coord
                .hub()
                .memory_op(
                    Class::Agent,
                    "why",
                    json!({"id": a.id}),
                    who.home().map(|h| h.to_path_buf()),
                )
                .await
        })
    }
}

#[cfg(test)]
mod tests;

/// This file's tools, in the order of [`super::OUTSIDE_MEMORY_TOOLS`].
pub fn tools() -> Vec<Box<dyn Tool<super::Ctx>>> {
    vec![
        guarded(MemoryWrite),
        guarded(MemoryForget),
        guarded(MemoryRead),
        guarded(RecapWrite),
        guarded(DeadEndAdd),
        guarded(EntityWrite),
        guarded(MemoryRecall),
        guarded(Why),
    ]
}
