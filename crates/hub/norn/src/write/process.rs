//! The loop's records (work tracking §5.13, "The loop as records"): a `dispatch` (a task sent to an implementer's
//! session with its model tier and fix round), an `impl_report` (that implementer's report), a review finding added
//! (which moves a review to its fix round), a review that found nothing, and a `ruling` (a decision of the controller,
//! which lets a waiting round go on). Each write moves the task's stage through [`crate::lifecycle::stage`]: nothing
//! else does.

use serde_json::Value;
use urdr::graph::Tx;

use crate::lifecycle::finding;
use crate::lifecycle::stage::{Stage, Tier};
use crate::lifecycle::{self, Refused};
use crate::scope::Caller;

/// A dispatch: TASK goes to SESSION at TIER, for ROUND (0: the first build).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DispatchIn {
    pub task: String,
    pub session: String,
    /// None: the caller named none, which is refused.
    pub tier: Option<Tier>,
    pub round: u8,
}

/// How an implementer ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImplStatus {
    Done,
    DoneWithConcerns,
    NeedsContext,
    Blocked,
}

impl ImplStatus {
    pub fn word(self) -> &'static str {
        match self {
            ImplStatus::Done => "done",
            ImplStatus::DoneWithConcerns => "done_with_concerns",
            ImplStatus::NeedsContext => "needs_context",
            ImplStatus::Blocked => "blocked",
        }
    }

    pub fn parse(word: &str) -> Option<ImplStatus> {
        [
            ImplStatus::Done,
            ImplStatus::DoneWithConcerns,
            ImplStatus::NeedsContext,
            ImplStatus::Blocked,
        ]
        .into_iter()
        .find(|s| s.word() == word)
    }
}

/// An implementer's report of TASK.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImplReportIn {
    pub task: String,
    pub status: ImplStatus,
    pub commits: Vec<String>,
    pub concerns: Vec<String>,
    /// The ids of the run records the implementer ran.
    pub runs: Vec<String>,
}

/// A ruling of the controller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RulingIn {
    /// The plan it is listed under, at its end.
    pub plan: Option<String>,
    /// The task whose waiting round it lets go on.
    pub task: Option<String>,
    pub what: String,
    pub why: String,
    pub cost_if_wrong: String,
}

fn stub() -> Refused {
    Refused::NoReason
}

/// A dispatch recorded; its id.
pub fn dispatch(
    tx: &mut Tx<'_>,
    d: DispatchIn,
    caller: &Caller,
    now: f64,
) -> Result<String, Refused> {
    let _unbuilt = (tx, d, caller, now);
    Err(stub())
}

/// An implementer's report recorded; its id and the stage the task is in after it (a `Done` report with the gates met
/// goes on to review).
pub fn impl_report(
    tx: &mut Tx<'_>,
    r: ImplReportIn,
    caller: &Caller,
    now: f64,
) -> Result<(String, Stage), Refused> {
    let _unbuilt = (tx, r, caller, now);
    Err(stub())
}

/// A review finding recorded; its id and the stage after it (a review that found something goes to its fix round).
pub fn finding_added(
    tx: &mut Tx<'_>,
    new: finding::New,
    caller: &Caller,
    now: f64,
) -> Result<(String, Stage), Refused> {
    let _unbuilt = (tx, new, caller, now);
    Err(stub())
}

/// The reviewer found nothing more in TASK's review: the stage goes on to its finish.
pub fn review_done(
    tx: &mut Tx<'_>,
    task: &str,
    caller: &Caller,
    now: f64,
) -> Result<Stage, Refused> {
    let _unbuilt = (tx, task, caller, now);
    Err(stub())
}

/// A ruling recorded; its id and, when it let a waiting round go on, the stage after it.
pub fn ruling(
    tx: &mut Tx<'_>,
    r: RulingIn,
    caller: &Caller,
    now: f64,
) -> Result<(String, Option<Stage>), Refused> {
    let _unbuilt = (tx, r, caller, now);
    Err(stub())
}

/// The brief of TASK (what an implementer is given): the task, the interfaces of the tasks it depends on, the
/// rulings that touch it, and the report contract.
pub fn brief(conn: &urdr::Connection, task: &str) -> Result<Value, Refused> {
    let _unbuilt = (conn, task, lifecycle::hub());
    Err(stub())
}
