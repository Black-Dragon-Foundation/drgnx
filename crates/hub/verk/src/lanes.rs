//! The lanes' and the flake register's tools for a bound outside agent (work tracking §7): `lane_read` (a plan's lanes,
//! or one lane with its resume brief), `lane_write` (make or change a lane: its task, next step, state, waits) and
//! `flake_read` (the flake register).  The brief is the hub's (`Hub::lane_brief`, `starf::brief`).

use mimir::BoxFuture;
use mimir::Fail;
use mimir::Tool;
use serde_json::json;

use super::guard::{CoordTool, guarded};
use super::{Coord, Identity};
use norn::write::flakes;
use norn::write::lanes::{self, LanePut};

/// `lane_read`'s arguments.
#[derive(serde::Deserialize, schemars::JsonSchema)]
pub struct LaneReadArgs {
    /// The plan's head entity: its lanes
    plan: Option<String>,
    /// One lane's id: it with its resume brief
    lane: Option<String>,
}

pub struct LaneRead;

impl CoordTool for LaneRead {
    type Args = LaneReadArgs;
    const NAME: &'static str = "lane_read";
    const DESCRIPTION: &'static str =
        "A plan's lanes (branch, worktree, head, task, state), or one lane with its resume brief.";
    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        _who: &'a Identity,
        args: LaneReadArgs,
    ) -> BoxFuture<'a, Result<String, Fail>> {
        Box::pin(async move {
            let kept = super::kept::of_answer(coord).await?;
            // a lane that is kept out, or whose plan or task is, is not in the answer: its row and its brief quote them
            let ids = |l: &lanes::Lane| {
                [Some(l.id.clone()), Some(l.plan.clone()), l.current.clone()]
                    .into_iter()
                    .flatten()
            };
            let shown = |l: &lanes::Lane| ids(l).filter(|id| kept.keeps(id)).count() == 0;
            if let Some(id) = args.lane {
                let text = coord.hub().lane_brief(id.clone()).await?;
                let lane = coord
                    .db()
                    .read(move |c| Ok(lanes::get(c, &id)?))
                    .await
                    .map_err(crate::fail::of_coord)?;
                kept.judge(lane.iter().flat_map(ids).collect())
                    .await
                    .map_err(crate::fail::of_coord)?;
                let out = lane.as_ref().is_some_and(|l| !shown(l));
                let brief = if out { String::new() } else { text };
                let lane = lane.filter(|_| !out).map(|l| l.to_json());
                return Ok(json!({"lane": lane, "brief": brief}).to_string());
            }
            let plan = args.plan;
            let all = coord
                .db()
                .read(move |c| Ok(lanes::list(c, plan.as_deref())?))
                .await
                .map_err(crate::fail::of_coord)?;
            kept.judge(all.iter().flat_map(ids).collect())
                .await
                .map_err(crate::fail::of_coord)?;
            let all: Vec<serde_json::Value> = all
                .iter()
                .filter(|l| shown(l))
                .map(lanes::Lane::to_json)
                .collect();
            Ok(json!({ "lanes": all }).to_string())
        })
    }
}

pub struct LaneWrite;

impl CoordTool for LaneWrite {
    type Args = LanePut;
    const NAME: &'static str = "lane_write";
    const DESCRIPTION: &'static str = "Make or change your lane of a plan (plan, name; a new one needs branch, worktree, base): current task, next_step, state, waits_for, last_run.";
    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        mut args: LanePut,
    ) -> BoxFuture<'a, Result<String, Fail>> {
        Box::pin(async move {
            if args.agent.is_none()
                && let Identity::Outside { id, .. } = who
            {
                args.agent = Some(id.clone());
            }
            let id = coord
                .db()
                .write(who.tx_meta("mcp:lane_write"), move |tx| {
                    Ok(lanes::put(tx, args)?)
                })
                .await
                .map_err(crate::fail::of_coord)?;
            coord.hub().notify();
            Ok(json!({ "id": id }).to_string())
        })
    }
}

pub struct FlakeRead;

impl CoordTool for FlakeRead {
    type Args = runstav::methods::Empty;
    const NAME: &'static str = "flake_read";
    const DESCRIPTION: &'static str = "The flake register: tests that failed where nothing touched them, with their runs, owner and state.";
    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        _who: &'a Identity,
        _args: runstav::methods::Empty,
    ) -> BoxFuture<'a, Result<String, Fail>> {
        Box::pin(async move {
            coord
                .db()
                .read(|c| {
                    let all: Vec<serde_json::Value> = flakes::list(c)?
                        .iter()
                        .map(flakes::Flake::to_json)
                        .collect();
                    Ok(json!({ "flakes": all }))
                })
                .await
                .map(|v| v.to_string())
                .map_err(crate::fail::of_coord)
        })
    }
}

/// This file's tools, in the order of [`super::OUTSIDE_WORK_TOOLS`].
pub fn tools() -> Vec<Box<dyn Tool<super::Ctx>>> {
    vec![guarded(LaneRead), guarded(LaneWrite), guarded(FlakeRead)]
}
