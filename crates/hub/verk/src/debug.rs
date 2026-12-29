//! The debugger's tools for agents (graphical debugging spec §19.5, D4: a partner agent).  The hub checks each call
//! against the matrix's `debug.*` rows for the calling session (`debug.read`, `debug.probe`, `debug.fork`,
//! `debug.live-eval`, `debug.drive`; an Ask is a card, never a prompt) and acts: reads of the user's sessions and
//! recorded runs, probes and breakpoints marked as the agent's, what-if forks (sealed), and, only where the rows allow
//! it, an evaluate or a step in the user's live session.  The user's own step wins: a step names the stop it was
//! read at, and a session that has moved on since refuses it.  The edit history (`history/*`) stays the user's: no
//! tool here reaches it.  Hypotheses are `debug_hypothesis` records; a fix is offered (a card) only after it passed
//! its predicate in a fresh fork.

use mimir::Fail;
use mimir::{BoxFuture, Tool};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::guard::{CoordTool, guarded};
use super::{Coord, Ctx, Identity};

/// `debug_read`: what to read.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadArgs {
    /// sessions, runs (ROOT's), run (RUN's stops, hits), stop (RUN's STOP: frames, values), fork (FORK), heap (the
    /// objects reached from EXPR in DEBUG_SESSION's FRAME, the selected one by default, at its stop)
    pub what: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debug_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork: Option<String>,
}

/// `debug_probe`: a probe or a breakpoint of yours in the user's session.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProbeArgs {
    pub root: String,
    /// probe (EXPR each time PATH:LINE runs), breakpoint (at PATH:LINE), remove (your ID)
    pub op: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

/// `debug_fork`: a what-if fork of a recorded run.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForkArgs {
    pub run: String,
    /// {stop: N} or {path, line, hit}
    pub at: Value,
    /// {value: {path: [names], text}}; none replays
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<Value>,
    /// stop, exit or {probe: ID}
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<Value>,
}

/// `debug_start`: a session in a debug job.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StartArgs {
    pub root: String,
    /// A name or id of root's launch.json configuration
    pub config: String,
    /// The project file's stage that builds it
    pub stage: String,
}

/// `debug_live`: the user's live session.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LiveArgs {
    /// From debug op=read
    pub debug_session: String,
    /// evaluate (EXPR), continue, next, step-in, step-out
    pub op: String,
    /// The epoch you read; refused if the user moved on
    pub epoch: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expr: Option<String>,
}

/// `debug_hypothesis`: one hypothesis of the investigation.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HypothesisArgs {
    pub root: String,
    /// To change one you recorded
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub title: String,
    /// open, confirmed, rejected
    pub state: String,
    /// run R stop N, run R probe P hit N, fork F
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<String>,
}

/// `debug_fix`: a fix, checked in a fresh fork before it is offered.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FixArgs {
    pub hypothesis: String,
    pub run: String,
    /// Changed files
    pub files: Vec<FixFile>,
    /// {exception: PATH:LINE} (not raised there) or {probe: PATH:LINE, expr, not} (EXPR never NOT); and exit 0
    pub predicate: Value,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FixFile {
    pub path: String,
    pub text: String,
}

macro_rules! debug_tool {
    ($ty:ident, $args:ty, $name:literal, $desc:literal) => {
        pub struct $ty;
        impl CoordTool for $ty {
            type Args = $args;
            const NAME: &'static str = $name;
            const DESCRIPTION: &'static str = $desc;
            fn run<'a>(
                &'a self,
                coord: &'a Coord,
                who: &'a Identity,
                args: $args,
            ) -> BoxFuture<'a, Result<String, Fail>> {
                Box::pin(async move {
                    // a session by its sid, a bound outside agent by its `ext:` id
                    let sid = super::plan::actor(who, $name)?;
                    let args =
                        serde_json::to_value(args).map_err(|e| Fail::failed(e.to_string()))?;
                    coord.hub().debug(sid, $name, args).await
                })
            }
        }
    };
}

debug_tool!(
    DebugRead,
    ReadArgs,
    "debug_read",
    "Read debug sessions, recorded runs, their stops and values, or a fork."
);
debug_tool!(
    DebugProbe,
    ProbeArgs,
    "debug_probe",
    "Add or remove your probe or breakpoint in the user's debug session."
);
debug_tool!(
    DebugFork,
    ForkArgs,
    "debug_fork",
    "Fork a recorded run (sealed) at a point, maybe change a value, and run on."
);
debug_tool!(
    DebugLive,
    LiveArgs,
    "debug_live",
    "Evaluate in or step the user's live session, if allowed."
);
debug_tool!(
    DebugStart,
    StartArgs,
    "debug_start",
    "Start a debug session whose program runs in a job on a runner."
);
debug_tool!(
    DebugHypothesis,
    HypothesisArgs,
    "debug_hypothesis",
    "Record or update a hypothesis with its evidence."
);
debug_tool!(
    DebugFix,
    FixArgs,
    "debug_fix",
    "Check a fix in a fresh fork; only a passing fix is offered to the user."
);

