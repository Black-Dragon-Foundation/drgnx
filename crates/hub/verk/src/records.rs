//! The record tools: `records_read` (a spec or decision record by section, with its version) and `records_write`
//! (create one, or change its sections, title and status, under the matrix's `graph.change`), done by the hub's
//! `records/read` and `records/write` as the caller; and the record-conflict tools, `record_conflict_read` (a
//! conflicted record's file text and graph version) and `record_conflict_resolve` (keep one, under the matrix's
//! `graph.change`), in `runstav::methods::records`'s shapes ([`super::Hub::proposal`]).

use mimir::BoxFuture;
use mimir::Fail;
use mimir::Tool;
use runstav::methods::exec::ById;
use runstav::methods::graph::ParsedId;
use runstav::methods::records::{Keep, RecordWrite, ResolveParams};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::guard::{CoordTool, guarded};
use super::plan::actor;
use super::{Coord, Ctx, Identity};

pub struct RecordsRead;

/// `records_read`'s arguments: the record, and the answer's `next` for the page after the first (no `limit` and no
/// typed cursor, as `plan_read`: the tool list is budgeted).
#[derive(Deserialize, Serialize, JsonSchema)]
pub struct RecordsReadArgs {
    record: ParsedId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cursor: Option<String>,
}

impl CoordTool for RecordsRead {
    type Args = RecordsReadArgs;
    const NAME: &'static str = "records_read";
    const DESCRIPTION: &'static str = "A spec or decision record by section: each section's key and text, and the record's version. Paged: `next` goes in `cursor`.";
    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        args: RecordsReadArgs,
    ) -> BoxFuture<'a, Result<String, Fail>> {
        Box::pin(async move {
            let sid = actor(who, Self::NAME)?;
            let p = serde_json::to_value(&args).map_err(|e| Fail::failed(e.to_string()))?;
            Ok(coord.hub().exec(sid, "records/read", p).await?.to_string())
        })
    }
}

pub struct RecordsWrite;

impl CoordTool for RecordsWrite {
    type Args = RecordWrite;
    const NAME: &'static str = "records_write";
    const DESCRIPTION: &'static str = "Create a spec or decision record, or change its sections, title or status (needs the matrix's graph.change).";
    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        args: RecordWrite,
    ) -> BoxFuture<'a, Result<String, Fail>> {
        Box::pin(async move {
            let sid = actor(who, Self::NAME)?;
            let p = serde_json::to_value(&args).map_err(|e| Fail::failed(e.to_string()))?;
            Ok(coord.hub().exec(sid, "records/write", p).await?.to_string())
        })
    }
}

pub struct ConflictRead;

impl CoordTool for ConflictRead {
    type Args = ById;
    const NAME: &'static str = "record_conflict_read";
    const DESCRIPTION: &'static str =
        "A record both its file and the graph changed: the file's text and the graph's version.";
    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        args: ById,
    ) -> BoxFuture<'a, Result<String, Fail>> {
        Box::pin(async move {
            let who = actor(who, Self::NAME)?.to_owned();
            coord
                .hub()
                .proposal(args.id.as_str().to_owned(), None, Some(who))
                .await
        })
    }
}

pub struct ConflictResolve;

impl CoordTool for ConflictResolve {
    type Args = ResolveParams;
    const NAME: &'static str = "record_conflict_resolve";
    const DESCRIPTION: &'static str = "Resolve a conflicted record: keep the file's text or the graph's version (needs the matrix's graph.change).";
    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        args: ResolveParams,
    ) -> BoxFuture<'a, Result<String, Fail>> {
        Box::pin(async move {
            let who = actor(who, Self::NAME)?.to_owned();
            coord
                .hub()
                .proposal(
                    args.id.as_str().to_owned(),
                    Some(args.keep == Keep::File),
                    Some(who),
                )
                .await
        })
    }
}

/// This file's tools: the conflict tools, then `records_read` and `records_write` (the order of
/// [`super::CORE_TOOLS`]).
pub fn tools() -> Vec<Box<dyn Tool<Ctx>>> {
    let mut all = conflict_tools();
    all.extend(rw_tools());
    all
}

/// `record_conflict_read` and `record_conflict_resolve`.
pub fn conflict_tools() -> Vec<Box<dyn Tool<Ctx>>> {
    vec![guarded(ConflictRead), guarded(ConflictResolve)]
}

/// `records_read` and `records_write`, which every session gets.
pub fn rw_tools() -> Vec<Box<dyn Tool<Ctx>>> {
    vec![guarded(RecordsRead), guarded(RecordsWrite)]
}

/// Every tool an outside agent can be served on top of [`super::tools`], at any tier: each area's tools, once.
pub fn outside_pool() -> Vec<Box<dyn Tool<Ctx>>> {
    let mut pool = super::plan::tools();
    pool.extend(rw_tools());
    pool.extend(super::queue::tools());
    pool.extend(super::lanes::tools());
    pool.extend(super::memory::tools());
    pool.extend(super::research::tools());
    pool.extend(super::process::tools());
    pool.extend(conflict_tools());
    pool.extend(super::debug::tools());
    pool
}

