//! The job system's methods (`docs/guide/jobs.md`): the projects registered with the hub. Only the user registers or
//! removes a project, or lists them; an agent's connection is refused.

use super::{Empty, method};
use crate::registry::Method;
use crate::types::{AbsPath, Bounded, null_as_empty};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// `jobs/project-add`'s params: the repository (any folder in it) and its display name (default: its top folder's).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectAddParams {
    pub path: AbsPath,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<Bounded<String, 128>>,
}

/// `jobs/project-remove`'s params.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectRemoveParams {
    pub id: Bounded<String, 64>,
}

/// A registered project: the hub's id, its display name, its origin URL (empty: none) and its root commits.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub origin: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub roots: Vec<String>,
    /// The project's send mode (`jobs/project-send`): `all`, `heavy` or `none`.
    #[serde(default)]
    pub send: String,
}

/// `jobs/project-list`'s answer.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Projects {
    #[serde(default, deserialize_with = "null_as_empty")]
    pub projects: Vec<Project>,
}

/// `jobs/allow`'s params: PROJECT's CLASS allow-list (`image`, `tool`, `host`, `net` or `build-net`). With a `value` it is
/// added (`on`) or removed; without one the list is only read.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AllowParams {
    /// The project's name or id (`jobs/project-list`); the answer names the id.
    pub project: Bounded<String, 128>,
    pub class: Bounded<String, 16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Bounded<String, 256>>,
    #[serde(default = "yes")]
    pub on: bool,
}

fn yes() -> bool {
    true
}

/// `jobs/allow`'s answer: the list as it is now.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Allowed {
    pub project: String,
    pub class: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub values: Vec<String>,
    /// The `NAME@HASH` entries this change took out of the list: the older hashes of the NAME it added.
    #[serde(default, deserialize_with = "null_as_empty")]
    pub replaced: Vec<String>,
    /// The hub cannot read the list that it kept: why, in words. Nothing on it counts; the user's next entry is the new
    /// list, and the answer to it says this once more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lost: Option<String>,
}

/// `jobs/move`'s params: job JOB goes to MACHINE (`local` or a runner's name).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MoveJobParams {
    pub job: Bounded<String, 128>,
    pub machine: Bounded<String, 64>,
    /// A job that runs is stopped and queued again on MACHINE (`--restart`); without it a running job is refused.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub restart: bool,
}

/// `jobs/move`'s answer: whether the job's place changed, and what the hub did, in words.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JobMoved {
    pub moved: bool,
    pub said: String,
}

/// `jobs/force`'s params: the queued job JOB starts past the soft holds of the machines.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForceParams {
    pub job: Bounded<String, 128>,
}

/// `jobs/force`'s answer: the job, and who forced it (`user`, or `agent NAME (session SID)`).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JobForced {
    pub job: String,
    pub by: String,
}

/// `jobs/pause`'s and `jobs/resume`'s params: the job JOB.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PauseParams {
    pub job: Bounded<String, 128>,
}

/// `jobs/pause`'s and `jobs/resume`'s answer: the job, who did it, and the job's phase now, in words. A job on a runner is
/// paused only when its runner says so: until then the answer says that the runner was asked.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JobPaused {
    pub job: String,
    pub by: String,
    pub now: String,
}

/// `jobs/priority`'s params: the live jobs of JOB, or of the check tagged TAG (one of the two), go to PRIORITY
/// (`urgent`, `gate`, `author` or `background`).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PriorityParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<Bounded<String, 128>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<Bounded<String, 128>>,
    pub priority: Bounded<String, 16>,
}

/// `jobs/priority`'s answer: the ids of the jobs whose priority changed, and the priority.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Reprioritized {
    pub jobs: Vec<String>,
    pub priority: String,
    pub by: String,
}

/// `jobs/project-send`'s params: the send mode MODE (`all`, `heavy` or `none`) of PROJECT.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectSendParams {
    /// The project's name or id (`jobs/project-list`).
    pub project: Bounded<String, 128>,
    pub mode: Bounded<String, 8>,
}

