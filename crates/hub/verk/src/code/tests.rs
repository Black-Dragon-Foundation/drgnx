//! The `code` tool's call: the op and the arguments are checked before the hub is asked, and a read says which memories
//! anchor what it shows.
//!
//! test-pattern: pure (A) for the checks; D (a temp work.db behind the tools) for the read.

use std::path::PathBuf;
use std::sync::Arc;

use super::*;
use crate::{Coord, Hub, SessionRow};
use serde_json::json;

/// A hub whose index answers each question with one line of code.
struct OneLine;

impl Hub for OneLine {
    fn sessions(&self) -> BoxFuture<'_, Option<Vec<SessionRow>>> {
        Box::pin(async { None::<Vec<SessionRow>> })
    }
    fn notify(&self) {}
    fn code(
        &self,
        _root: PathBuf,
        _session: Option<String>,
        _op: String,
        _args: Value,
    ) -> BoxFuture<'_, ToolResult> {
        Box::pin(async {
            ToolResult::Ok {
                text: "fn a() {}".into(),
                structured: None,
            }
        })
    }
}

async fn text_of(tool: &dyn Tool<Ctx>, ctx: &Ctx, args: Value) -> String {
    match tool.call(ctx, args).await {
        ToolResult::Ok { text, .. } | ToolResult::Rich { text, .. } => text,
        ToolResult::Err(e) => panic!("{e}"),
    }
}

#[test]
fn a_read_of_anchored_code_adds_one_line_per_record() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let db = norn::scope::testkit::coord_at(dir.path().join("work.db")).await;
        let who = Identity::Session {
            agent: "s-1".into(),
            sid: "s1".into(),
            profile: None,
            job: None,
            task: None,
            home: PathBuf::from("/w/proj"),
        };
        let ctx: Ctx = (Arc::new(Coord::new(db, Arc::new(OneLine))), who);
        let read = json!({"op": "read", "args": {"path": "src/a.rs"}});
        assert_eq!(text_of(&Code, &ctx, read.clone()).await, "fn a() {}");

        let memory = crate::memory::tools();
        let write = memory
            .iter()
            .find(|t| t.name() == "memory_write")
            .expect("the memory tools write");
        let bodies = [
            "The slot queue holds every build run of the desktop.",
            "A gate records a pass only for a plain stage.",
            "The pre-commit hook refuses an absolute home path.",
            "Vectors come from the engine on the graphics card.",
            "Each worktree of the index is an overlay of the base.",
            "A deny list that is broken stops every search.",
        ];
        for (n, body) in bodies.iter().enumerate() {
            text_of(
                write.as_ref(),
                &ctx,
                json!({
                    "name": format!("fact-{n}"),
                    "description": format!("fact number {n}"),
                    "body": body,
                    "type": "project",
                    "new": true,
                    "anchors": ["file:src/a.rs"],
                }),
            )
            .await;
        }

        let said = text_of(&Code, &ctx, read).await;
        let lines: Vec<&str> = said.lines().collect();
        assert_eq!(lines.len(), 7, "{said}");
        assert_eq!(lines[0], "fn a() {}");
        assert!(
            lines[1..6].iter().all(|l| l.starts_with("memory memory:")),
            "{said}"
        );
        assert!(
            lines[6].starts_with("+1 more: memory op=read id=memory:"),
            "{said}"
        );

        // a search names no one file, and another file has no memory
        for call in [
            json!({"op": "search", "args": {"query": "x", "path": "src/a.rs"}}),
            json!({"op": "outline", "args": {"path": "src/b.rs"}}),
        ] {
            assert_eq!(text_of(&Code, &ctx, call).await, "fn a() {}");
        }
    });
}

#[test]
fn a_call_names_one_of_the_ops_and_an_object_of_arguments() {
    let t = Code;
    assert!(
        t.check(&json!({"op": "search", "args": {"query": "x"}}))
            .is_ok()
    );
    assert!(t.check(&json!({"op": "outline"})).is_ok());
    for (call, path) in [
        (json!({}), "op"),
        (json!({"op": "delete"}), "op"),
        (json!({"op": "search", "args": "x"}), "args"),
        (json!({"op": "search", "root": "/"}), "root"),
        (json!("search"), "arguments"),
    ] {
        let e = t.check(&call).unwrap_err();
        assert_eq!(e.path, path, "{call}");
    }
}

#[test]
fn the_schema_lists_every_op_and_the_description_names_each() {
    let t = Code;
    let schema = t.input_schema();
    let listed: Vec<&str> = schema["properties"]["op"]["enum"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(listed, OPS);
    for op in OPS {
        assert!(t.description().contains(op), "{op}");
    }
}

/// B1. The description is what a deferred-tool search matches and what the agent reads first: one line for each op with
/// its main arguments, and the rules that make the tool pay (worktree, search before grep, read the range).
#[test]
fn the_description_says_what_each_op_takes_and_the_rules_of_use() {
    let d = Code.description().to_owned();
    for op in OPS {
        assert!(
            d.lines().any(|l| l.starts_with(&format!("- {op}: "))),
            "no line for {op}: {d}"
        );
    }
    for word in ["worktree", "grep", "Read", "args"] {
        assert!(d.contains(word), "{word}: {d}");
    }
    assert!(d.len() >= 600 && d.len() <= 2500, "{}", d.len());
    // the schema's `args` text points at the ops' arguments too
    let schema = Code.input_schema();
    let args = schema["properties"]["args"]["description"]
        .as_str()
        .unwrap();
    assert!(args.contains("worktree") && args.contains("path"), "{args}");
}

#[test]
fn the_ops_are_the_code_rows_of_the_table() {
    let rows: Vec<&str> = crate::table::TOOL_TABLE
        .iter()
        .filter(|r| r.tool == "code")
        .map(|r| r.op)
        .collect();
    assert_eq!(rows, OPS);
}
