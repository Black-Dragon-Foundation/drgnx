//! The process tools of a bound outside agent (work tracking §5.13, "The loop as records"): `dispatch`, `impl_report`,
//! `review_finding_add`, `review_done` and `ruling_add`, and `work_next`. Each is a record of the loop; the task's stage
//! moves only through [`norn::lifecycle::stage`], and a gate is never an argument (the hub records it from its own
//! runs). The writes are the hub's own: the tool checks who calls, the record names what was said.

use mimir::Fail;
use mimir::{BoxFuture, Tool};
use serde_json::{Value, json};
use urdr::graph::{Class, TxMeta};

use super::guard::{CoordTool, guarded};
use super::{Coord, Identity, Who};
use norn::lifecycle::finding;
use norn::lifecycle::stage::{self, GateName, Stage, Tier, WorkKind};
use norn::store::CoordError;
use norn::write::process as proc_;

fn hub_meta(name: &str) -> TxMeta {
    TxMeta::new("hub", Class::System, name)
}

fn fail(e: CoordError) -> Fail {
    crate::fail::of_coord(e)
}

fn text(v: &Value) -> String {
    v.to_string()
}

/// `dispatch`'s arguments.
#[derive(serde::Deserialize, schemars::JsonSchema)]
pub struct DispatchArgs {
    /// The task's id
    task: String,
    /// The implementer's session id (the argument is not named `session`: no tool takes an identity name)
    implementer: String,
    /// Model tier: mechanical, standard or capable (required)
    tier: Option<String>,
    /// Fix round, 0 for the first build (default 0)
    round: Option<u8>,
}

pub struct Dispatch;

impl CoordTool for Dispatch {
    type Args = DispatchArgs;
    const NAME: &'static str = "dispatch";
    const DESCRIPTION: &'static str = "Send a task to an implementer's session at a model tier, for the first build or a fix round. Refused without a tier, on a wrong round, and when its owned paths overlap a task of the same wave that is dispatched.";
    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        a: DispatchArgs,
    ) -> BoxFuture<'a, Result<String, Fail>> {
        Box::pin(async move {
            who.me()?;
            let tier = match a.tier.as_deref() {
                None => None,
                Some(t) => Some(Tier::parse(t).ok_or_else(|| {
                    Fail::args(format!(
                        "{t:?} is not a model tier: mechanical, standard or capable"
                    ))
                })?),
            };
            let d = proc_::DispatchIn {
                task: a.task,
                session: a.implementer,
                tier,
                round: a.round.unwrap_or(0),
            };
            let now = coord.now();
            let id = coord
                .db()
                .write(hub_meta("mcp:dispatch"), move |tx| {
                    let hub = norn::lifecycle::caller_of(tx);
                    Ok(proc_::dispatch(tx, d, &hub, now)?)
                })
                .await
                .map_err(fail)?;
            coord.hub().notify();
            Ok(text(&json!({"id": id})))
        })
    }
}

/// `impl_report`'s arguments.
#[derive(serde::Deserialize, schemars::JsonSchema)]
pub struct ImplReportArgs {
    /// The task's id
    task: String,
    /// done, done_with_concerns, needs_context or blocked
    status: String,
    /// The commits (shas) of the work
    commits: Option<Vec<String>>,
    /// What you doubt
    concerns: Option<Vec<String>>,
    /// The run records you ran
    runs: Option<Vec<String>>,
}

pub struct ImplReport;

