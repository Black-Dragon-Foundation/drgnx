//! Jobs: every change answers the job summary the cockpit and `drgnx job` read.

use super::agents::ById;
use super::matrix::Limit;
use super::method;
use crate::registry::Method;
use crate::types::{
    AbsPath, Bounded, CardAction, Cursor, Delta, Id, PlanId, Prompt, StringOrNumber, TaskRef, Text,
    null_as_empty,
};
use schemars::JsonSchema;
use serde::de::{self, Deserializer};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// What gates a job's merge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub enum MergeGate {
    #[serde(rename = "review")]
    Review,
    #[serde(rename = "review+accept")]
    ReviewAccept,
}

/// A job as `drgnx-job-summary` has it.  Its lists are `[]` when empty, also when the backend sent `null`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_1000)]
pub struct JobSummary {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    /// The plan's own limits by unit (its budget): none when it has none.
    #[serde(
        default,
        deserialize_with = "null_as_empty",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub limits: Vec<Limit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimate: Option<Value>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub warnings: Vec<Value>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub tasks: Vec<Value>,
    /// The run order: task numbers.
    #[serde(default, deserialize_with = "null_as_empty")]
    pub order: Vec<Value>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub agents: Vec<Value>,
    /// Open cards.
    #[serde(default, deserialize_with = "null_as_empty")]
    pub cards: Vec<Value>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub messages: Vec<Value>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub decisions: Vec<Value>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub permissions: Vec<Value>,
}

/// `job/status`'s answer: one job (its lists are small by nature: each has the cap of [`JobSummary`], the size of one
/// job's plan), or a page of every job.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
#[serde(untagged)]
#[schemars(transform = crate::cap::lists_256)]
pub enum JobStatusResult {
    One(Box<JobSummary>),
    All {
        /// A page of the jobs, by id.
        #[serde(default, deserialize_with = "null_as_empty")]
        #[schemars(length(max = 100))]
        jobs: Vec<JobSummary>,
        /// The `cursor` of the next page; missing at the end.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        next: Option<Cursor>,
        /// How many jobs follow this page.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remaining: Option<u64>,
    },
}

/// How many jobs `job/status` (every job) answers in a page when `limit` is not given.
pub const JOB_STATUS_DEFAULT_LIMIT: u32 = 20;

/// The most jobs that `limit` of `job/status` may ask for.
pub const JOB_STATUS_MAX_LIMIT: u32 = 100;

impl<'de> Deserialize<'de> for JobStatusResult {
    /// An object with `jobs` is every job; anything else must be one.  What does not fit says where, in its message.
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct All {
            #[serde(default, deserialize_with = "null_as_empty")]
            jobs: Vec<JobSummary>,
            #[serde(default)]
            next: Option<Cursor>,
            #[serde(default)]
            remaining: Option<u64>,
        }
        fn at<E: de::Error>(e: serde_path_to_error::Error<serde_json::Error>) -> E {
            E::custom(format!("{}: {}", e.path(), e.inner()))
        }
        let v = Value::deserialize(d)?;
        if v.get("jobs").is_some() {
            serde_path_to_error::deserialize::<_, All>(&v)
                .map(|a| JobStatusResult::All {
                    jobs: a.jobs,
                    next: a.next,
                    remaining: a.remaining,
                })
                .map_err(at)
        } else {
            serde_path_to_error::deserialize::<_, JobSummary>(&v)
                .map(|j| JobStatusResult::One(Box::new(j)))
                .map_err(at)
        }
    }
}

/// A plan: its entity in the graph, or (until the records move into the graph) its file, which the runner imports
/// first.  The entity is a `plan:` id, so what is neither (a remote (TRAMP) name, a relative path) is refused.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(untagged)]
pub enum PlanRef {
    File(AbsPath),
    Entity(PlanId),
}

