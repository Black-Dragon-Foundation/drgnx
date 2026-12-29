//! `report_test` is a claim: with no run record behind it, it is the agent's word, stored as a claim that no gate reads.
//! test-pattern: D (a temp work.db behind the tools, called as a session).

use std::path::PathBuf;
use std::sync::Arc;
use urdr::graph::entity::Home;

use mimir::ToolResult;
use serde_json::{Value, json};
use urdr::graph::entity::{self, EntityNew, Origin};
use urdr::graph::{Class, TxMeta};

use crate::{Coord, Hub, Identity, SessionRow};
use norn::lifecycle::stage::{self, WorkKind};
use norn::store::CoordDb;

struct NoHub;

impl Hub for NoHub {
    fn sessions(&self) -> mimir::BoxFuture<'_, Option<Vec<SessionRow>>> {
        Box::pin(async { None::<Vec<SessionRow>> })
    }
    fn notify(&self) {}
}

fn me(task: Option<&str>) -> Identity {
    Identity::Session {
        agent: "s-1".into(),
        sid: "s1".into(),
        profile: None,
        job: None,
        task: task.map(str::to_owned),
        home: PathBuf::from("/w"),
    }
}

async fn call(ctx: &super::super::Ctx, name: &str, args: Value) -> Result<Value, String> {
    let all = super::tools();
    let tool = all.iter().find(|t| t.name() == name).unwrap();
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

fn hub() -> TxMeta {
    TxMeta::new("hub", Class::System, "test")
}

fn new(id: &str, kind: &str) -> EntityNew {
    EntityNew {
        id: id.into(),
        kind: kind.into(),
        home: Home::found(None, "a fixture"),
        title: Some(id.into()),
        status: Some(if kind == "task" { "open" } else { "done" }.into()),
        body: None,
        priority: None,
        assignee: None,
        data: json!({}),
        origin: Origin::Recorded,
        source: None,
    }
}

/// The `data` of every test event, oldest first.
async fn test_events(db: &CoordDb) -> Vec<Value> {
    db.read(|c| {
        let mut st = c.prepare("select data from event where kind = 'test' order by id")?;
        let rows = st.query_map([], |r| r.get::<_, String>(0))?;
        Ok(rows
            .map(|r| serde_json::from_str(&r.unwrap()).unwrap())
            .collect())
    })
    .await
    .unwrap()
}

#[test]
fn report_test_without_a_run_record_satisfies_no_gate() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let db = norn::scope::testkit::coord_at(dir.path().join("work.db")).await;
        let coord = Arc::new(Coord::new(db.clone(), Arc::new(NoHub)));
        db.write(hub(), |tx| {
            entity::create(tx, new("task:t1", "task"))?;
            entity::create(tx, new("run:rec-1", "run"))?;
            let hub = norn::lifecycle::caller_of(tx);
            stage::start(tx, "task:t1", WorkKind::Trivial, &hub)?;
            Ok(())
        })
        .await
        .unwrap();
        let ctx = (coord, me(Some("task:t1")));
        // an agent's word: stored, marked a claim, and the stage's green gate stays unmet
        call(
            &ctx,
            "report_test",
            json!({"command": "cargo test", "passed": 9, "failed": 0}),
        )
        .await
        .unwrap();
        // a run that is not there is refused, never taken as evidence
        let e = call(
            &ctx,
            "report_test",
            json!({"command": "cargo test", "passed": 9, "failed": 0, "run": "run:rec-nope"}),
        )
        .await
        .unwrap_err();
        assert!(e.contains("no such run"), "{e}");
        // a run the hub recorded is named, and the report says whose it is
        call(
            &ctx,
            "report_test",
            json!({"command": "cargo test", "passed": 9, "failed": 0, "run": "run:rec-1"}),
        )
        .await
        .unwrap();
        let events = test_events(&db).await;
        assert_eq!(events.len(), 2, "{events:?}");
        assert_eq!(events[0]["claim"], true, "{events:?}");
        assert!(events[0].get("run").is_none_or(Value::is_null));
        assert_eq!(events[1]["run"], "run:rec-1");
        assert!(events[1].get("claim").is_none_or(|c| c == false));
        // no report moved a gate: the stage still lacks its green run
        let gates = db
            .read(|c| Ok(stage::gates_met(c, "task:t1").unwrap()))
            .await
            .unwrap();
        assert!(gates.is_empty(), "{gates:?}");
        assert_eq!(
            db.read(|c| Ok(stage::read(c, "task:t1").unwrap()))
                .await
                .unwrap(),
            stage::Stage::Build
        );
    })
}