impl CoordTool for ImplReport {
    type Args = ImplReportArgs;
    const NAME: &'static str = "impl_report";
    const DESCRIPTION: &'static str = "Report an implementer's end: status, commits, concerns and the runs. Done goes to review only when the hub has a green run at the head.";
    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        a: ImplReportArgs,
    ) -> BoxFuture<'a, Result<String, Fail>> {
        Box::pin(async move {
            who.me()?;
            let status = proc_::ImplStatus::parse(&a.status).ok_or_else(|| {
                Fail::args(format!(
                    "{:?} is not a status: done, done_with_concerns, needs_context or blocked",
                    a.status
                ))
            })?;
            let r = proc_::ImplReportIn {
                task: a.task,
                status,
                commits: a.commits.unwrap_or_default(),
                concerns: a.concerns.unwrap_or_default(),
                runs: a.runs.unwrap_or_default(),
            };
            let now = coord.now();
            let task = r.task.clone();
            let (id, after) = coord
                .db()
                .write(hub_meta("mcp:impl_report"), move |tx| {
                    let hub = norn::lifecycle::caller_of(tx);
                    Ok(proc_::impl_report(tx, r, &hub, now)?)
                })
                .await
                .map_err(fail)?;
            // a task that goes into its review gets its package from the hub's runs (git reads it, so the hub builds it)
            let mut answer = json!({"id": id, "stage": after.word()});
            if matches!(after, Stage::Review { .. }) {
                match coord.hub().review_package(task).await {
                    Ok(p) => answer["package"] = json!(p),
                    Err(e) => answer["package_error"] = json!(e.to_string()),
                }
            }
            coord.hub().notify();
            Ok(text(&answer))
        })
    }
}

/// `review_finding_add`'s arguments.
#[derive(serde::Deserialize, schemars::JsonSchema)]
pub struct FindingArgs {
    /// The task's id
    task: String,
    /// critical, important or minor
    severity: String,
    /// file:line
    at: String,
    /// confirmed, plausible or rejected
    verdict: String,
    /// The evidence: a run, a test, a line
    evidence: String,
    /// What is wrong
    text: String,
}

pub struct ReviewFindingAdd;

impl CoordTool for ReviewFindingAdd {
    type Args = FindingArgs;
    const NAME: &'static str = "review_finding_add";
    const DESCRIPTION: &'static str = "Record one review finding of a task (severity, file:line, verdict with evidence). A review with a finding goes to its fix round.";
    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        a: FindingArgs,
    ) -> BoxFuture<'a, Result<String, Fail>> {
        Box::pin(async move {
            who.me()?;
            let severity = finding::Severity::parse(&a.severity).ok_or_else(|| {
                Fail::args(format!(
                    "{:?} is not a severity: critical, important or minor",
                    a.severity
                ))
            })?;
            let verdict = finding::Verdict::parse(&a.verdict).ok_or_else(|| {
                Fail::args(format!(
                    "{:?} is not a verdict: confirmed, plausible or rejected",
                    a.verdict
                ))
            })?;
            let new = finding::New {
                task: a.task,
                severity,
                at: a.at,
                verdict,
                evidence: a.evidence,
                text: a.text,
            };
            let now = coord.now();
            let (id, after) = coord
                .db()
                .write(hub_meta("mcp:review_finding_add"), move |tx| {
                    let hub = norn::lifecycle::caller_of(tx);
                    Ok(proc_::finding_added(tx, new, &hub, now)?)
                })
                .await
                .map_err(fail)?;
            coord.hub().notify();
            Ok(text(&json!({"id": id, "stage": after.word()})))
        })
    }
}

/// `review_done`'s arguments.
#[derive(serde::Deserialize, schemars::JsonSchema)]
pub struct ReviewDoneArgs {
    /// The task's id
    task: String,
}

pub struct ReviewDone;

impl CoordTool for ReviewDone {
    type Args = ReviewDoneArgs;
    const NAME: &'static str = "review_done";
    const DESCRIPTION: &'static str =
        "The review found nothing more: the task goes to finish. Refused while a finding is open.";
    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        a: ReviewDoneArgs,
    ) -> BoxFuture<'a, Result<String, Fail>> {
        Box::pin(async move {
            let me = who.me()?.to_owned();
            let now = coord.now();
            let after = coord
                .db()
                .write(hub_meta("mcp:review_done"), move |tx| {
                    let mut by = norn::lifecycle::caller_of(tx);
                    by.actor = me;
                    Ok(proc_::review_done(tx, &a.task, &by, now)?)
                })
                .await
                .map_err(fail)?;
            coord.hub().notify();
            Ok(text(&json!({"stage": after.word()})))
        })
    }
}

