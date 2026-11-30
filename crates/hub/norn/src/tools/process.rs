//! The process tools of a bound outside agent (work tracking §5.13, "The loop as records"): `dispatch`, `impl_report`,
//! `review_finding_add`, `review_done` and `ruling_add`. Each is a record of the loop; the task's stage moves only
//! through [`crate::lifecycle::stage`], and a gate is never an argument (the hub records it from its own runs).

use mimir::{BoxFuture, Tool};
use serde_json::json;

use super::guard::{CoordTool, guarded};
use super::{Coord, Identity};
use crate::lifecycle;
use crate::lifecycle::finding;
use crate::lifecycle::stage::Tier;
use crate::write::process as proc_;

fn stub() -> Result<String, String> {
    Err("not built".into())
}

/// `dispatch`'s arguments.
#[derive(serde::Deserialize, schemars::JsonSchema)]
pub struct DispatchArgs {
    /// The task's id
    task: String,
    /// The implementer's session id
    session: String,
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
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            who.me()?;
            let _unbuilt = (coord, &a.task, &a.session, &a.tier, &a.round);
            let _unbuilt = (lifecycle::hub(), Tier::parse("standard"), proc_::brief);
            stub()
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
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            who.me()?;
            let _unbuilt = (coord, &a.task, &a.status, &a.commits, &a.concerns, &a.runs);
            stub()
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
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            who.me()?;
            let _unbuilt = (
                coord,
                &a.task,
                &a.severity,
                &a.at,
                &a.verdict,
                &a.evidence,
                &a.text,
            );
            let _unbuilt = finding::Severity::parse("minor");
            stub()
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
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            who.me()?;
            let _unbuilt = (coord, &a.task);
            stub()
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
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            who.me()?;
            let _unbuilt = (
                coord,
                &a.plan,
                &a.task,
                &a.what,
                &a.why,
                &a.cost_if_wrong,
                json!({}),
            );
            stub()
        })
    }
}

/// `work_next`'s arguments.
#[derive(serde::Deserialize, schemars::JsonSchema)]
pub struct WorkNextArgs {
    /// A task's id; omitted: the task of this session, else the first ready one
    task: Option<String>,
}

pub struct WorkNext;

impl CoordTool for WorkNext {
    type Args = WorkNextArgs;
    const NAME: &'static str = "work_next";
    const DESCRIPTION: &'static str = "The task to work on now, its stage, the gate it waits on, its last run, the skill of its stage and a recap. The same after a compaction.";
    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        a: WorkNextArgs,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            who.me()?;
            let _unbuilt = (coord, &a.task);
            stub()
        })
    }
}

/// This file's tools, in the order of [`super::OUTSIDE_PROCESS_TOOLS`].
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