/// This file's tools.
pub fn tools() -> Vec<Box<dyn Tool<Ctx>>> {
    vec![
        guarded(DebugRead),
        guarded(DebugProbe),
        guarded(DebugFork),
        guarded(DebugLive),
        guarded(DebugHypothesis),
        guarded(DebugFix),
        guarded(DebugStart),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Hub, SessionRow};
    use mimir::ToolResult;
    use std::sync::{Arc, Mutex};

    /// A hub that keeps each debugger call it gets.
    #[derive(Default)]
    struct Calls(Mutex<Vec<(String, String, Value)>>);
    impl Hub for Calls {
        fn sessions(&self) -> BoxFuture<'_, Option<Vec<SessionRow>>> {
            Box::pin(async { None })
        }
        fn notify(&self) {}
        fn debug(
            &self,
            sid: &str,
            op: &'static str,
            args: Value,
        ) -> BoxFuture<'_, Result<String, Fail>> {
            saman::lock(&self.0).push((sid.to_owned(), op.to_owned(), args));
            Box::pin(async { Ok("done".to_string()) })
        }
    }

    /// Each debugger tool reaches the hub as the calling session, with its name and its arguments; an outside agent
    /// is refused before the hub.
    #[test]
    fn each_debugger_tool_reaches_the_hub_as_its_session() {
        saman::block_on_current(async {
            let dir = tempfile::tempdir().unwrap();
            let hub = Arc::new(Calls::default());
            let coord = Arc::new(Coord::new(
                norn::scope::testkit::coord_at(dir.path().join("work.db")).await,
                hub.clone(),
            ));
            let who = Identity::Session {
                agent: "ada".into(),
                sid: "s1".into(),
                profile: None,
                job: None,
                task: None,
                home: dir.path().to_path_buf(),
            };
            let all = tools();
            let names: Vec<&str> = all.iter().map(|t| t.name()).collect();
            assert_eq!(
                names,
                [
                    "debug_read",
                    "debug_probe",
                    "debug_fork",
                    "debug_live",
                    "debug_hypothesis",
                    "debug_fix",
                    "debug_start"
                ]
            );
            let live = all.iter().find(|t| t.name() == "debug_live").unwrap();
            let args = serde_json::json!({"debug_session": "d1", "op": "next", "epoch": 3});
            live.check(&args).unwrap();
            match live.call(&(coord.clone(), who), args.clone()).await {
                ToolResult::Ok { .. } => {}
                _ => panic!("debug_live was not answered"),
            }
            assert_eq!(
                *saman::lock(&hub.0),
                [("s1".to_owned(), "debug_live".to_owned(), args)]
            );
            // a step must name the stop it was read at
            assert!(
                live.check(&serde_json::json!({"debug_session": "d1", "op": "next"}))
                    .is_err()
            );
            let read = all.iter().find(|t| t.name() == "debug_read").unwrap();
            // a heap graph: an expression in a stopped session's frame
            read.check(&serde_json::json!({
                "what": "heap", "debug_session": "d1", "expr": "ring", "frame": 1000
            }))
            .unwrap();
        })
    }

    /// A bound outside agent reaches the hub's debugger as its `ext:` id (the hub reads its binding again and applies the
    /// caps); one with no binding is refused here, before the hub, with the text that says how to be bound.
    #[test]
    fn an_outside_agent_reaches_the_debugger_as_its_ext_id_and_an_unbound_one_does_not() {
        saman::block_on_current(async {
            let dir = tempfile::tempdir().unwrap();
            let hub = Arc::new(Calls::default());
            let coord = Arc::new(Coord::new(
                norn::scope::testkit::coord_at(dir.path().join("work.db")).await,
                hub.clone(),
            ));
            let outside = |role| Identity::Outside {
                id: "ext:claude:7-abcdef".into(),
                kind: "claude".into(),
                home: Some(dir.path().to_path_buf()),
                role,
            };
            let all = tools();
            let read = all.iter().find(|t| t.name() == "debug_read").unwrap();
            let args = serde_json::json!({"what": "sessions"});
            match read
                .call(&(coord.clone(), outside(None)), args.clone())
                .await
            {
                ToolResult::Err(t) => assert!(
                    t.message
                        .contains("debug_read needs the user's binding for claude agents"),
                    "{t}"
                ),
                _ => panic!("an unbound outside agent read the debugger"),
            }
            assert!(saman::lock(&hub.0).is_empty(), "the hub was not asked");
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
            match read
                .call(
                    &(coord, outside(Some(norn::matrix::Role::Worker))),
                    args.clone(),
                )
                .await
            {
                ToolResult::Ok { .. } => {}
                _ => panic!("a bound outside agent was refused the debugger"),
            }
            assert_eq!(
                *saman::lock(&hub.0),
                [(
                    "ext:claude:7-abcdef".to_owned(),
                    "debug_read".to_owned(),
                    args
                )]
            );
        })
    }
}