/// `ruling_add`'s arguments.
#[derive(serde::Deserialize, schemars::JsonSchema)]
pub struct RulingArgs {
    /// The plan it is listed under at the plan's end
    plan: Option<String>,
    /// The task whose waiting fix round it lets go on
    task: Option<String>,
    /// What is decided
    what: String,
    /// Why
    why: String,
    /// What it costs if it is wrong
    cost_if_wrong: String,
}

pub struct RulingAdd;

impl CoordTool for RulingAdd {
    type Args = RulingArgs;
    const NAME: &'static str = "ruling_add";
    const DESCRIPTION: &'static str = "Record a ruling of the controller (what, why, cost if wrong). With a task, it lets a waiting fix round go on.";
    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        a: RulingArgs,
    ) -> BoxFuture<'a, Result<String, Fail>> {
        Box::pin(async move {
            who.me()?;
            let r = proc_::RulingIn {
                plan: a.plan,
                task: a.task,
                what: a.what,
                why: a.why,
                cost_if_wrong: a.cost_if_wrong,
            };
            let now = coord.now();
            let (id, after) = coord
                .db()
                .write(hub_meta("mcp:ruling_add"), move |tx| {
                    let hub = norn::lifecycle::caller_of(tx);
                    Ok(proc_::ruling(tx, r, &hub, now)?)
                })
                .await
                .map_err(fail)?;
            coord.hub().notify();
            Ok(text(
                &json!({"id": id, "stage": after.as_ref().map(Stage::word)}),
            ))
        })
    }
}

/// `work_next`'s arguments.
#[derive(serde::Deserialize, schemars::JsonSchema)]
pub struct WorkNextArgs {
    /// A task's id; omitted: the task of this session, else the first one under way
    task: Option<String>,
}

pub struct WorkNext;

/// The gate the stage CUR of a task of KIND waits on, when MET lacks it.
fn waiting_on(
    cur: &Stage,
    kind: WorkKind,
    met: &[GateName],
    open_findings: bool,
) -> Option<GateName> {
    use GateName::*;
    let first = |gates: &[GateName]| gates.iter().copied().find(|g| !met.contains(g));
    match cur {
        Stage::Spec => first(&[SpecApproved]),
        Stage::Plan => first(&[PlanApproved]),
        Stage::Debug => first(&[Red]),
        Stage::Build => match kind {
            WorkKind::Trivial | WorkKind::Bugfix => first(&[Green]),
            WorkKind::Feature | WorkKind::Design => first(&[Red, Green, Mutations]),
        },
        Stage::Fix { .. } => first(&[Green]),
        Stage::Review { .. } if !open_findings => first(&[ReviewClean]),
        Stage::FinalReview => first(&[FindingsClosed, BranchGreen]),
        _ => None,
    }
}