/// A task's number in its plan: `8`, or `22b`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(untagged)]
pub enum TaskNo {
    Num(u64),
    Name(Bounded<String, 16>),
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct ProposeParams {
    /// The plan.
    pub plan: PlanRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<AbsPath>,
    /// The plan's limits by unit, one per unit (none leaves them as they are; empty clears).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<Bounded<Vec<Limit>, 5>>,
    /// Approve at once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<MergeGate>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct StartTaskParams {
    pub plan: PlanRef,
    /// The task's number in the plan.
    pub n: TaskNo,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<MergeGate>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct ReassignParams {
    pub task: TaskRef,
    pub profile: Bounded<String, 128>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct BlockParams {
    pub task: TaskRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<Text>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct ByTask {
    pub task: TaskRef,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct OrderParams {
    pub task: TaskRef,
    pub delta: Delta,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct WithLimits {
    pub id: Id,
    /// The plan's limits by unit, one per unit: none leaves them as they are, empty clears them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<Bounded<Vec<Limit>, 5>>,
}

fn check_with_limits(p: &WithLimits) -> Result<(), crate::wire::Error> {
    p.limits
        .as_ref()
        .map_or(Ok(()), |l| super::timeline::check_limits(l))
}

fn check_propose(p: &ProposeParams) -> Result<(), crate::wire::Error> {
    p.limits
        .as_ref()
        .map_or(Ok(()), |l| super::timeline::check_limits(l))
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct CardParams {
    pub card: u64,
    pub action: CardAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arg: Option<StringOrNumber>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct ReplyParams {
    pub message: u64,
    pub text: Prompt,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct ByMessage {
    pub message: u64,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct StatusParams {
    /// One job; every job without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<Id>,
    /// With its decision log.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decisions: Option<bool>,
    /// With no `id`: how many jobs at most, 1 to [`JOB_STATUS_MAX_LIMIT`]; [`JOB_STATUS_DEFAULT_LIMIT`] when not given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// With no `id`: the `next` of the page before; the same `decisions` must come with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Cursor>,
}

pub(crate) fn methods() -> Vec<Method> {
    vec![
        method!(
            "job/propose", JobPropose(ProposeParams) -> JobSummary,
            size: Small,
            classes: [User], writes: true, program: AsAgent,
            doc: "a job from a plan, proposed (approved at once with auto), with optional limits by unit on its plan",
            check: check_propose,
        ),
        method!(
            "job/start-task", JobStartTask(StartTaskParams) -> JobSummary,
            size: Small,
            classes: [User], writes: true, program: Asks,
            doc: "Start as Job: task n of a plan and the tasks it needs, proposed; the plan is only read",
        ),
        method!(
            "job/reassign", JobReassign(ReassignParams) -> JobSummary,
            size: Small,
            classes: [User], writes: true, program: Never,
            doc: "a task goes to another profile (the Work graph)",
        ),
        method!(
            "job/block", JobBlock(BlockParams) -> JobSummary,
            size: Small,
            classes: [User], writes: true, program: Never,
            doc: "a task waits for the user, with a reason (the Work graph)",
        ),
        method!(
            "job/unblock", JobUnblock(ByTask) -> JobSummary,
            size: Small,
            classes: [User], writes: true, program: Never,
            doc: "a blocked task may run again (the Work graph)",
        ),
        method!(
            "job/order", JobOrder(OrderParams) -> JobSummary,
            size: Small,
            classes: [User], writes: true, program: Asks,
            doc: "a task moves in its job's run order (the Work graph)",
        ),
        method!(
            "job/approve", JobApprove(WithLimits) -> JobSummary,
            size: Small,
            classes: [User], writes: true, program: Answer,
            doc: "a proposed job runs, with optional limits by unit on its plan",
            check: check_with_limits,
        ),
        method!(
            "job/stop", JobStop(ById) -> JobSummary,
            size: Small,
            classes: [User], writes: true, program: Never,
            doc: "a job's agents stop and it waits",
        ),
        method!(
            "job/resume", JobResume(WithLimits) -> JobSummary,
            size: Small,
            classes: [User], writes: true, program: Answer,
            doc: "a stopped job runs again, with optional new limits by unit on its plan",
            check: check_with_limits,
        ),
        method!(
            "job/card", JobCard(CardParams) -> JobSummary,
            size: Small,
            classes: [User], writes: true, program: Answer,
            doc: "the user's action on a card (once: a settled card is an error)",
        ),
        method!(
            "job/reply", JobReply(ReplyParams) -> bool,
            size: Small,
            classes: [User], writes: true, program: Answer,
            doc: "the user's answer to an agent's message",
        ),
        method!(
            "job/dismiss", JobDismiss(ByMessage) -> bool,
            size: Small,
            classes: [User], writes: true, program: Never,
            doc: "a message acted on without an answer",
        ),
        method!(
            "job/status", JobStatus(StatusParams) -> JobStatusResult,
            size: Paged { default: JOB_STATUS_DEFAULT_LIMIT, max: JOB_STATUS_MAX_LIMIT },
            classes: [User], writes: false, program: Free,
            doc: "one job (with its decision log when asked), or a page of every job (limit, cursor; next and remaining in the answer)",
        ),
    ]
}
