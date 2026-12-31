//! The memory tools: what an agent writes is a fact or an observation, a rule needs the user's words, a lean body is
//! refused, a candidate waits for the user, and a forgotten memory keeps its history.
//! test-pattern: D (a temp work.db behind the tools, called as a session).

use std::path::PathBuf;
use std::sync::Arc;

use mimir::ToolResult;
use serde_json::{Value, json};

use super::*;
use crate::{Coord, Hub, SessionRow};

/// A folder stands for the project of its name; `/` stands for none.
struct NoHub;

impl Hub for NoHub {
    fn sessions(&self) -> BoxFuture<'_, Option<Vec<SessionRow>>> {
        Box::pin(async { None::<Vec<SessionRow>> })
    }
    fn notify(&self) {}
    fn project_scope(
        &self,
        home: Option<PathBuf>,
    ) -> BoxFuture<'_, Result<Option<String>, mimir::Fail>> {
        let name = home.and_then(|h| h.file_name().map(|n| n.to_string_lossy().into_owned()));
        Box::pin(async move { Ok(name) })
    }
}

fn me() -> Identity {
    Identity::Session {
        agent: "s-1".into(),
        sid: "s1".into(),
        profile: None,
        job: None,
        task: None,
        home: PathBuf::from("/w"),
    }
}

async fn call(ctx: &super::super::Ctx, name: &str, args: Value) -> Result<Value, String> {
    let all = tools();
    let tool = all
        .iter()
        .find(|t| t.name() == name)
        .unwrap_or_else(|| panic!("no tool {name}"));
    if let Err(e) = tool.check(&args) {
        return Err(e.to_string());
    }
    match tool.call(ctx, args).await {
        ToolResult::Ok { text, .. } | ToolResult::Rich { text, .. } => {
            Ok(serde_json::from_str(&text).unwrap_or(Value::String(text)))
        }
        ToolResult::Err(fail) => Err(fail.to_string()),
    }
}

async fn world() -> (tempfile::TempDir, super::super::Ctx) {
    let dir = tempfile::tempdir().unwrap();
    let coord = Coord::new(
        norn::scope::testkit::coord_at(dir.path().join("work.db")).await,
        Arc::new(NoHub),
    );
    (dir, (Arc::new(coord), me()))
}

fn memory(name: &str, extra: Value) -> Value {
    let mut v = json!({
        "name": name,
        "description": format!("what {name} says"),
        "body": "The slot queue holds every build run of the desktop.",
        "type": "project",
    });
    v.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    v
}

fn me_in(home: &str) -> Identity {
    let mut who = me();
    if let Identity::Session { home: at, .. } = &mut who {
        *at = PathBuf::from(home);
    }
    who
}

/// (2026-12-31: a note of one project reached the agents of another) A memory with no scope stays in its project; `org`
/// is read by every project and only a write that names it goes there.
#[test]
fn a_memory_with_no_scope_stays_in_its_project() {
    saman::block_on_current(async {
        let (_d, ctx) = world().await;
        let of = |home: &str| (ctx.0.clone(), me_in(home));
        let (one, two, none) = (of("/p/one"), of("/p/two"), of("/"));
        let note =
            |name: &str, said: &str| memory(name, json!({"description": said, "body": said}));
        let own = call(
            &one,
            "memory_write",
            note("builders", "one runs four builders"),
        )
        .await
        .unwrap();
        let shown = call(&one, "memory_read", json!({"id": own["id"]}))
            .await
            .unwrap();
        assert_eq!(shown["memory"]["scope"], "project:one");
        let mut wide = note("host", "the code host is shared by all");
        wide["scope"] = json!("org");
        call(&one, "memory_write", wide).await.unwrap();
        let names = |v: Value| -> Vec<String> {
            let rows = v["memories"].as_array().cloned().unwrap_or_default();
            rows.iter()
                .filter_map(|r| r["name"].as_str().map(str::to_owned))
                .collect()
        };
        let listed = call(&two, "memory_read", json!({})).await.unwrap();
        assert_eq!(names(listed), ["host"]);
        let listed = call(&one, "memory_read", json!({})).await.unwrap();
        assert_eq!(names(listed), ["builders", "host"]);
        let missing = call(&two, "memory_read", json!({"name": "builders"})).await;
        assert!(missing.is_err(), "{missing:?}");
        let forgot = json!({"name": "builders", "reason": "not ours"});
        assert!(call(&two, "memory_forget", forgot).await.is_err());
        let refused = call(
            &none,
            "memory_write",
            note("lost", "no folder of a project"),
        )
        .await
        .unwrap_err();
        assert!(refused.contains("scope"), "{refused}");
    })
}

#[test]
fn an_agents_memory_is_a_fact_and_a_rule_needs_words() {
    saman::block_on_current(async {
        let (_d, ctx) = world().await;
        let fact = call(
            &ctx,
            "memory_write",
            memory("slot-queue", json!({"type": "feedback"})),
        )
        .await
        .unwrap();
        let id = fact["id"].as_str().unwrap().to_owned();
        let shown = call(&ctx, "memory_read", json!({"id": id})).await.unwrap();
        assert_eq!(shown["memory"]["authority"], "fact");
        let rule = call(
            &ctx,
            "memory_write",
            memory(
                "never-force",
                json!({"type": "feedback", "words": "never force push to the release branch"}),
            ),
        )
        .await
        .unwrap();
        let shown = call(&ctx, "memory_read", json!({"id": rule["id"]}))
            .await
            .unwrap();
        assert_eq!(shown["memory"]["authority"], "rule");
    })
}

