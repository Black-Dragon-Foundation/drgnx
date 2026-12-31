//! Lanes and the flake register (work tracking §5.5, §5.6; `docs/develop/coordination.md`, "Lanes" and "Flakes"):
//! each builder's lane of a plan with its branch, worktree, head and next step, the lane's resume brief, and the tests
//! that failed where nothing touched them.

use super::method;
use crate::registry::Method;
use crate::types::null_as_empty;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// `lanes/list`'s params: the plan whose lanes (none: every lane).
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LaneList {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
}

/// One lane.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct LaneRow {
    pub id: String,
    /// The plan's head entity.
    pub plan: String,
    pub name: String,
    #[serde(default)]
    pub agent: Option<String>,
    pub branch: String,
    pub worktree: String,
    pub base: String,
    #[serde(default)]
    pub head: Option<String>,
    #[serde(default)]
    pub uncommitted: Option<u32>,
    #[serde(default, deserialize_with = "null_as_empty")]
    #[schemars(length(max = 256))]
    pub owns: Vec<String>,
    #[serde(default)]
    pub current: Option<String>,
    #[serde(default)]
    pub next_step: Option<String>,
    #[serde(default)]
    pub last_run: Option<String>,
    #[serde(default, deserialize_with = "null_as_empty")]
    #[schemars(length(max = 256))]
    pub waits_for: Vec<String>,
    /// `working`, `waiting`, `paused`, `idle` or `closed`.
    pub state: String,
    /// What a waiting lane waits on, why it is paused or why it closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Lanes {
    #[serde(default, deserialize_with = "null_as_empty")]
    #[schemars(length(max = 256))]
    pub lanes: Vec<LaneRow>,
}

/// `lanes/brief`'s params.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LaneId {
    pub lane: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LaneBrief {
    pub brief: String,
}

/// One flake of the register.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct FlakeRow {
    pub id: String,
    /// The test's row name.
    pub test: String,
    pub first_run: String,
    pub last_run: String,
    pub count: u32,
    #[serde(default)]
    pub owner: Option<String>,
    /// `open`, `owned`, `fixed`, `proved` or `wontfix`.
    pub state: String,
    /// Fixed or proved: the commit of the fix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// Green runs with the fix in their tree since it was fixed.
    pub greens: u32,
    /// Won't fix: why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Flakes {
    #[serde(default, deserialize_with = "null_as_empty")]
    #[schemars(length(max = 1000))]
    pub flakes: Vec<FlakeRow>,
}

/// A change to the flake register.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "op", rename_all = "kebab-case", deny_unknown_fields)]
pub enum FlakeWrite {
    /// The flake of TEST is OWNER's to fix.
    Own { test: String, owner: String },
    /// The flake of TEST was fixed at COMMIT: its proof runs start (green runs whose tree has COMMIT).
    Fixed { test: String, commit: String },
    /// The flake of TEST will not be fixed, for REASON (never empty): it ends.
    Wontfix { test: String, reason: String },
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FlakeWritten {
    pub id: String,
}

pub(crate) fn methods() -> Vec<Method> {
    vec![
        method!(
            "lanes/list", LanesList(LaneList) -> Lanes,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "the lanes (of a plan, or all): branch, worktree, head, uncommitted count, task, next step, state",
        ),
        method!(
            "lanes/brief", LanesBrief(LaneId) -> LaneBrief,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "a lane's resume brief: plan and wave, branch and worktree, last run, task and next step, waits, notes, owned paths",
        ),
        method!(
            "flakes/list", FlakesList(super::Empty) -> Flakes,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "the flake register: tests that failed where nothing touched them, with their runs, owner and state",
        ),
        method!(
            "flakes/write", FlakesWrite(FlakeWrite) -> FlakeWritten,
            size: Small,
            classes: [User], writes: true, program: Never,
            doc: "the flake register changed: own a flake, mark it fixed at a commit (proved by green runs with the fix), or won't fix with a reason",
        ),
    ]
}
