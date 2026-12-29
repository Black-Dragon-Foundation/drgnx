//! The review package is built from the hub's records only.
//! test-pattern: a schema-7 database in memory (`tracker::tests::Fx`).

use serde_json::json;
use urdr::graph::Tx;
use urdr::graph::entity::Home;
use urdr::graph::entity::{self, EntityNew, Origin};

use super::*;
use crate::scope::testkit::guard;
use crate::tracker::tests::Fx;

fn as_<R>(
    fx: &mut Fx,
    caller: &Caller,
    f: impl FnOnce(&mut Tx<'_>) -> Result<R, Refused>,
) -> Result<R, Refused> {
    let mut tx = Tx::for_test(&mut fx.c, caller.tx_meta("test:package"), guard());
    let r = f(&mut tx);
    if r.is_ok() {
        tx.commit_for_test().unwrap();
    }
    r
}

fn make(tx: &mut Tx<'_>, id: &str, kind: &str, data: serde_json::Value) -> i64 {
    entity::create(
        tx,
        EntityNew {
            id: id.into(),
            kind: kind.into(),
            home: Home::found(None, "a fixture"),
            title: Some(id.into()),
            status: Some("done".into()),
            body: None,
            priority: None,
            assignee: None,
            data,
            origin: Origin::Recorded,
            source: None,
        },
    )
    .unwrap()
    .n
}

#[test]
fn the_package_is_built_from_records_only() {
    let mut fx = Fx::new();
    let user = fx.user(fx.a);
    let hub = crate::lifecycle::hub();
    let task = fx.task(&user, "a task");
    let task_n = entity::by_id(&fx.c, &task).unwrap().unwrap().n;
    as_(&mut fx, &hub, |tx| {
        let run = make(tx, "run:rec-1", "run", json!({"verdict": "pass"}));
        crate::recorded::link(tx, run, "ran_for", task_n, Origin::Recorded, None)?;
        make(tx, "run:rec-2", "run", json!({"verdict": "fail"}));
        // an implementer's report: its words and a run it names that the hub never recorded
        let r = make(
            tx,
            "impl_report:1",
            "impl_report",
            json!({"concerns": ["trust me, it works"], "runs": ["run:fake"], "commits": ["abc1234"]}),
        );
        crate::recorded::link(tx, r, "impl_report_of", task_n, Origin::Recorded, None)?;
        Ok(())
    })
    .unwrap();
    let edits = vec![TestEdit {
        path: "test/a.rs".into(),
        deleted: false,
        removed: vec!["assert_eq!(f(), 3);".into()],
        added: vec![],
    }];
    let id = as_(&mut fx, &hub, |tx| {
        build(tx, &task, "abc1234", &edits, &hub)
    })
    .unwrap();
    let e = entity::by_id(&fx.c, &id).unwrap().unwrap();
    assert_eq!(e.kind, "review_package");
    assert_eq!(e.data["task"], task.as_str());
    assert_eq!(e.data["head"], "abc1234");
    // only the hub's run record linked to the task: not rec-2 (another task's) and not the report's `run:fake`
    assert_eq!(e.data["runs"], json!(["run:rec-1"]));
    assert_eq!(e.data["test_edits"][0]["path"], "test/a.rs");
    assert_eq!(e.data["test_edits"][0]["flag"], "test-edit");
    let text = e.data.to_string();
    assert!(
        !text.contains("trust me"),
        "the implementer's words are not in it: {text}"
    );
    // a package of the same head is the same record
    assert_eq!(
        as_(&mut fx, &hub, |tx| build(
            tx, &task, "abc1234", &edits, &hub
        ))
        .unwrap(),
        id
    );
}