#[test]
fn a_second_copy_under_a_new_name_is_refused_and_a_write_of_the_same_name_updates() {
    saman::block_on_current(async {
        let (_d, ctx) = world().await;
        let first = json!({"description": "the desktop builds and tests"});
        let made = call(
            &ctx,
            "memory_write",
            memory("desktop-builder", first.clone()),
        )
        .await
        .unwrap();
        assert_eq!(made["created"], true);
        // the same name is the same fact: an update, not a second record
        let again = call(
            &ctx,
            "memory_write",
            memory("desktop-builder", first.clone()),
        )
        .await
        .unwrap();
        assert_eq!(
            (again["id"].clone(), again["created"].clone()),
            (made["id"].clone(), json!(false))
        );
        // another name for the same fact is refused, naming the memory to update
        let refused = call(
            &ctx,
            "memory_write",
            memory("desktop-builds", first.clone()),
        )
        .await
        .unwrap_err();
        assert!(
            refused.contains("desktop-builder") && refused.contains("new=true"),
            "{refused}"
        );
        // a different fact is no copy
        call(
            &ctx,
            "memory_write",
            memory("never-force", json!({"description": "never force push"})),
        )
        .await
        .unwrap();
        // the writer says it is another fact
        let mut other = memory("desktop-builds", first);
        other["new"] = json!(true);
        call(&ctx, "memory_write", other).await.unwrap();
    })
}

#[test]
fn a_memory_entity_is_titled_with_its_name_and_its_description_so_its_vector_covers_both() {
    saman::block_on_current(async {
        let (_d, ctx) = world().await;
        let made = call(
            &ctx,
            "memory_write",
            memory(
                "slot-queue",
                json!({"description": "the desktop takes runs in turn"}),
            ),
        )
        .await
        .unwrap();
        let id = made["id"].as_str().unwrap().to_owned();
        let title = ctx
            .0
            .db()
            .read(move |c| Ok(urdr::graph::entity::by_id(c, &id)?.and_then(|e| e.title)))
            .await
            .unwrap();
        assert_eq!(
            title.as_deref(),
            Some("slot-queue. the desktop takes runs in turn")
        );
    })
}

#[test]
fn a_lean_body_and_an_identity_argument_are_refused() {
    saman::block_on_current(async {
        let (_d, ctx) = world().await;
        let e = call(
            &ctx,
            "memory_write",
            memory("lean", json!({"body": "as noted above, it works"})),
        )
        .await
        .unwrap_err();
        assert!(e.contains("as noted above"), "{e}");
        let e = call(&ctx, "memory_write", memory("who", json!({"agent": "s-2"})))
            .await
            .unwrap_err();
        assert!(e.contains("agent"), "{e}");
    })
}

#[test]
fn a_candidate_waits_for_the_user_and_is_not_confirmed_by_an_agent() {
    saman::block_on_current(async {
        let (_d, ctx) = world().await;
        let c = call(
            &ctx,
            "memory_write",
            memory("maybe", json!({"candidate": true})),
        )
        .await
        .unwrap();
        let list = call(&ctx, "memory_read", json!({"candidates": true}))
            .await
            .unwrap();
        assert_eq!(list["memories"].as_array().unwrap().len(), 1, "{list}");
        assert_eq!(list["memories"][0]["authority"], "observation");
        let e = call(&ctx, "memory_read", json!({"id": c["id"], "confirm": true}))
            .await
            .unwrap_err();
        assert!(e.contains("user"), "{e}");
    })
}

#[test]
fn a_forgotten_memory_keeps_its_history_and_a_reason() {
    saman::block_on_current(async {
        let (_d, ctx) = world().await;
        let w = call(&ctx, "memory_write", memory("old", json!({})))
            .await
            .unwrap();
        let e = call(&ctx, "memory_forget", json!({"id": w["id"], "reason": ""}))
            .await
            .unwrap_err();
        assert!(e.contains("reason"), "{e}");
        let f = call(
            &ctx,
            "memory_forget",
            json!({"id": w["id"], "reason": "it was wrong"}),
        )
        .await
        .unwrap();
        assert_eq!(f["state"], "invalid");
        let shown = call(&ctx, "memory_read", json!({"id": w["id"]}))
            .await
            .unwrap();
        assert_eq!(shown["memory"]["state"], "invalid");
        assert_eq!(
            shown["memory"]["body"],
            "The slot queue holds every build run of the desktop."
        );
    })
}

#[test]
fn a_read_of_a_memory_that_is_not_there_says_so() {
    saman::block_on_current(async {
        let (_d, ctx) = world().await;
        let e = call(&ctx, "memory_read", json!({"name": "nowhere"}))
            .await
            .unwrap_err();
        assert!(
            e.contains("no memory named `nowhere` in scope of your project or org"),
            "{e}"
        );
        let e = call(&ctx, "memory_read", json!({"id": "m404"}))
            .await
            .unwrap_err();
        assert!(e.contains("no memory with id `m404`"), "{e}");
    })
}

#[test]
fn research_and_recall_tools_are_in_the_outside_list_and_recall_needs_the_hub() {
    let names: Vec<String> = crate::records::outside_tools()
        .iter()
        .map(|t| t.name().to_owned())
        .collect();
    for n in [
        "memory_write",
        "memory_forget",
        "memory_read",
        "recap_write",
        "dead_end_add",
        "entity_write",
        "memory_recall",
        "research_recall",
        "why",
        "source_add",
        "research_write",
        "finding_add",
    ] {
        assert!(names.iter().any(|x| x == n), "{n} is not served");
    }
    saman::block_on_current(async {
        let (_d, ctx) = world().await;
        let e = call(&ctx, "memory_recall", json!({"query": "slot queue"}))
            .await
            .unwrap_err();
        assert!(e.contains("the hub's"), "{e}");
    })
}