/// `jobs/project-send`'s answer: the project's id, its send mode now, and who set it.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectSend {
    pub project: String,
    pub send: String,
    pub by: String,
}

pub(crate) fn methods() -> Vec<Method> {
    vec![
        method!(
            "jobs/project-add", JobsProjectAdd(ProjectAddParams) -> Project,
            size: Small,
            classes: [User], writes: true, program: Never, served_by: Runners,
            doc: "a repository registered as a project: its root commits and origin recorded; every clone and worktree of it maps to its id. A shallow clone, or the same repository registered again, is refused",
        ),
        method!(
            "jobs/project-list", JobsProjectList(Empty) -> Projects,
            size: Small,
            classes: [User], writes: false, program: Free, served_by: Runners,
            doc: "the registered projects",
        ),
        method!(
            "jobs/project-remove", JobsProjectRemove(ProjectRemoveParams) -> bool,
            size: Small,
            classes: [User], writes: true, program: Never, served_by: Runners,
            doc: "a project removed from the registry, with the clones mapped to it",
        ),
        method!(
            "jobs/allow", JobsAllow(AllowParams) -> Allowed,
            size: Small,
            classes: [User], writes: true, program: Asks, served_by: Runners,
            doc: "what a project's jobs may pull or run: a value added to or removed from its image, tool, host, net or build-net allow-list, or the list read; only the user's own connection may, an agent is refused",
        ),
        method!(
            "jobs/move", JobsMove(MoveJobParams) -> JobMoved,
            size: Small,
            classes: [User, Agent], writes: true, program: Free, served_by: Runners,
            doc: "a waiting job pinned to a machine (local or a runner's name); a running one is refused naming `restart`, unless restart is set: its attempt is then stopped and the job queued again on the machine, and its record notes who, when and the attempt it ended. A machine that cannot take it (podman, arch, disk, trust) is refused with why. The user's connection always may; an agent's session needs the matrix row job.move. The job's record and one WARN line name who did it",
        ),
        method!(
            "jobs/force", JobsForce(ForceParams) -> JobForced,
            size: Small,
            classes: [User, Agent], writes: true, program: Free, served_by: Runners,
            doc: "a waiting job started past the soft holds (pressure, battery, a memory reservation held for the head); the hard limits (podman, arch, disk, trust) still refuse and the job still runs under its memory limit. The user's connection always may; an agent's session needs the matrix row job.force. The record and one WARN line name who did it",
        ),
        method!(
            "jobs/pause", JobsPause(PauseParams) -> JobPaused,
            size: Small,
            classes: [User, Agent], writes: true, program: Free, served_by: Runners,
            doc: "a queued job held until `jobs/resume` (placement skips it, `jobs why` says who paused it), or a running job's attempt frozen (the cgroup freezer; its time box keeps running). An ended job, or one that starts or is offered, is refused with its state. The user's connection always may; an agent's session needs the matrix row job.force. The record and one WARN line name who did it",
        ),
        method!(
            "jobs/resume", JobsResume(PauseParams) -> JobPaused,
            size: Small,
            classes: [User, Agent], writes: true, program: Free, served_by: Runners,
            doc: "a paused job queued again, or its frozen attempt let go on; a job that is not paused is refused. The user's connection always may; an agent's session needs the matrix row job.force",
        ),
        method!(
            "jobs/priority", JobsPriority(PriorityParams) -> Reprioritized,
            size: Small,
            classes: [User, Agent], writes: true, program: Free, served_by: Runners,
            doc: "the scheduler priority of a live job, or of every live job of the check with a tag, set to urgent, gate, author or background (a running job keeps running; only the queue's order changes). The user's connection always may; an agent's session needs the matrix row job.move",
        ),
        method!(
            "jobs/project-send", JobsProjectSend(ProjectSendParams) -> ProjectSend,
            size: Small,
            classes: [User, Agent], writes: true, program: Free, served_by: Runners,
            doc: "a project's send mode (all, heavy or none) set in its project-local settings, kept across a restart. The user's connection always may; an agent's session needs the matrix row job.send-mode. One WARN line names who did it",
        ),
    ]
}