/// The tools of NAMES from the pool, in that order (a name that is no pool tool, a tool of [`super::tools`], is skipped).
pub fn pick<S: AsRef<str>>(names: impl IntoIterator<Item = S>) -> Vec<Box<dyn Tool<Ctx>>> {
    let mut pool = outside_pool();
    names
        .into_iter()
        .filter_map(|name| {
            let at = pool.iter().position(|t| t.name() == name.as_ref())?;
            Some(pool.swap_remove(at))
        })
        .collect()
}

/// The tools of [`super::outside_tool_names`], in that order: what a bound outside agent gets on top of
/// [`super::tools`] at the process tier.
pub fn outside_tools() -> Vec<Box<dyn Tool<Ctx>>> {
    pick(super::outside_tool_names())
}

/// The process rows a hub session gets too (work, memory, process and streams; the plan and record tools it has
/// already).
pub fn session_area_tools() -> Vec<Box<dyn Tool<Ctx>>> {
    let has: Vec<String> = super::plan::tools()
        .iter()
        .chain(rw_tools().iter())
        .map(|t| t.name().to_owned())
        .collect();
    pick(
        super::outside_tool_names()
            .into_iter()
            .filter(|n| !has.iter().any(|h| h == n)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SessionRow;
    use mimir::ToolResult;
    use std::sync::{Arc, Mutex};

    /// A hub that keeps each conflict call it gets: the record, the keep (none for a read) and the caller.
    type Call = (String, Option<bool>, Option<String>);

    #[derive(Default)]
    struct Proposals(Mutex<Vec<Call>>);
    impl crate::Hub for Proposals {
        fn sessions(&self) -> BoxFuture<'_, Option<Vec<SessionRow>>> {
            Box::pin(async { None })
        }
        fn notify(&self) {}
        fn proposal(
            &self,
            id: String,
            accept: Option<bool>,
            session: Option<String>,
        ) -> BoxFuture<'_, Result<String, Fail>> {
            saman::lock(&self.0).push((id, accept, session));
            Box::pin(async { Ok("done".to_string()) })
        }
    }

    /// The conflict tools name their caller to the hub: a session by its sid, a bound outside agent by its `ext:` id; an
    /// outside agent with no binding is refused before the hub.
    #[test]
    fn the_conflict_tools_name_their_caller_to_the_hub() {
        saman::block_on_current(async {
            let dir = tempfile::tempdir().unwrap();
            let hub = Arc::new(Proposals::default());
            let coord = Arc::new(Coord::new(
                norn::scope::testkit::coord_at(dir.path().join("work.db")).await,
                hub.clone(),
            ));
            let session = Identity::Session {
                agent: "ada".into(),
                sid: "s1".into(),
                profile: None,
                job: None,
                task: None,
                home: dir.path().to_path_buf(),
            };
            let outside = |role| Identity::Outside {
                id: "ext:claude:7-abcdef".into(),
                kind: "claude".into(),
                home: Some(dir.path().to_path_buf()),
                role,
            };
            let all = tools();
            let read = all
                .iter()
                .find(|t| t.name() == "record_conflict_read")
                .unwrap();
            let resolve = all
                .iter()
                .find(|t| t.name() == "record_conflict_resolve")
                .unwrap();
            let read_args = serde_json::json!({"id": "record:1"});
            let resolve_args = serde_json::json!({"id": "record:1", "keep": "graph"});
            // the user binds claude agents in the folder: the guard reads the role from that binding at each call
            let root = dir.path().to_path_buf();
            coord
                .db()
                .write(
                    urdr::graph::TxMeta::new("user", urdr::graph::Class::User, "test"),
                    move |tx| {
                        Ok(norn::bindings::bind(
                            tx,
                            "claude",
                            &root,
                            norn::matrix::Role::Worker,
                        )?)
                    },
                )
                .await
                .unwrap();
            for who in [session, outside(Some(norn::matrix::Role::Worker))] {
                for (tool, args) in [(read, &read_args), (resolve, &resolve_args)] {
                    match tool.call(&(coord.clone(), who.clone()), args.clone()).await {
                        ToolResult::Ok { .. } => {}
                        _ => panic!("{} refused {who:?}", tool.name()),
                    }
                }
            }
            let kept = saman::lock(&hub.0).clone();
            let call =
                |keep: Option<bool>, who: &str| ("record:1".to_owned(), keep, Some(who.to_owned()));
            assert_eq!(
                kept,
                [
                    call(None, "s1"),
                    call(Some(false), "s1"),
                    call(None, "ext:claude:7-abcdef"),
                    call(Some(false), "ext:claude:7-abcdef"),
                ]
            );
            // a kind the user did not bind in the folder
            let unbound = Identity::Outside {
                id: "ext:codex:8-abcdef".into(),
                kind: "codex".into(),
                home: Some(dir.path().to_path_buf()),
                role: None,
            };
            match read.call(&(coord, unbound), read_args).await {
                ToolResult::Err(t) => assert!(
                    t.message
                        .contains("record_conflict_read needs the user's binding for codex agents"),
                    "{t}"
                ),
                _ => panic!("an unbound outside agent read a conflict"),
            }
            assert_eq!(saman::lock(&hub.0).len(), 4, "the hub was not asked again");
        })
    }
}
