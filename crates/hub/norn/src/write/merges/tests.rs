//! The merge queue's rules: a ready merge needs a green run on its current head, a new head sends it back, and the
//! queue lists by position with its waits.

use serde_json::json;
use urdr::graph::entity::{self, EntityNew, Origin};
use urdr::graph::{Class, TxMeta};

use super::*;
use crate::tracker::tests::Fx;

fn hub() -> TxMeta {
    TxMeta::new("hub", Class::System, "test")
}

/// A merge of BRANCH at HEAD into rel, carrying TASKS, made by the user: its id.
pub(crate) fn queued(
    fx: &mut Fx,
    branch: &str,
    head: &str,
    tasks: &[&str],
    waits: &[&str],
) -> String {
    let user = fx.user(fx.a);
    let m = NewMerge {
        branch: branch.into(),
        head: head.into(),
        target: "rel/0.1.0".into(),
        tasks: tasks.iter().map(|t| (*t).to_owned()).collect(),
        waits_for: waits.iter().map(|w| (*w).to_owned()).collect(),
    };
    fx.write(user.tx_meta("test"), |tx| add(tx, &user, m))
}

/// A run of VERDICT on COMMIT, as the hub records one: its id.
pub(crate) fn run(fx: &mut Fx, key: &str, commit: &str, verdict: &str) -> String {
    let id = format!("run:{key}");
    let new = EntityNew {
        id: id.clone(),
        kind: "run".into(),
        project: None,
        title: Some(format!("check {key}")),
        status: None,
        body: None,
        priority: None,
        assignee: None,
        data: json!({"source": "check", "key": key, "commit": commit, "verdict": verdict}),
        origin: Origin::Recorded,
        source: None,
    };
    fx.write(hub(), |tx| entity::create(tx, new).map(|_| ()));
    id
}

fn state(fx: &Fx, id: &str) -> MergeState {
    of(&fx.ent(id)).state
}

#[test]
fn ready_needs_a_green_run_on_the_current_head() {
    let mut fx = Fx::new();
    let m = queued(&mut fx, "task/a", "aaa111", &[], &[]);
    let red = run(&mut fx, "red", "aaa111", "fail");
    let other = run(&mut fx, "old", "999fff", "pass");
    let green = run(&mut fx, "green", "aaa111", "pass");
    let user = fx.user(fx.a);
    // a failed run, and a green run on another head, clear nothing
    for r in [&red, &other] {
        let mut tx = urdr::graph::Tx::for_test(
            &mut fx.c,
            user.tx_meta("test"),
            crate::scope::testkit::guard(),
        );
        let e = ready(&mut tx, &m, r).unwrap_err();
        assert!(e.to_string().contains("green run"), "{r}: {e}");
    }
    assert_eq!(state(&fx, &m), MergeState::Queued);
    fx.write(user.tx_meta("test"), |tx| ready(tx, &m, &green));
    assert_eq!(state(&fx, &m), MergeState::Ready);
    assert_eq!(of(&fx.ent(&m)).gate_run.as_deref(), Some(green.as_str()));
}

#[test]
fn a_new_head_sends_a_ready_merge_back_to_queued() {
    let mut fx = Fx::new();
    let m = queued(&mut fx, "task/a", "aaa111", &[], &[]);
    let green = run(&mut fx, "green", "aaa111", "pass");
    let user = fx.user(fx.a);
    fx.write(user.tx_meta("test"), |tx| ready(tx, &m, &green));
    fx.write(hub(), |tx| set_head(tx, &m, "bbb222"));
    let now = of(&fx.ent(&m));
    assert_eq!(now.state, MergeState::Queued);
    assert_eq!(now.head, "bbb222");
    assert_eq!(now.gate_run, None, "the old gate cleared another tree");
    // the same head again changes nothing
    let ver = fx.ver(&m);
    fx.write(hub(), |tx| set_head(tx, &m, "bbb222"));
    assert_eq!(fx.ver(&m), ver);
}

#[test]
fn the_queue_lists_in_position_order_with_waits() {
    let mut fx = Fx::new();
    let a = queued(&mut fx, "task/a", "a1", &["task:x"], &[]);
    let b = queued(&mut fx, "task/b", "b1", &[], &[a.as_str()]);
    let c = queued(&mut fx, "task/c", "c1", &[], &[]);
    let user = fx.user(fx.a);
    // c goes first; the others make room
    fx.write(user.tx_meta("test"), |tx| order(tx, &c, 1));
    let q = list(&fx.c).unwrap();
    let ids: Vec<&str> = q.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, [c.as_str(), a.as_str(), b.as_str()]);
    let pos: Vec<u32> = q.iter().map(|m| m.position).collect();
    assert_eq!(pos, [1, 2, 3]);
    assert_eq!(q[2].waits_for, vec![a.clone()]);
    assert_eq!(q[1].tasks, ["task:x"]);
    // a refused merge leaves the open part, after it
    fx.write(user.tx_meta("test"), |tx| {
        refuse(tx, &a, "conflicts with c")
    });
    let q = list(&fx.c).unwrap();
    let ids: Vec<&str> = q.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, [c.as_str(), b.as_str(), a.as_str()]);
    assert_eq!(
        q[2].state,
        MergeState::Refused {
            reason: "conflicts with c".into()
        }
    );
    // the same branch into the same target again, while open, is refused
    let mut tx = urdr::graph::Tx::for_test(
        &mut fx.c,
        user.tx_meta("test"),
        crate::scope::testkit::guard(),
    );
    let again = NewMerge {
        branch: "task/b".into(),
        head: "b2".into(),
        target: "rel/0.1.0".into(),
        ..NewMerge::default()
    };
    assert!(add(&mut tx, &user, again).is_err());
}
