//! The plan tools (agent system part 1, Task 21): `plan_read` (tasks with status, deps, interfaces and their reports'
//! interfaces) and `plan_write` (plans, tasks, steps and `blocks` links, under the matrix's `graph.change`), in
//! `runstav::methods::plans`'s shapes.  The hub does the work (`plans/get`, `plans/write`) as the calling session, or
//! as a bound outside agent (MP-3: the hub reads its binding again and applies the outside caps).

use mimir::Fail;
use mimir::{BoxFuture, Tool};
use runstav::methods::graph::ParsedId;
use runstav::methods::plans::WriteParams;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::guard::{CoordTool, guarded};
use super::identity::outside_refusal;
use super::{Coord, Ctx, Identity};

/// Who the hub acts as for TOOL: a session's sid, a bound outside agent's id; an unbound outside agent gets the
/// refusal that says how to be bound, and a caller with no identity is refused.
pub(super) fn actor<'a>(who: &'a Identity, tool: &str) -> Result<&'a str, Fail> {
    match who {
        Identity::Session { sid, .. } => Ok(sid),
        Identity::Outside { id, .. } if who.outside_role().is_some() => Ok(id),
        Identity::Outside { .. } => Err(Fail::needs_user(outside_refusal(tool, who))),
        Identity::None => Err(Fail::refused(
            "only an agent session the hub runs reads or writes plans",
        )),
    }
}

/// `plan_read`'s arguments: the plan, and the answer's `next` for the page after the first.  The tool takes no `limit`
/// (the hub's default page is the page) and no typed cursor: the tool list is budgeted, and the hub checks the cursor.
#[derive(Deserialize, Serialize, JsonSchema)]
pub struct PlanReadArgs {
    plan: ParsedId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cursor: Option<String>,
}

pub struct PlanRead;

impl CoordTool for PlanRead {
    type Args = PlanReadArgs;
    const NAME: &'static str = "plan_read";
    const DESCRIPTION: &'static str = "A plan: its tasks with status, deps, interfaces, steps and what their reports produced. Paged: `next` goes in `cursor`.";

    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        args: PlanReadArgs,
    ) -> BoxFuture<'a, Result<String, Fail>> {
        Box::pin(async move {
            let sid = actor(who, Self::NAME)?;
            let p = serde_json::to_value(&args).map_err(|e| Fail::failed(e.to_string()))?;
            Ok(coord.hub().exec(sid, "plans/get", p).await?.to_string())
        })
    }
}

pub struct PlanWrite;

impl CoordTool for PlanWrite {
    type Args = WriteParams;
    const NAME: &'static str = "plan_write";
    const DESCRIPTION: &'static str = "Create or change a plan's tasks, steps and dependencies (needs the matrix's graph.change).";

    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        args: WriteParams,
    ) -> BoxFuture<'a, Result<String, Fail>> {
        Box::pin(async move {
            let sid = actor(who, Self::NAME)?;
            let p = serde_json::to_value(&args).map_err(|e| Fail::failed(e.to_string()))?;
            Ok(coord.hub().exec(sid, "plans/write", p).await?.to_string())
        })
    }
}

/// This file's tools.
pub fn tools() -> Vec<Box<dyn Tool<Ctx>>> {
    vec![guarded(PlanRead), guarded(PlanWrite)]
}