impl CoordTool for WorkNext {
    type Args = WorkNextArgs;
    const NAME: &'static str = "work_next";
    const DESCRIPTION: &'static str = "The task to work on now, its stage, the gate it waits on, its last run, the skill of its stage and a recap. The same after a compaction.";
    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        a: WorkNextArgs,
    ) -> BoxFuture<'a, Result<String, Fail>> {
        Box::pin(async move {
            who.me()?;
            let asked = a.task.or_else(|| who.task().map(str::to_owned));
            let kept = super::kept::of_answer(coord).await?;
            let answer = kept
                .read(coord.db(), move |c, kept| {
                    let id = match &asked {
                        Some(id) => id.clone(),
                        None => c
                            .query_row(
                                "select id from entity where kind = 'task' and retired_tx is null \
                                 and json_extract(data, '$.stage.word') is not null \
                                 and json_extract(data, '$.stage.word') != 'finish' order by n limit 1",
                                [],
                                |r| r.get::<_, String>(0),
                            )
                            .map_err(|_| {
                                CoordError::from(urdr::graph::WriteError::Refused(
                                    "no task is under way: none has a process stage".into(),
                                ))
                            })?,
                    };
                    // every field below is the task's text
                    if kept.keeps(&id) {
                        return Ok(json!({ "task": Value::Null }));
                    }
                    let cur = stage::read(c, &id)?;
                    let kind = stage::kind_of(c, &id)?;
                    let met: Vec<GateName> = stage::gates_met(c, &id)?
                        .into_iter()
                        .map(|(g, _)| g)
                        .collect();
                    let open = !finding::blocking_for(c, &id)?.is_empty();
                    let last_run: Option<String> = c
                        .query_row(
                            "select r.id from link l join entity r on r.n = l.src join entity t on t.n = l.dst \
                             where t.id = ?1 and l.kind = 'ran_for' and l.tx_to = ?2 and r.kind = 'run' \
                             and r.retired_tx is null order by r.n desc limit 1",
                            (&id, urdr::graph::schema::SENTINEL),
                            |r| r.get::<_, String>(0),
                        )
                        .ok()
                        .filter(|run| !kept.keeps(run));
                    let title: Option<String> = c
                        .query_row("select title from entity where id = ?1", [&id], |r| r.get(0))
                        .ok()
                        .flatten();
                    let round = match &cur {
                        Stage::Review { round } | Stage::Fix { round, .. } => Some(*round),
                        _ => None,
                    };
                    // the reviewer's package: the newest one built for the task
                    let package: Option<Value> = match &cur {
                        Stage::Review { .. } | Stage::FinalReview => c
                            .query_row(
                                "select p.id, p.data from link l join entity p on p.n = l.src join entity t on t.n = l.dst \
                                 where t.id = ?1 and l.kind = 'package_of' and l.tx_to = ?2 \
                                 and p.kind = 'review_package' and p.retired_tx is null order by p.n desc limit 1",
                                (&id, urdr::graph::schema::SENTINEL),
                                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                            )
                            .ok()
                            .filter(|(id, _)| !kept.keeps(id))
                            .and_then(|(_, d)| serde_json::from_str(&d).ok()),
                        _ => None,
                    };
                    let word = cur.word();
                    let recap = format!(
                        "{}: {word}{}, kind {}",
                        title.as_deref().unwrap_or(&id),
                        round.map(|r| format!(" round {r}")).unwrap_or_default(),
                        kind.word()
                    );
                    // what the brief quotes of other records: each is judged, and the open task stays
                    let mut brief = proc_::brief(c, &id)?;
                    for part in ["depends", "rulings", "findings"] {
                        if let Some(list) = brief[part].as_array_mut() {
                            list.retain(|r| r["id"].as_str().is_none_or(|id| !kept.keeps(id)));
                        }
                    }
                    Ok(json!({
                        "task": id,
                        "stage": word,
                        "gate_waiting": waiting_on(&cur, kind, &met, open).map(GateName::word),
                        "last_run": last_run,
                        "skill": skill_of(&cur),
                        "package": package,
                        "recap": recap,
                        "brief": brief,
                    }))
                })
                .await
                .map_err(fail)?;
            Ok(text(&answer))
        })
    }
}

/// The skill a task in stage STAGE works with: one of the eight drgnx process skills (`skills/`), or none while the
/// task waits on someone else.
pub fn skill_of(stage: &Stage) -> Option<&'static str> {
    Some(match stage {
        // the spec is the brainstorm's end product: one skill for both
        Stage::Brainstorm | Stage::Spec => "drgnx-brainstorm",
        Stage::Plan => "drgnx-plan",
        Stage::Debug => "drgnx-debug",
        Stage::Build | Stage::Fix { .. } => "drgnx-build",
        Stage::Review { .. } | Stage::FinalReview => "drgnx-review",
        Stage::Finish => "drgnx-finish",
        Stage::Waiting { .. } => return None,
    })
}

/// This file's tools, in the order of the tool table's process rows.
pub fn tools() -> Vec<Box<dyn Tool<super::Ctx>>> {
    vec![
        guarded(WorkNext),
        guarded(Dispatch),
        guarded(ImplReport),
        guarded(ReviewFindingAdd),
        guarded(ReviewDone),
        guarded(RulingAdd),
    ]
}

#[cfg(test)]
mod tests;
