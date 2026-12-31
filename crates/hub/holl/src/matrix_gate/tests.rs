use super::*;
use crate::backup_timer::local;
use crate::dispatch::Caller;
use crate::front::Front;
use norn::grants;
use norn::matrix::Role;
use norn::matrix::{Action, Cell, Column, Effective, Preset, Verdict, Who, effective, preset};
use norn::store::CoordDb;
use norn::store::{CoordError, WTx};
use norn::write::cards::card_settle;
use runstav::methods::matrix::{GetParams, PresenceParams};
use serde_json::{Value, json};
use std::sync::Arc;
use urdr::graph::entity::Home;
use urdr::graph::entity::{self, EntityNew, Origin};
use urdr::graph::{Class, TxMeta};

fn meta(c: Class) -> TxMeta {
    TxMeta::new("t", c, "test")
}

fn who(r: Role) -> Who {
    Who {
        role: Some(r),
        ..Who::default()
    }
}

async fn db() -> (tempfile::TempDir, CoordDb) {
    let dir = tempfile::tempdir().unwrap();
    let db = crate::runner::graph_plan_tests::coord(dir.path().join("work.db")).await;
    (dir, db)
}

/// A gate that holds no cap for the sessions of these tests: each runs an agent with a lock.
fn gate() -> MatrixGate {
    let g = MatrixGate::default();
    for sid in [
        "s1",
        "s2",
        "w1",
        "w2",
        "w3",
        "in-project",
        "in-plan",
        "elsewhere",
    ] {
        g.set_cap(sid, false);
    }
    g
}

/// A session with no lock that drgnx holds can only read and talk: no preset, delegation or earlier yes lifts it.
#[test]
fn chat_only_holds_in_every_preset() {
    saman::block_on_current(async move {
        let (_d, db) = db().await;
        let kept = [
            Action::CodeRead,
            Action::ChatProjectRead,
            Action::Network,
            Action::Spend,
            Action::SpendOver,
        ];
        for name in ["cautious", "balanced", "autonomous"] {
            let g = gate();
            g.apply_setting(&json!({"preset": name})).unwrap();
            g.set_cap("s1", true);
            g.set_cap("w1", true);
            // the most that a manager can hand on
            g.set_delegated(
                "w1",
                Delegation {
                    cells: effective(&[&preset(Preset::Autonomous)], &who(Role::Manager)),
                    manager: None,
                },
            );
            let opened = db
                .read(move |c| {
                    let mut opened = Vec::new();
                    for role in [Role::Manager, Role::Worker, Role::Chat] {
                        // `s9` is a session that nothing was said of
                        for sid in ["s1", "w1", "s9"] {
                            let x = ActionCtx {
                                session: Some(sid.into()),
                                ..ActionCtx::default()
                            };
                            for a in Action::ALL {
                                let v = g.dry(c, &who(role), a, &x, 1.0).verdict;
                                if v != Verdict::Never && !kept.contains(&a) {
                                    opened.push((role, sid, a));
                                }
                            }
                        }
                    }
                    Ok(opened)
                })
                .await
                .unwrap();
            assert!(opened.is_empty(), "{name}: {opened:?}");
        }
        // a yes that the user gave while the session had a lock opens nothing once it has none
        let g = gate();
        g.apply_setting(&json!({"preset": "balanced"})).unwrap();
        let g1 = g.clone();
        let first = db
            .write(meta(Class::System), move |tx| {
                let c = browser_ctx("s1", None, json!({}));
                g1.check(tx, &who(Role::Chat), Action::Browser, &c, 1.0)
            })
            .await
            .unwrap();
        let Gate::Ask(card) = first else {
            panic!("asked: {first:?}")
        };
        db.write(meta(Class::User), move |tx| {
            grants::create_matrix(
                tx,
                grants::Who::Session("s1".into()),
                "browser",
                None,
                None,
                None,
                card,
            )?;
            Ok(())
        })
        .await
        .unwrap();
        g.set_cap("s1", true);
        let after = db
            .write(meta(Class::System), move |tx| {
                let c = browser_ctx("s1", None, json!({}));
                g.check(tx, &who(Role::Chat), Action::Browser, &c, 2.0)
            })
            .await
            .unwrap();
        assert!(
            matches!(&after, Gate::Never(why) if why.contains("can only chat")),
            "{after:?}"
        );
    })
}

fn ctx(command: &str) -> ActionCtx {
    ActionCtx {
        facts: serde_json::from_value(json!({"command": command})).unwrap(),
        ..ActionCtx::default()
    }
}

fn ask_commit(preset: &str, verdict: &str) -> Value {
    json!({"preset": preset, "cells": [
        {"action": "commit", "column": {"role": "worker"}, "verdict": verdict}]})
}

/// Every text that `card` and `event` hold.
fn stored_text(tx: &WTx<'_>) -> Result<String, CoordError> {
    let all: String = tx.sql().query_row(
        "select coalesce((select group_concat(coalesce(title, '') || coalesce(data, '')) from card), '') \
         || coalesce((select group_concat(coalesce(summary, '') || coalesce(data, '')) from event), '')",
        [],
        |r| r.get(0),
    )?;
    Ok(all)
}

#[test]
fn two_hidden_questions_never_share_a_card() {
    saman::block_on_current(async move {
        let (_d, db) = db().await;
        let g = gate();
        g.apply_setting(&ask_commit("cautious", "ask")).unwrap();
        db.write(meta(Class::System), move |tx| {
            // one has a key in its words, one names a file of secrets, one is said to be private by its caller
            // a made-up key, in two parts as the other fixtures are
            let key = ctx(concat!(
                "git commit -m token=ghp_",
                "0123456789abcdefghij0123456789abcdef"
            ));
            let file = ctx("git commit --file=.env");
            let said = ActionCtx {
                hidden: true,
                place: Some(json!({"project": 1, "checkout": "/p", "folder": "/p/payroll"})),
                ..ctx("git commit -m plans")
            };
            let mut cards = Vec::new();
            for c in [&key, &key, &file, &said] {
                cards.push(g.check(tx, &who(Role::Worker), Action::Commit, c, 1.0)?);
            }
            let ids: std::collections::BTreeSet<i64> = cards
                .iter()
                .filter_map(|g| match g {
                    Gate::Ask(id) => Some(*id),
                    _ => None,
                })
                .collect();
            assert_eq!(ids.len(), 4, "{cards:?}");
            for id in &ids {
                card_settle(tx, *id, "allow", 2.0)?;
            }
            let kept = stored_text(tx)?;
            for text in ["ghp_0123", ".env", "plans", "payroll", "git commit"] {
                assert!(!kept.contains(text), "{text}: {kept}");
            }
            assert!(kept.contains("a command with private text"), "{kept}");
            Ok(())
        })
        .await
        .unwrap();
    })
}

#[test]
fn a_hidden_command_is_in_memory_only_and_a_lost_one_cannot_be_allowed() {
    saman::block_on_current(async move {
        let (_d, db) = db().await;
        let writer = crate::coord::Writer {
            db,
            signals: Default::default(),
        };
        let g = gate();
        g.apply_setting(&ask_commit("cautious", "ask")).unwrap();
        let asking = g.clone();
        let asked = writer
            .db
            .write(meta(Class::System), move |tx| {
                let c = ctx("git commit --file=.env");
                asking.check(tx, &who(Role::Worker), Action::Commit, &c, 1.0)
            })
            .await
            .unwrap();
        let Gate::Ask(id) = asked else {
            panic!("{asked:?}");
        };
        let held = g.held_commands(&writer).await;
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].command, "git commit --file=.env");
        assert!(!g.command_lost(&writer, id).await);
        // after a restart the hub knows nothing of it
        assert!(MatrixGate::default().command_lost(&writer, id).await);
        let kept = writer
            .db
            .write(meta(Class::System), move |tx| {
                card_settle(tx, id, "allow", 2.0)?;
                stored_text(tx)
            })
            .await
            .unwrap();
        assert!(!kept.contains(".env"), "{kept}");
        assert!(g.held_commands(&writer).await.is_empty(), "answered");
    })
}

#[test]
fn a_yes_on_a_jobs_card_lets_one_start_through() {
    saman::block_on_current(async move {
        let (_d, db) = db().await;
        let g = gate();
        g.apply_setting(&ask_commit("cautious", "ask")).unwrap();
        db.write(meta(Class::System), move |tx| {
            let job = |question: &str, start: &str| ActionCtx {
                question: Some((question.to_owned(), start.to_owned())),
                ..ctx("git commit -m x")
            };
            let w = who(Role::Worker);
            let Gate::Ask(card) = g.check(tx, &w, Action::Commit, &job("q1", "s1"), 1.0)? else {
                panic!("not asked");
            };
            card_settle(tx, card, "allow", 2.0)?;
            // another question has no yes
            let other = g.check(tx, &w, Action::Commit, &job("q2", "s2"), 3.0)?;
            assert!(matches!(other, Gate::Ask(_)), "{other:?}");
            let again = g.check(tx, &w, Action::Commit, &job("q1", "s3"), 3.0)?;
            assert!(matches!(again, Gate::Allow), "{again:?}");
            let twice = g.check(tx, &w, Action::Commit, &job("q1", "s4"), 4.0)?;
            let Gate::Ask(next) = twice else {
                panic!("{twice:?}");
            };
            assert_ne!(next, card, "one yes, one start");
            card_settle(tx, next, "deny", 5.0)?;
            let denied = g.check(tx, &w, Action::Commit, &job("q1", "s5"), 6.0)?;
            assert!(matches!(denied, Gate::Never(_)), "{denied:?}");
            // after the limit the yes is over
            let Gate::Ask(late) = g.check(tx, &w, Action::Commit, &job("q3", "s6"), 7.0)? else {
                panic!("not asked");
            };
            card_settle(tx, late, "allow", 8.0)?;
            let after = g.check(tx, &w, Action::Commit, &job("q3", "s7"), 1.0e6)?;
            assert!(matches!(after, Gate::Ask(_)), "{after:?}");
            Ok(())
        })
        .await
        .unwrap();
    })
}

#[test]
fn the_event_line_has_no_command() {
    saman::block_on_current(async move {
        let (_d, db) = db().await;
        let g = gate();
        g.apply_setting(&ask_commit("cautious", "ask")).unwrap();
        db.write(meta(Class::System), move |tx| {
            let asked = g.check(
                tx,
                &who(Role::Worker),
                Action::Commit,
                &ctx("git commit -m x"),
                1.0,
            )?;
            let Gate::Ask(id) = asked else {
                panic!("{asked:?}");
            };
            card_settle(tx, id, "allow", 2.0)?;
            let lines: String =
                tx.sql()
                    .query_row("select group_concat(summary, '\n') from event", [], |r| {
                        r.get(0)
                    })?;
            assert!(!lines.contains("git commit"), "{lines}");
            assert!(lines.contains(&format!("matrix: card {id}")), "{lines}");
            Ok(())
        })
        .await
        .unwrap();
    })
}

#[test]
fn ask_makes_one_card_with_facts_only() {
    saman::block_on_current(async move {
        let (_d, db) = db().await;
        let g = gate();
        g.apply_setting(&ask_commit("cautious", "ask")).unwrap();
        let (a, b, n, data, title) = db
            .write(meta(Class::System), move |tx| {
                let c = ctx("git commit -m x");
                let a = g.check(tx, &who(Role::Worker), Action::Commit, &c, 1.0)?;
                let b = g.check(tx, &who(Role::Worker), Action::Commit, &c, 2.0)?;
                let n: i64 = tx.sql().query_row(
                    "select count(*) from card where kind = 'matrix'",
                    [],
                    |r| r.get(0),
                )?;
                let (d, t): (String, String) = tx.sql().query_row(
                    "select data, title from card where kind = 'matrix'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                Ok((a, b, n, d, t))
            })
            .await
            .unwrap();
        assert!(matches!(a, Gate::Ask(_)));
        assert_eq!(a, b);
        assert_eq!(n, 1);
        let v: Value = serde_json::from_str(&data).unwrap();
        let mut keys: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(
            keys,
            [
                "action",
                "amount",
                "facts",
                "own_record",
                "plan",
                "project",
                "session",
                "who"
            ]
        );
        assert_eq!(v["own_record"], json!(false));
        assert_eq!(
            v["facts"],
            json!({"command": "git commit -m x", "paths": []})
        );
        assert_eq!(title, "commit: git commit -m x");
    })
}

#[test]
fn a_preset_switch_applies_from_the_next_action() {
    saman::block_on_current(async move {
        let (_d, db) = db().await;
        let g = gate();
        g.apply_setting(&json!({"preset": "cautious"})).unwrap();
        let g2 = g.clone();
        let before = db
            .write(meta(Class::System), move |tx| {
                g2.check(
                    tx,
                    &who(Role::Manager),
                    Action::MergeIntegration,
                    &ctx("m"),
                    1.0,
                )
            })
            .await
            .unwrap();
        assert!(matches!(before, Gate::Ask(_)));
        g.apply_setting(&json!({"preset": "balanced"})).unwrap();
        let after = db
            .write(meta(Class::System), move |tx| {
                g.check(
                    tx,
                    &who(Role::Manager),
                    Action::MergeIntegration,
                    &ctx("m"),
                    2.0,
                )
            })
            .await
            .unwrap();
        assert_eq!(after, Gate::Allow);
    })
}

#[test]
fn recheck_after_switch_to_balanced_refuses() {
    saman::block_on_current(async move {
        let (_d, db) = db().await;
        let g = gate();
        g.apply_setting(&ask_commit("cautious", "ask")).unwrap();
        let g2 = g.clone();
        let id = db
            .write(meta(Class::System), move |tx| {
                let Gate::Ask(id) =
                    g2.check(tx, &who(Role::Worker), Action::Commit, &ctx("c"), 1.0)?
                else {
                    panic!("asked");
                };
                card_settle(tx, id, "allow", 2.0)?;
                Ok(id)
            })
            .await
            .unwrap();
        let g3 = g.clone();
        let now = db.read(move |c| Ok(g3.recheck(c, id, 3.0))).await.unwrap();
        assert_eq!(now, Gate::Allow);
        g.apply_setting(&ask_commit("balanced", "never")).unwrap();
        let later = db.read(move |c| Ok(g.recheck(c, id, 4.0))).await.unwrap();
        assert!(matches!(later, Gate::Never(_)));
    })
}

#[test]
fn delegate_refuses_wider() {
    saman::block_on_current(async move {
        let (_d, db) = db().await;
        let g = gate();
        let wide = effective(&[&preset(Preset::Autonomous)], &who(Role::Manager));
        let same = effective(&[&preset(Preset::Balanced)], &who(Role::Manager));
        let r = db
            .read(move |c| {
                let m = who(Role::Manager);
                let c0 = ActionCtx::default();
                let bad = g.delegate(c, &m, &c0, "w1", wide, 1.0);
                let ok = g.delegate(c, &m, &c0, "w1", same, 1.0);
                Ok((bad, ok))
            })
            .await
            .unwrap();
        assert_eq!(r.0.unwrap_err().action, Action::AgentsStart);
        assert!(r.1.is_ok());
    })
}

/// Worker session W1's verdict on A after a manager (all its own cells) delegated to it, under SETTING.
async fn delegated_verdict(setting: Value, a: Action) -> Verdict {
    let (_d, db) = db().await;
    let g = gate();
    g.apply_setting(&json!({"preset": "balanced"})).unwrap();
    let g2 = g.clone();
    db.read(move |c| {
        let m = who(Role::Manager);
        let asked = g2.effective_for(c, &m, &ActionCtx::default(), 1.0);
        g2.delegate(c, &m, &ActionCtx::default(), "w1", asked, 1.0)
            .unwrap();
        Ok(())
    })
    .await
    .unwrap();
    g.apply_setting(&setting).unwrap();
    let c = ActionCtx {
        session: Some("w1".into()),
        ..ctx("c")
    };
    db.read(move |conn| Ok(g.dry(conn, &who(Role::Worker), a, &c, 2.0).verdict))
        .await
        .unwrap()
}

#[test]
fn a_delegation_never_widens_the_workers_own_cells() {
    saman::block_on_current(async move {
        // the manager may commit (Balanced) and hands that on; the user's worker cell still binds the worker
        assert_eq!(
            delegated_verdict(ask_commit("balanced", "ask"), Action::Commit).await,
            Verdict::Ask
        );
        assert_eq!(
            delegated_verdict(ask_commit("balanced", "never"), Action::Commit).await,
            Verdict::Never
        );
        // a provider's Never binds a delegated worker of that provider too
        let (_d, db) = db().await;
        let g = gate();
        g.apply_setting(&json!({"preset": "balanced", "cells": [
        {"action": "commit", "column": {"provider": "p1"}, "verdict": "never"}]}))
            .unwrap();
        let v = db
            .read(move |c| {
                let m = who(Role::Manager);
                let asked = g.effective_for(c, &m, &ActionCtx::default(), 1.0);
                g.delegate(c, &m, &ActionCtx::default(), "w1", asked, 1.0)
                    .unwrap();
                let w = Who {
                    provider: Some("p1".into()),
                    ..who(Role::Worker)
                };
                let x = ActionCtx {
                    session: Some("w1".into()),
                    ..ctx("c")
                };
                Ok(g.dry(c, &w, Action::Commit, &x, 2.0).verdict)
            })
            .await
            .unwrap();
        assert_eq!(v, Verdict::Never);
    })
}

#[test]
fn tightening_the_manager_reaches_its_workers() {
    saman::block_on_current(async move {
        let manager_never = json!({"preset": "balanced", "cells": [
        {"action": "commit", "column": {"role": "manager"}, "verdict": "never"}]});
        assert_eq!(
            delegated_verdict(manager_never, Action::Commit).await,
            Verdict::Never
        );
        // and the away preset reaches them as well (Cautious asks for a worker's machines, Balanced allows them)
        let away = json!({"preset": "balanced", "time": [{"when": "away", "preset": "cautious"}]});
        let (_d, db) = db().await;
        let g = gate();
        g.apply_setting(&away).unwrap();
        let g2 = g.clone();
        db.read(move |c| {
            let m = who(Role::Manager);
            let asked = g2.effective_for(c, &m, &ActionCtx::default(), 1.0);
            g2.delegate(c, &m, &ActionCtx::default(), "w1", asked, 1.0)
                .unwrap();
            Ok(())
        })
        .await
        .unwrap();
        g.set_away(true);
        let x = ActionCtx {
            session: Some("w1".into()),
            ..ctx("c")
        };
        let v = db
            .read(move |c| {
                Ok(g.dry(c, &who(Role::Worker), Action::Machines, &x, 2.0)
                    .verdict)
            })
            .await
            .unwrap();
        assert_eq!(v, Verdict::Ask);
    })
}

#[test]
fn a_delegation_allows_what_both_allow_without_a_card() {
    saman::block_on_current(async move {
        let (_d, db) = db().await;
        let g = gate();
        g.apply_setting(&json!({"preset": "balanced"})).unwrap();
        let r = db
            .write(meta(Class::System), move |tx| {
                let m = who(Role::Manager);
                let asked = g.effective_for(tx.sql(), &m, &ActionCtx::default(), 1.0);
                g.delegate(tx.sql(), &m, &ActionCtx::default(), "w1", asked, 1.0)
                    .unwrap();
                let c = ActionCtx {
                    session: Some("w1".into()),
                    ..ctx("c")
                };
                g.check(tx, &who(Role::Worker), Action::Commit, &c, 2.0)
            })
            .await
            .unwrap();
        assert_eq!(r, Gate::Allow);
    })
}

#[test]
fn plan_override_only_by_the_user() {
    saman::block_on_current(async move {
        let (_d, db) = db().await;
        let g = gate();
        let mk = |class: Class, id: &'static str| {
            db.write(meta(class), move |tx| {
                entity::create(
                    tx,
                    EntityNew {
                        id: id.into(),
                        kind: "plan".into(),
                        home: Home::found(None, "a fixture"),
                        title: Some("p".into()),
                        status: None,
                        body: None,
                        priority: None,
                        assignee: None,
                        data: json!({"matrix": [
                        {"action": "commit", "column": {"role": "worker"}, "verdict": "never"}]}),
                        origin: Origin::Recorded,
                        source: None,
                    },
                )?;
                Ok(())
            })
        };
        mk(Class::User, "plan:u").await.unwrap();
        mk(Class::Agent, "plan:a").await.unwrap();
        let r = db
            .read(move |c| {
                let at = |p: &str| {
                    let x = ActionCtx {
                        plan: Some(p.into()),
                        ..ActionCtx::default()
                    };
                    g.dry(c, &who(Role::Worker), Action::Commit, &x, 1.0)
                        .verdict
                };
                Ok((at("plan:u"), at("plan:a")))
            })
            .await
            .unwrap();
        assert_eq!(r, (Verdict::Never, Verdict::Allow));
    })
}

#[test]
fn an_override_counts_by_the_writer_of_its_own_field() {
    saman::block_on_current(async move {
        let (_d, db) = db().await;
        let g = gate();
        let never = json!([{"action": "commit", "column": {"role": "worker"}, "verdict": "never"}]);
        let mk = |class: Class, id: &'static str, kind: &'static str, data: Value| {
            db.write(meta(class), move |tx| {
                entity::create(
                    tx,
                    EntityNew {
                        id: id.into(),
                        kind: kind.into(),
                        home: Home::found(None, "a fixture"),
                        title: Some("p".into()),
                        status: None,
                        body: None,
                        priority: None,
                        assignee: None,
                        data,
                        origin: Origin::Recorded,
                        source: None,
                    },
                )?;
                Ok(())
            })
        };
        let note = |class: Class, id: &'static str| {
            db.write(meta(class), move |tx| {
                let n = entity::by_id(tx.sql(), id)?.unwrap().n;
                entity::update(
                    tx,
                    n,
                    None,
                    entity::Changes {
                        data_patch: Some(json!({"note": "x"})),
                        ..entity::Changes::default()
                    },
                )?;
                Ok(())
            })
        };
        // the user's override, then an agent's write of another data field: the override still counts
        mk(
            Class::User,
            "plan:u",
            "plan",
            json!({"matrix": never.clone()}),
        )
        .await
        .unwrap();
        note(Class::Agent, "plan:u").await.unwrap();
        // an agent's override, then the user's write of another data field: still the agent's, ignored
        mk(
            Class::Agent,
            "plan:a",
            "plan",
            json!({"matrix": never.clone()}),
        )
        .await
        .unwrap();
        note(Class::User, "plan:a").await.unwrap();
        // a project's override is read the same way
        mk(
            Class::User,
            "project:q",
            "project",
            json!({"matrix": never}),
        )
        .await
        .unwrap();
        let r = db
            .read(move |c| {
                let at = |plan: Option<&str>, project: Option<&str>| {
                    let x = ActionCtx {
                        plan: plan.map(str::to_owned),
                        project: project.map(str::to_owned),
                        ..ActionCtx::default()
                    };
                    g.dry(c, &who(Role::Worker), Action::Commit, &x, 1.0)
                        .verdict
                };
                Ok((
                    at(Some("plan:u"), None),
                    at(Some("plan:a"), None),
                    at(None, Some("project:q")),
                ))
            })
            .await
            .unwrap();
        assert_eq!(r, (Verdict::Never, Verdict::Allow, Verdict::Never));
    })
}

// The gate's seams the tests above reach only through the hub: the session's scope, the front's settings, the
// editors' event, the written card's time, the reasons and titles a card or a refusal shows.

use crate::runner::graph_plan_tests::front;

async fn set_matrix(f: &Front, v: Value) {
    f.settings
        .set_overrides(
            None,
            vec![crate::settings::overrides::Override {
                name: "agents.matrix".into(),
                value: v,
                source: "test".into(),
            }],
        )
        .await
        .unwrap();
}

fn caller() -> Caller {
    Caller {
        class: runstav::registry::Class::User,
        sid: None,
        job: None,
        conn_id: 1,
    }
}

/// Entity ID of KIND whose `matrix` field the user wrote: CELLS (action, role) are Never.
async fn never_override(
    db: &CoordDb,
    id: &'static str,
    kind: &'static str,
    cells: &[(&str, &str)],
) {
    let rows: Vec<Value> = cells
        .iter()
        .map(|(a, r)| json!({"action": a, "column": {"role": r}, "verdict": "never"}))
        .collect();
    db.write(meta(Class::User), move |tx| {
        entity::create(
            tx,
            EntityNew {
                id: id.into(),
                kind: kind.into(),
                home: Home::found(None, "a fixture"),
                title: Some("e".into()),
                status: None,
                body: None,
                priority: None,
                assignee: None,
                data: json!({ "matrix": rows }),
                origin: Origin::Recorded,
                source: None,
            },
        )?;
        Ok(())
    })
    .await
    .unwrap();
}

#[test]
fn a_session_acts_in_the_plan_and_project_of_its_scope() {
    let runs = crate::runner::Runs::default();
    runs.set_scope("s1", "plan:p".into(), Some("project:q".into()));
    let c = ActionCtx::of_session(&runs.scopes(), "s1");
    assert_eq!(
        (
            c.plan.as_deref(),
            c.project.as_deref(),
            c.session.as_deref()
        ),
        (Some("plan:p"), Some("project:q"), Some("s1"))
    );
    let none = ActionCtx::of_session(&runs.scopes(), "s2");
    assert_eq!(
        (none.plan, none.project, none.session.as_deref()),
        (None, None, Some("s2"))
    );
}

#[test]
fn the_time_presets_follow_the_local_minute_of_the_clock() {
    saman::block_on_current(async move {
        let g = gate();
        // a minute that is not midnight's, so a clock read as 0 does not fall in the range
        let now = (0..)
            .map(|k| 1_700_000_000.0 + f64::from(k) * 60.0)
            .find(|t| minute(*t) != 0)
            .unwrap();
        let m = minute(now);
        assert_eq!(m as u32, local(now as u64).minute);
        g.apply_setting(&json!({"preset": "cautious", "time": [
        {"when": {"between": [m, m + 1]}, "preset": "autonomous"}]}))
            .unwrap();
        assert_eq!(g.active_preset(now), Preset::Autonomous);
        assert_eq!(g.active_preset(now + 120.0), Preset::Cautious);
    })
}

#[test]
fn a_card_title_names_the_path_or_the_diff_when_there_is_no_command() {
    saman::block_on_current(async move {
        let (_d, db) = db().await;
        let g = gate();
        g.apply_setting(&ask_commit("cautious", "ask")).unwrap();
        let hash = "ab".repeat(32);
        let facts = [
            json!({"paths": ["/w/a.rs", "/w/b.rs"]}),
            json!({"diff_hash": hash.clone()}),
        ];
        let titles = db
            .write(meta(Class::System), move |tx| {
                for (i, f) in facts.into_iter().enumerate() {
                    let c = ActionCtx {
                        facts: serde_json::from_value(f).unwrap(),
                        ..ActionCtx::default()
                    };
                    g.check(tx, &who(Role::Worker), Action::Commit, &c, i as f64)?;
                }
                let mut q = tx
                    .sql()
                    .prepare("select title from card where kind = 'matrix' order by id")?;
                Ok(q.query_map([], |r| r.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?)
            })
            .await
            .unwrap();
        assert_eq!(
            titles,
            [
                "commit: /w/a.rs".to_string(),
                format!("commit: diff {hash}")
            ]
        );
    })
}

#[test]
fn a_refusal_says_why_and_an_allowance_says_nothing() {
    saman::block_on_current(async move {
        let (_d, db) = db().await;
        let g = gate();
        let (never, allowed, over) = db
            .read(move |c| {
                let w = who(Role::Worker);
                let x = ActionCtx::default();
                let spend = ActionCtx {
                    amount: Some(11.0),
                    ..ActionCtx::default()
                };
                Ok((
                    g.dry(c, &w, Action::Unsandboxed, &x, 1.0),
                    g.dry(c, &w, Action::CodeRead, &x, 1.0),
                    g.dry(c, &w, Action::Spend, &spend, 1.0),
                ))
            })
            .await
            .unwrap();
        assert_eq!(never.verdict, Verdict::Never);
        assert_eq!(
            never.why.as_deref(),
            Some("unsandboxed is never allowed here")
        );
        assert_eq!((allowed.verdict, allowed.why), (Verdict::Allow, None));
        assert_eq!(over.verdict, Verdict::Never);
        assert!(over.why.unwrap().contains("over its limit"));
    })
}

#[test]
fn a_declined_card_refuses_and_an_open_one_follows_the_matrix_now() {
    saman::block_on_current(async move {
        let (_d, db) = db().await;
        let g = gate();
        g.apply_setting(&ask_commit("cautious", "ask")).unwrap();
        let g2 = g.clone();
        let (open, declined) = db
            .write(meta(Class::System), move |tx| {
                let mut ask = |cmd: &str, t: f64| match g2.check(
                    tx,
                    &who(Role::Worker),
                    Action::Commit,
                    &ctx(cmd),
                    t,
                )? {
                    Gate::Ask(id) => Ok::<i64, CoordError>(id),
                    other => panic!("asked, got {other:?}"),
                };
                let open = ask("one", 1.0)?;
                let declined = ask("two", 2.0)?;
                card_settle(tx, declined, "deny", 3.0)?;
                Ok((open, declined))
            })
            .await
            .unwrap();
        let at = |g: &MatrixGate, id| {
            let g = g.clone();
            let db = &db;
            async move { db.read(move |c| Ok(g.recheck(c, id, 4.0))).await.unwrap() }
        };
        assert_eq!(at(&g, open).await, Gate::Ask(open));
        assert_eq!(
            at(&g, declined).await,
            Gate::Never("the user declined".into())
        );
        // the matrix now allows what the open card asked: no answer is needed
        g.apply_setting(&ask_commit("cautious", "allow")).unwrap();
        assert_eq!(at(&g, open).await, Gate::Allow);
        assert_eq!(
            at(&g, declined).await,
            Gate::Never("the user declined".into())
        );
    })
}

#[test]
fn a_dropped_delegation_is_gone() {
    let g = gate();
    g.set_delegated("w1", Delegation::default());
    g.set_delegated("w2", Delegation::default());
    assert!(g.delegated_to("w1").is_some());
    g.drop_delegation("w1");
    assert!(g.delegated_to("w1").is_none());
    assert!(g.delegated_to("w2").is_some());
}

#[test]
fn a_workers_manager_binds_it_in_the_managers_project_and_plan() {
    saman::block_on_current(async move {
        let (_d, db) = db().await;
        never_override(&db, "project:q", "project", &[("commit", "manager")]).await;
        never_override(&db, "plan:p", "plan", &[("code.edit", "manager")]).await;
        let g = gate();
        let manager = who(Role::Manager);
        // the manager handed its worker everything an Autonomous manager has; only its own cells narrow that
        let all = effective(&[&preset(Preset::Autonomous)], &manager);
        let delegation = |project: Option<&str>, plan: Option<&str>| Delegation {
            cells: all.clone(),
            manager: Some(Manager {
                who: manager.clone(),
                project: project.map(str::to_owned),
                plan: plan.map(str::to_owned),
            }),
        };
        g.set_delegated("in-project", delegation(Some("project:q"), None));
        g.set_delegated("in-plan", delegation(None, Some("plan:p")));
        g.set_delegated("elsewhere", delegation(None, None));
        let verdicts = db
            .read(move |c| {
                let at = |sid: &str, a| {
                    let x = ActionCtx {
                        session: Some(sid.into()),
                        ..ActionCtx::default()
                    };
                    g.dry(c, &who(Role::Worker), a, &x, 1.0).verdict
                };
                Ok([
                    at("in-project", Action::Commit),
                    at("in-plan", Action::CodeEdit),
                    at("elsewhere", Action::Commit),
                    at("elsewhere", Action::CodeEdit),
                ])
            })
            .await
            .unwrap();
        assert_eq!(
            verdicts,
            [
                Verdict::Never,
                Verdict::Never,
                Verdict::Allow,
                Verdict::Allow
            ]
        );
    })
}

#[test]
fn the_view_shows_the_project_and_the_plan_overrides() {
    saman::block_on_current(async move {
        let (_d, db) = db().await;
        never_override(&db, "project:q", "project", &[("commit", "manager")]).await;
        never_override(&db, "plan:p", "plan", &[("code.edit", "manager")]).await;
        let g = gate();
        let p: GetParams =
            serde_json::from_value(json!({"project": "project:q", "plan": "plan:p"})).unwrap();
        let v = db.read(move |c| Ok(g.view(c, &p, 1.0))).await.unwrap();
        let cell = |a| {
            v.cells
                .iter()
                .find(|r| r.action == a && r.column == Column::Role(Role::Manager))
                .map(|r| r.verdict)
        };
        assert_eq!(cell(Action::Commit), Some(Verdict::Never));
        assert_eq!(cell(Action::CodeEdit), Some(Verdict::Never));
    })
}

/// `matrix/get` shows the caps on outside agents, read from the constants the gate uses.
#[test]
fn matrix_get_lists_the_outside_caps_from_the_gates_constants() {
    saman::block_on_current(async move {
        let (_d, db) = db().await;
        let g = gate();
        let p: GetParams = serde_json::from_value(json!({})).unwrap();
        let v = db.read(move |c| Ok(g.view(c, &p, 1.0))).await.unwrap();
        assert_eq!(v.outside.never, norn::matrix::OUTSIDE_NEVER.to_vec());
        let mut asks = norn::matrix::OUTSIDE_ASK_AT_MOST.to_vec();
        asks.extend(norn::matrix::OUTSIDE_ASK_ON_OTHERS);
        assert_eq!(v.outside.ask_at_most, asks);
        // the design's rows by name: a row dropped from a constant is caught here too
        for a in [Action::TaskDone, Action::PushMain, Action::SettingsChange] {
            assert!(v.outside.ask_at_most.contains(&a), "{}", a.id());
        }
        assert!(v.outside.ask_at_most.contains(&Action::GraphChange));
        assert!(v.outside.never.contains(&Action::AcceptLevelChange));
    })
}

/// What the gate does to an outside agent is what `matrix/get` lists: with every row Allow, the rows
/// `outside_effective` turns Never are `outside.never`, and the rows it turns Ask (on another's record) are
/// `outside.ask_at_most`, so a row added to the gate's logic without the constants shows up here.
#[test]
fn a_new_outside_never_action_appears_in_matrix_get() {
    saman::block_on_current(async move {
        let (_d, db) = db().await;
        let g = gate();
        let p: GetParams = serde_json::from_value(json!({})).unwrap();
        let v = db.read(move |c| Ok(g.view(c, &p, 1.0))).await.unwrap();
        let allow = Cell {
            verdict: Verdict::Allow,
            limit: None,
        };
        let open = Effective {
            cells: Action::ALL.into_iter().map(|a| (a, allow)).collect(),
        };
        let capped = norn::matrix::outside_effective(&open, false);
        let with = |verdict| -> Vec<Action> {
            Action::ALL
                .into_iter()
                .filter(|a| capped.cell(*a).verdict == verdict)
                .collect()
        };
        let sorted = |mut l: Vec<Action>| {
            l.sort();
            l
        };
        assert_eq!(sorted(v.outside.never.clone()), with(Verdict::Never));
        assert_eq!(sorted(v.outside.ask_at_most.clone()), with(Verdict::Ask));
    })
}

#[test]
fn the_gate_reads_the_front_settings_and_announces_a_new_card() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let f = front(dir.path()).await;
        set_matrix(&f, ask_commit("cautious", "ask")).await;
        // refresh and refresh_from take the setting the front holds
        let (a, b) = (MatrixGate::default(), MatrixGate::default());
        a.refresh(&f);
        b.refresh_from(&f.settings);
        assert_eq!(a.active_preset(0.0), Preset::Cautious);
        assert_eq!(b.active_preset(0.0), Preset::Cautious);
        // the effective cells now are the setting's, not an empty set
        let e = f
            .core
            .matrix
            .effective_now(
                &f.settings,
                &f.writer,
                who(Role::Worker),
                ActionCtx::default(),
            )
            .await
            .unwrap();
        assert_eq!(e.cell(Action::Commit).verdict, Verdict::Ask);
        assert_eq!(e.cell(Action::CodeRead).verdict, Verdict::Allow);
        // a new matrix card is written with the clock's time and announced to the editors
        let out = Arc::new(crate::conn::Outbox::new(1));
        f.editors.subscribe(1, out.clone());
        let before = now_secs();
        let gate = f
            .core
            .matrix
            .decide(
                &f.settings,
                &f.writer,
                who(Role::Worker),
                Action::Commit,
                ctx("git commit"),
            )
            .await;
        let Gate::Ask(id) = gate else {
            panic!("asked, got {gate:?}")
        };
        assert!(id > 0);
        let at: f64 = f
            .writer
            .db
            .read(
                move |c| Ok(c.query_row("select at from card where id = ?1", [id], |r| r.get(0))?),
            )
            .await
            .unwrap();
        assert!((before..=now_secs()).contains(&at), "{at} vs {before}");
        let lines = out.take_lines();
        assert_eq!(lines.len(), 1, "{lines:?}");
        let ev: Value = serde_json::from_str(lines[0].trim()).unwrap();
        assert_eq!(ev["event"], "card", "{ev}");
        assert_eq!(ev["data"]["id"], id);
        assert_eq!(ev["data"]["kind"], "matrix");
        assert_eq!(ev["data"]["title"], "commit: git commit");
        f.end_now().await;
    })
}

#[test]
fn presence_sets_the_away_flag_and_answers_it() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let f = front(dir.path()).await;
        f.core
            .matrix
            .apply_setting(
                &json!({"preset": "balanced", "time": [{"when": "away", "preset": "cautious"}]}),
            )
            .unwrap();
        let c = caller();
        assert!(
            presence(&f, &c, PresenceParams { away: true })
                .await
                .unwrap()
        );
        assert_eq!(f.core.matrix.active_preset(0.0), Preset::Cautious);
        assert!(
            !presence(&f, &c, PresenceParams { away: false })
                .await
                .unwrap()
        );
        assert_eq!(f.core.matrix.active_preset(0.0), Preset::Balanced);
        f.end_now().await;
    })
}

#[test]
fn the_gate_reads_the_real_clock_for_the_time_presets() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let f = front(dir.path()).await;
        // a window around the real local minute (wide enough that a minute boundary cannot flip it, wrapping at midnight)
        let real = skuld::host_now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        let m = i32::from(minute(real));
        let (from, to) = ((m + 1440 - 10) % 1440, (m + 10) % 1440);
        set_matrix(
            &f,
            json!({"preset": "cautious", "time": [
            {"when": {"between": [from, to]}, "preset": "autonomous"}]}),
        )
        .await;
        let w = who(Role::Worker);
        let verdict = |p: Preset, a: Action| effective(&[&preset(p)], &w).cell(a).verdict;
        let a = Action::ALL
            .into_iter()
            .find(|a| verdict(Preset::Autonomous, *a) != verdict(Preset::Cautious, *a))
            .expect("the presets differ somewhere");
        let e = f
            .core
            .matrix
            .effective_now(
                &f.settings,
                &f.writer,
                who(Role::Worker),
                ActionCtx::default(),
            )
            .await
            .unwrap();
        assert_eq!(e.cell(a).verdict, verdict(Preset::Autonomous, a));
        f.end_now().await;
    })
}

/// The ctx of session SID (in PLAN) with FACTS.
fn browser_ctx(sid: &str, plan: Option<&str>, facts: Value) -> ActionCtx {
    ActionCtx {
        session: Some(sid.into()),
        plan: plan.map(Into::into),
        facts: serde_json::from_value(facts).unwrap(),
        ..ActionCtx::default()
    }
}

/// A plan entity ID, written by the user.
async fn user_plan(db: &CoordDb, id: &'static str) {
    db.write(meta(Class::User), move |tx| {
        entity::create(
            tx,
            EntityNew {
                id: id.into(),
                kind: "plan".into(),
                home: Home::found(None, "a fixture"),
                title: Some("p".into()),
                status: None,
                body: None,
                priority: None,
                assignee: None,
                data: json!({}),
                origin: Origin::Recorded,
                source: None,
            },
        )?;
        Ok(())
    })
    .await
    .unwrap();
}

fn matrix_cards(tx: &WTx<'_>) -> i64 {
    tx.sql()
        .query_row("select count(*) from card where kind = 'matrix'", [], |r| {
            r.get(0)
        })
        .unwrap()
}

#[test]
fn a_retry_after_session_yes_makes_no_card() {
    saman::block_on_current(async move {
        // Balanced asks a chat for `browser`: the first try makes card 1; the user's session yes is a grant, and the
        // retry is allowed with no second card; another session still asks
        let (_d, db) = db().await;
        let g = gate();
        g.apply_setting(&json!({"preset": "balanced"})).unwrap();
        let g1 = g.clone();
        let first = db
            .write(meta(Class::System), move |tx| {
                g1.check(
                    tx,
                    &who(Role::Chat),
                    Action::Browser,
                    &browser_ctx("s1", None, json!({})),
                    1.0,
                )
            })
            .await
            .unwrap();
        let Gate::Ask(card) = first else {
            panic!("asked: {first:?}")
        };
        db.write(meta(Class::User), move |tx| {
            grants::create_matrix(
                tx,
                grants::Who::Session("s1".into()),
                "browser",
                None,
                None,
                None,
                card,
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let (retry, other, n) = db
            .write(meta(Class::System), move |tx| {
                let w = who(Role::Chat);
                let retry = g.check(
                    tx,
                    &w,
                    Action::Browser,
                    &browser_ctx("s1", None, json!({})),
                    2.0,
                )?;
                let n = matrix_cards(tx);
                let other = g.check(
                    tx,
                    &w,
                    Action::Browser,
                    &browser_ctx("s2", None, json!({})),
                    2.0,
                )?;
                Ok((retry, other, n))
            })
            .await
            .unwrap();
        assert_eq!(retry, Gate::Allow);
        assert_eq!(n, 1);
        assert!(matches!(other, Gate::Ask(c) if c != card), "{other:?}");
    })
}

#[test]
fn plan_grant_covers_every_session_of_the_plan() {
    saman::block_on_current(async move {
        let (_d, db) = db().await;
        user_plan(&db, "plan:p1").await;
        user_plan(&db, "plan:p2").await;
        db.write(meta(Class::User), |tx| {
            grants::create_matrix(
                tx,
                grants::Who::Plan("plan:p1".into()),
                "browser.web",
                None,
                None,
                None,
                9,
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let g = gate();
        g.apply_setting(&json!({"preset": "balanced"})).unwrap();
        let r = db
            .write(meta(Class::System), move |tx| {
                let mut out = Vec::new();
                for (sid, plan) in [("w1", "plan:p1"), ("w2", "plan:p1"), ("w3", "plan:p2")] {
                    let c = browser_ctx(sid, Some(plan), json!({"host": "example.com:443"}));
                    out.push(g.check(tx, &who(Role::Worker), Action::BrowserWeb, &c, 1.0)?);
                }
                // a plan's grant is for its row only
                let c = browser_ctx("w1", Some("plan:p1"), json!({}));
                out.push(g.check(tx, &who(Role::Chat), Action::Browser, &c, 1.0)?);
                Ok(out)
            })
            .await
            .unwrap();
        assert_eq!(r[0], Gate::Allow);
        assert_eq!(r[1], Gate::Allow);
        assert!(matches!(r[2], Gate::Ask(_)), "{:?}", r[2]);
        assert!(matches!(r[3], Gate::Ask(_)), "{:?}", r[3]);
    })
}

#[test]
fn never_ignores_grants() {
    saman::block_on_current(async move {
        // a live session grant, then the user's switch to Never for the row: the gate and the recheck refuse
        let (_d, db) = db().await;
        let g = gate();
        g.apply_setting(&json!({"preset": "balanced"})).unwrap();
        let g1 = g.clone();
        let card = db
            .write(meta(Class::System), move |tx| {
                let Gate::Ask(card) = g1.check(
                    tx,
                    &who(Role::Chat),
                    Action::Browser,
                    &browser_ctx("s1", None, json!({})),
                    1.0,
                )?
                else {
                    panic!("asked");
                };
                Ok(card)
            })
            .await
            .unwrap();
        db.write(meta(Class::User), move |tx| {
            grants::create_matrix(
                tx,
                grants::Who::Session("s1".into()),
                "browser",
                None,
                None,
                None,
                card,
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let g2 = g.clone();
        assert_eq!(
            db.read(move |c| Ok(g2.recheck(c, card, 2.0)))
                .await
                .unwrap(),
            Gate::Allow
        );
        g.apply_setting(&json!({"preset": "balanced", "cells": [
        {"action": "browser", "column": {"role": "chat"}, "verdict": "never"}]}))
            .unwrap();
        let g3 = g.clone();
        let now = db
            .write(meta(Class::System), move |tx| {
                g3.check(
                    tx,
                    &who(Role::Chat),
                    Action::Browser,
                    &browser_ctx("s1", None, json!({})),
                    3.0,
                )
            })
            .await
            .unwrap();
        assert!(matches!(now, Gate::Never(_)), "{now:?}");
        let later = db.read(move |c| Ok(g.recheck(c, card, 3.0))).await.unwrap();
        assert!(matches!(later, Gate::Never(_)), "{later:?}");
    })
}

#[test]
fn web_once_covers_only_its_host() {
    saman::block_on_current(async move {
        let (_d, db) = db().await;
        let at = db
            .write(meta(Class::User), |tx| {
                let at = tx.at();
                grants::create_matrix(
                    tx,
                    grants::Who::Session("s1".into()),
                    "browser.web",
                    None,
                    Some("example.com:443".into()),
                    Some(at + 600.0),
                    1,
                )?;
                let target = json!({"host": "printer.lan", "addr": "192.168.1.20", "port": 631});
                grants::create_matrix(
                    tx,
                    grants::Who::Session("s1".into()),
                    "browser.private",
                    Some(target),
                    None,
                    None,
                    2,
                )?;
                Ok(at)
            })
            .await
            .unwrap();
        let g = gate();
        g.apply_setting(&json!({"preset": "balanced"})).unwrap();
        let r = db
            .write(meta(Class::System), move |tx| {
                let w = who(Role::Worker);
                let web = |host: &str| browser_ctx("s1", None, json!({"host": host}));
                let mut out = vec![
                    g.check(
                        tx,
                        &w,
                        Action::BrowserWeb,
                        &web("example.com:443"),
                        at + 1.0,
                    )?,
                    g.check(tx, &w, Action::BrowserWeb, &web("other.org:443"), at + 1.0)?,
                    g.check(
                        tx,
                        &w,
                        Action::BrowserWeb,
                        &web("example.com:443"),
                        at + 601.0,
                    )?,
                    g.check(
                        tx,
                        &w,
                        Action::BrowserWeb,
                        &browser_ctx("s2", None, json!({"host": "example.com:443"})),
                        at + 1.0,
                    )?,
                ];
                // a private grant allows its own target only
                let private = |t: Value| browser_ctx("s1", None, json!({"target": t}));
                let same = json!({"host": "printer.lan", "addr": "192.168.1.20", "port": 631});
                let other = json!({"host": "printer.lan", "addr": "192.168.1.20", "port": 80});
                out.push(g.check(tx, &w, Action::BrowserPrivate, &private(same), at + 1.0)?);
                out.push(g.check(tx, &w, Action::BrowserPrivate, &private(other), at + 1.0)?);
                Ok(out)
            })
            .await
            .unwrap();
        assert_eq!(r[0], Gate::Allow);
        for (i, x) in r.iter().enumerate().skip(1) {
            let want_allow = i == 4;
            assert_eq!(*x == Gate::Allow, want_allow, "{i}: {x:?}");
            if !want_allow {
                assert!(matches!(x, Gate::Ask(_)), "{i}: {x:?}");
            }
        }
    })
}

/// The card of A for session s1 (in PLAN) with FACTS, asked of a chat under Balanced: its title and data.
async fn browser_card(a: Action, plan: Option<&'static str>, facts: Value) -> (String, Value) {
    let (_d, db) = db().await;
    let g = gate();
    g.apply_setting(&json!({"preset": "balanced"})).unwrap();
    db.write(meta(Class::System), move |tx| {
        let c = browser_ctx("s1", plan, facts);
        let Gate::Ask(card) = g.check(tx, &who(Role::Chat), a, &c, 1.0)? else {
            panic!("asked");
        };
        let (t, d): (String, String) =
            tx.sql()
                .query_row("select title, data from card where id = ?1", [card], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?;
        Ok((t, serde_json::from_str(&d).unwrap()))
    })
    .await
    .unwrap()
}

fn ids(d: &Value) -> Vec<&str> {
    d["choices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap())
        .collect()
}

#[test]
fn a_browser_card_lists_its_scopes_and_says_what_it_opens() {
    saman::block_on_current(async move {
        let (title, d) = browser_card(Action::Browser, None, json!({})).await;
        assert_eq!(title, "s1 wants a browser in its sandbox");
        assert_eq!(ids(&d), ["once", "session", "refuse"]);
        assert_eq!(d["choices"][0]["label"], "Allow once (10 minutes)");
        assert_eq!(d["once_window"], 600);
        assert!(d.get("body").is_none());
        let (title, d) = browser_card(
            Action::BrowserWeb,
            Some("plan:p"),
            json!({"host": "example.com:443"}),
        )
        .await;
        assert_eq!(title, "s1 wants to open web sites (first: example.com:443)");
        assert_eq!(ids(&d), ["once", "session", "plan", "refuse"]);
        assert_eq!(
            d["choices"][0]["label"],
            "Allow example.com:443 only, for 10 minutes"
        );
        assert_eq!(d["body"], WEB_BODY);
        // the other rows' cards are as they were: no choices
        let (_, d) = {
            let (_d, db) = db().await;
            let g = gate();
            g.apply_setting(&ask_commit("cautious", "ask")).unwrap();
            db.write(meta(Class::System), move |tx| {
                g.check(
                    tx,
                    &who(Role::Worker),
                    Action::Commit,
                    &ctx("git commit"),
                    1.0,
                )?;
                let d: String = tx
                    .sql()
                    .query_row("select data from card", [], |r| r.get(0))?;
                Ok(((), serde_json::from_str::<Value>(&d).unwrap()))
            })
            .await
            .unwrap()
        };
        assert!(d.get("choices").is_none(), "{d}");
    })
}

#[test]
fn a_private_card_offers_widths_for_a_lan_or_ula_literal_only() {
    saman::block_on_current(async move {
        let private = |t: &str, addr: &str, class: &str| json!({"target": {"host_port": t}, "addr": addr, "class": class});
        let (title, d) = browser_card(
            Action::BrowserPrivate,
            Some("plan:p"),
            private("192.168.1.20:8080", "192.168.1.20:8080", "lan"),
        )
        .await;
        assert_eq!(
            title,
            "s1 wants to open 192.168.1.20:8080 → 192.168.1.20:8080 (your LAN)"
        );
        assert_eq!(
            ids(&d),
            [
                "once",
                "session",
                "plan",
                "session/cidr",
                "plan/cidr",
                "session/all-private",
                "plan/all-private",
                "refuse"
            ]
        );
        assert_eq!(
            d["choices"][3]["label"],
            "Allow 192.168.1.0/24 on port 8080 for this session"
        );
        assert_eq!(d["body"], PRIVATE_BODY);
        let (_, d) = browser_card(
            Action::BrowserPrivate,
            None,
            private(
                "[fd12:3456:789a:1::5]:80",
                "[fd12:3456:789a:1::5]:80",
                "ula",
            ),
        )
        .await;
        assert_eq!(
            ids(&d),
            [
                "once",
                "session",
                "session/cidr",
                "session/all-private",
                "refuse"
            ]
        );
        assert_eq!(
            d["choices"][2]["label"],
            "Allow fd12:3456:789a:1::/64 on port 80 for this session"
        );
        // a name, the reserved name, a shared-address (CGNAT) or link-local literal: one target only; the card names the
        // range, never a tool that uses it
        for (t, addr, class, shown) in [
            ("printer.local:631", "192.168.1.20:631", "lan", "your LAN"),
            (
                "host.drgnx.internal:5173",
                "127.0.0.1:5173",
                "loopback",
                "this computer",
            ),
            (
                "100.64.0.7:22",
                "100.64.0.7:22",
                "cgnat",
                "a shared-address network (CGNAT)",
            ),
            (
                "169.254.1.2:80",
                "169.254.1.2:80",
                "link_local",
                "link-local",
            ),
        ] {
            let (title, d) =
                browser_card(Action::BrowserPrivate, None, private(t, addr, class)).await;
            assert_eq!(ids(&d), ["once", "session", "refuse"], "{t}");
            assert_eq!(title, format!("s1 wants to open {t} → {addr} ({shown})"));
        }
    })
}

#[test]
fn recheck_follows_the_grant_a_browser_card_wrote() {
    saman::block_on_current(async move {
        // a width's yes allows while its grant lives; a once's yes ends with its window
        let (_d, db) = db().await;
        let g = gate();
        g.apply_setting(&json!({"preset": "balanced"})).unwrap();
        let g1 = g.clone();
        let (cidr, web) = db
        .write(meta(Class::System), move |tx| {
            let w = who(Role::Chat);
            let lan = json!({"target": {"host_port": "192.168.1.20:80"}, "addr": "192.168.1.20:80",
                             "class": "lan"});
            let Gate::Ask(cidr) = g1.check(
                tx,
                &w,
                Action::BrowserPrivate,
                &browser_ctx("s1", None, lan),
                1.0,
            )?
            else {
                panic!("asked");
            };
            let Gate::Ask(web) = g1.check(
                tx,
                &w,
                Action::BrowserWeb,
                &browser_ctx("s1", None, json!({"host": "example.com:443"})),
                1.0,
            )?
            else {
                panic!("asked");
            };
            Ok((cidr, web))
        })
        .await
        .unwrap();
        let at = db
            .write(meta(Class::User), move |tx| {
                let at = tx.at();
                card_settle(tx, cidr, "session/cidr", at)?;
                grants::create_matrix(
                    tx,
                    grants::Who::Session("s1".into()),
                    "browser.private",
                    Some(json!({"cidr": "192.168.1.0/24", "ports": "80"})),
                    None,
                    None,
                    cidr,
                )?;
                card_settle(tx, web, "once", at)?;
                grants::create_matrix(
                    tx,
                    grants::Who::Session("s1".into()),
                    "browser.web",
                    None,
                    Some("example.com:443".into()),
                    Some(at + 600.0),
                    web,
                )?;
                Ok(at)
            })
            .await
            .unwrap();
        let r = db
            .read(move |c| {
                Ok([
                    g.recheck(c, cidr, at + 1.0),
                    g.recheck(c, web, at + 1.0),
                    g.recheck(c, web, at + 601.0),
                ])
            })
            .await
            .unwrap();
        assert_eq!(r[0], Gate::Allow);
        assert_eq!(r[1], Gate::Allow);
        assert!(
            matches!(&r[2], Gate::Never(w) if w.contains("ended")),
            "{:?}",
            r[2]
        );
    })
}

// ---- outside agents (MP-2) ----

const EXT: &str = "ext:claude:42-abcdef";

/// An outside agent as `outside::who_for` builds it: ROLE (none: unbound), its kind's agent column, its session.
fn outside(role: Option<Role>) -> Who {
    Who {
        role,
        agent: Some("ext:claude".into()),
        provider: None,
    }
}

fn outside_ctx(own_record: bool) -> ActionCtx {
    ActionCtx {
        session: Some(EXT.into()),
        own_record,
        ..ActionCtx::default()
    }
}

/// A user layer with VERDICT for every action in COLUMN.
fn every_row(column: Value, verdict: &str) -> Value {
    let cells: Vec<Value> = Action::ALL
        .iter()
        .map(|a| json!({"action": a.id(), "column": column, "verdict": verdict}))
        .collect();
    json!({"preset": "autonomous", "cells": cells})
}

async fn cells_of(db: &CoordDb, g: &MatrixGate, who: Who, ctx: ActionCtx) -> Effective {
    let g = g.clone();
    db.read(move |c| Ok(g.effective_for(c, &who, &ctx, 1.0)))
        .await
        .unwrap()
}

async fn gate_of(db: &CoordDb, g: &MatrixGate, who: Who, a: Action, ctx: ActionCtx) -> Gate {
    let g = g.clone();
    db.write(meta(Class::System), move |tx| {
        g.check(tx, &who, a, &ctx, 1.0)
    })
    .await
    .unwrap()
}

/// [Review Focus 1] Rights come only from the binding: an outside agent with no role gets Never at every action,
/// even where a user layer allows its own column.
#[test]
fn an_unbound_outside_agent_gets_nothing_even_with_an_allow_cell() {
    saman::block_on_current(async move {
        let (_d, db) = db().await;
        let g = gate();
        g.apply_setting(&every_row(json!({"agent": "ext:claude"}), "allow"))
            .unwrap();
        for own in [true, false] {
            let e = cells_of(&db, &g, outside(None), outside_ctx(own)).await;
            for a in Action::ALL {
                assert_eq!(e.cell(a).verdict, Verdict::Never, "{} own={own}", a.id());
            }
            let r = gate_of(
                &db,
                &g,
                outside(None),
                Action::GraphChange,
                outside_ctx(own),
            )
            .await;
            assert!(matches!(r, Gate::Never(_)), "{r:?}");
        }
        let n = db.read(|c| Ok(count_cards(c))).await.unwrap();
        assert_eq!(n, 0, "no card for an unbound agent");
    })
}

fn count_cards(c: &urdr::Connection) -> i64 {
    c.query_row("select count(*) from card where kind = 'matrix'", [], |r| {
        r.get(0)
    })
    .unwrap()
}

/// [MP-2] A bound worker outside agent under Balanced: the worker column on its own records; Ask (a card) for
/// `graph.change` on another's; never a task done.
#[test]
fn a_bound_worker_outside_agent_follows_the_worker_column() {
    saman::block_on_current(async move {
        let (_d, db) = db().await;
        let g = gate();
        g.apply_setting(&json!({"preset": "balanced"})).unwrap();
        let w = || outside(Some(Role::Worker));
        let own = cells_of(&db, &g, w(), outside_ctx(true)).await;
        assert_eq!(own.cell(Action::GraphChange).verdict, Verdict::Allow);
        assert_eq!(own.cell(Action::CodeEdit).verdict, Verdict::Allow);
        assert_eq!(own.cell(Action::TaskDone).verdict, Verdict::Never);
        assert_eq!(
            gate_of(&db, &g, w(), Action::GraphChange, outside_ctx(true)).await,
            Gate::Allow
        );
        let other = gate_of(&db, &g, w(), Action::GraphChange, outside_ctx(false)).await;
        assert!(matches!(other, Gate::Ask(n) if n > 0), "{other:?}");
        // the card names the outside agent's session and that the record is not its own
        let data: String = db
            .read(|c| {
                Ok(
                    c.query_row("select data from card where kind = 'matrix'", [], |r| {
                        r.get(0)
                    })?,
                )
            })
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&data).unwrap();
        assert_eq!(
            (v["session"].clone(), v["own_record"].clone()),
            (json!(EXT), json!(false))
        );
        // a manager outside agent is given at most an Ask where the caps hold, though Autonomous allows a manager a
        // task done
        g.apply_setting(&json!({"preset": "autonomous"})).unwrap();
        let m = cells_of(&db, &g, outside(Some(Role::Manager)), outside_ctx(true)).await;
        for a in norn::matrix::OUTSIDE_NEVER {
            assert_eq!(m.cell(a).verdict, Verdict::Never, "{}", a.id());
        }
        for a in norn::matrix::OUTSIDE_ASK_AT_MOST {
            assert!(m.cell(a).verdict >= Verdict::Ask, "{}", a.id());
        }
        assert_eq!(m.cell(Action::TaskDone).verdict, Verdict::Ask);
    })
}

/// [Task 19] An outside agent never changes an acceptance level and accepts a stream only through a card: a bound
/// manager under Autonomous, with a user layer allowing both rows in its role's and its kind's columns, gets Never for
/// the level at the gate (no card) and Ask for the stream, on its own record or another's. A drgnx manager under the same layer may accept a stream, but a level
/// change stays Never for it too.
#[test]
fn an_outside_agent_never_accepts() {
    saman::block_on_current(async move {
        let (_d, db) = db().await;
        let g = gate();
        let mut cells = Vec::new();
        for a in [Action::StreamAccept, Action::AcceptLevelChange] {
            for column in [json!({"role": "manager"}), json!({"agent": "ext:claude"})] {
                cells.push(json!({"action": a.id(), "column": column, "verdict": "allow"}));
            }
        }
        g.apply_setting(&json!({"preset": "autonomous", "cells": cells}))
            .unwrap();
        for own in [true, false] {
            let e = cells_of(&db, &g, outside(Some(Role::Manager)), outside_ctx(own)).await;
            // the level is only the user's; a stream is an Ask (a card), never an Allow
            assert_eq!(
                e.cell(Action::StreamAccept).verdict,
                Verdict::Ask,
                "own={own}"
            );
            assert_eq!(e.cell(Action::AcceptLevelChange).verdict, Verdict::Never);
            let r = gate_of(
                &db,
                &g,
                outside(Some(Role::Manager)),
                Action::AcceptLevelChange,
                outside_ctx(own),
            )
            .await;
            assert!(matches!(r, Gate::Never(_)), "own={own}: {r:?}");
        }
        assert_eq!(db.read(|c| Ok(count_cards(c))).await.unwrap(), 0, "no card");
        let manager = Who {
            role: Some(Role::Manager),
            ..Who::default()
        };
        let e = cells_of(&db, &g, manager.clone(), ActionCtx::default()).await;
        assert_eq!(e.cell(Action::StreamAccept).verdict, Verdict::Allow);
        assert_eq!(e.cell(Action::AcceptLevelChange).verdict, Verdict::Never);
        let r = gate_of(
            &db,
            &g,
            manager,
            Action::AcceptLevelChange,
            ActionCtx::default(),
        )
        .await;
        assert!(matches!(r, Gate::Never(_)), "{r:?}");
    })
}

/// [MP-2] The agent column of an outside agent's kind narrows its role's column and never widens it.
#[test]
fn the_agent_column_only_tightens() {
    saman::block_on_current(async move {
        let (_d, db) = db().await;
        let g = gate();
        g.apply_setting(&json!({"preset": "balanced", "cells": [
        {"action": "graph.change", "column": {"agent": "ext:claude"}, "verdict": "never"},
        {"action": "code.ci-config", "column": {"agent": "ext:claude"}, "verdict": "allow"},
        {"action": "task.done", "column": {"agent": "ext:claude"}, "verdict": "allow"}]}))
            .unwrap();
        let e = cells_of(&db, &g, outside(Some(Role::Worker)), outside_ctx(true)).await;
        assert_eq!(e.cell(Action::GraphChange).verdict, Verdict::Never);
        assert_eq!(e.cell(Action::CodeCiConfig).verdict, Verdict::Ask);
        assert_eq!(e.cell(Action::TaskDone).verdict, Verdict::Never);
    })
}

/// [MP-2] A project's override (the user's) narrows an outside agent in that project, and opens no cap.
#[test]
fn a_project_layer_narrows_an_outside_agent() {
    saman::block_on_current(async move {
        let (_d, db) = db().await;
        let g = gate();
        g.apply_setting(&json!({"preset": "balanced"})).unwrap();
        db.write(meta(Class::User), |tx| {
        entity::create(
            tx,
            EntityNew {
                id: "project:p".into(),
                kind: "project".into(),
                home: Home::found(None, "a fixture"),
                title: Some("p".into()),
                status: None,
                body: None,
                priority: None,
                assignee: None,
                data: json!({"matrix": [
                    {"action": "graph.change", "column": {"role": "worker"}, "verdict": "never"},
                    {"action": "task.done", "column": {"role": "worker"}, "verdict": "allow"},
                    {"action": "push.main", "column": {"agent": "ext:claude"}, "verdict": "allow"}]}),
                origin: Origin::Recorded,
                source: None,
            },
        )?;
        Ok(())
    })
    .await
    .unwrap();
        let ctx = ActionCtx {
            project: Some("project:p".into()),
            ..outside_ctx(true)
        };
        let e = cells_of(&db, &g, outside(Some(Role::Worker)), ctx.clone()).await;
        assert_eq!(e.cell(Action::GraphChange).verdict, Verdict::Never);
        // an Allow of the project's layer opens no more than an Ask for an outside agent
        assert_eq!(e.cell(Action::TaskDone).verdict, Verdict::Ask);
        // and an agent column never widens its role's Never
        assert_eq!(e.cell(Action::PushMain).verdict, Verdict::Never);
        // elsewhere the worker column stands
        let free = cells_of(&db, &g, outside(Some(Role::Worker)), outside_ctx(true)).await;
        assert_eq!(free.cell(Action::GraphChange).verdict, Verdict::Allow);
    })
}

/// [MP-2] A card an outside agent's Ask made keeps the cap when it is checked again: the matrix allowing the action
/// now does not answer it, the user does.
#[test]
fn recheck_keeps_the_outside_cap() {
    saman::block_on_current(async move {
        let (_d, db) = db().await;
        let g = gate();
        g.apply_setting(&json!({"preset": "balanced"})).unwrap();
        let card = match gate_of(
            &db,
            &g,
            outside(Some(Role::Worker)),
            Action::GraphChange,
            outside_ctx(false),
        )
        .await
        {
            Gate::Ask(n) => n,
            other => panic!("asked, got {other:?}"),
        };
        let g2 = g.clone();
        let again = db
            .read(move |c| Ok(g2.recheck(c, card, 2.0)))
            .await
            .unwrap();
        assert_eq!(again, Gate::Ask(card));
        // the user's yes answers it
        db.write(meta(Class::User), move |tx| {
            card_settle(tx, card, "allow", 3.0)?;
            Ok(())
        })
        .await
        .unwrap();
        let g2 = g.clone();
        let yes = db
            .read(move |c| Ok(g2.recheck(c, card, 4.0)))
            .await
            .unwrap();
        assert_eq!(yes, Gate::Allow);
    })
}

/// [MP-2] A delegation is never read for an outside agent: one stored under its id neither narrows nor widens it.
#[test]
fn a_delegation_never_reaches_an_outside_agent() {
    saman::block_on_current(async move {
        let (_d, db) = db().await;
        let g = gate();
        g.apply_setting(&json!({"preset": "balanced"})).unwrap();
        g.set_delegated(EXT, Delegation::default());
        let e = cells_of(&db, &g, outside(Some(Role::Worker)), outside_ctx(true)).await;
        assert_eq!(e.cell(Action::CodeEdit).verdict, Verdict::Allow);
        assert_eq!(e.cell(Action::GraphChange).verdict, Verdict::Allow);
    })
}

/// The gate's verdict on ACTION for a session of ROLE named AGENT, under the setting G holds now.
async fn job_gate(db: &CoordDb, g: &MatrixGate, role: Role, agent: &str, a: Action) -> Gate {
    let g = g.clone();
    let who = Who {
        role: Some(role),
        agent: Some(agent.into()),
        ..Who::default()
    };
    db.write(meta(Class::System), move |tx| {
        g.check(tx, &who, a, &ctx(""), 1.0)
    })
    .await
    .unwrap()
}

/// [D] pure (batch 10, items 4 and 5): an agent's session may move a job, force one and set a project's send mode under
/// Balanced (it asks under Cautious); a `never` cell of the `agents.matrix` setting blocks one row for that agent alone,
/// with the matrix's reason; and the user's layer lets a named agent through a row that is Never by default.
#[test]
fn an_agent_may_use_the_job_controls_until_a_layer_says_never() {
    saman::block_on_current(async move {
        let (_d, db) = db().await;
        let g = gate();
        let rows = [Action::JobMove, Action::JobForce, Action::JobSendMode];
        g.apply_setting(&json!({"preset": "balanced"})).unwrap();
        for a in rows {
            for role in [Role::Manager, Role::Worker] {
                assert_eq!(job_gate(&db, &g, role, "w1", a).await, Gate::Allow, "{a:?}");
            }
            assert!(matches!(
                job_gate(&db, &g, Role::Chat, "c1", a).await,
                Gate::Never(_)
            ));
        }
        g.apply_setting(&json!({"preset": "cautious"})).unwrap();
        for a in rows {
            let v = job_gate(&db, &g, Role::Worker, "w1", a).await;
            assert!(matches!(v, Gate::Ask(_)), "{a:?}: {v:?}");
        }
        // the user blocks `job.force` for workers: the other rows stay
        g.apply_setting(&json!({"preset": "balanced", "cells": [
            {"action": "job.force", "column": {"role": "worker"}, "verdict": "never"}]}))
            .unwrap();
        let blocked = job_gate(&db, &g, Role::Worker, "w1", Action::JobForce).await;
        assert!(matches!(blocked, Gate::Never(_)), "{blocked:?}");
        assert_eq!(
            job_gate(&db, &g, Role::Worker, "w1", Action::JobMove).await,
            Gate::Allow
        );
        assert_eq!(
            job_gate(&db, &g, Role::Manager, "m1", Action::JobForce).await,
            Gate::Allow
        );
    })
}

/// [D] pure (item 5): `job.urgent` is the manager's in Balanced and Autonomous, as `urgent` was; `runner.switch` and
/// `runner.bench` are Never for every agent until the user's layer allows them, for a role
#[test]
fn urgent_and_the_runner_controls_follow_the_matrix() {
    saman::block_on_current(async move {
        let (_d, db) = db().await;
        let g = gate();
        g.apply_setting(&json!({"preset": "balanced"})).unwrap();
        assert_eq!(
            job_gate(&db, &g, Role::Manager, "m1", Action::JobUrgent).await,
            Gate::Allow
        );
        for a in [Action::JobUrgent, Action::RunnerSwitch, Action::RunnerBench] {
            let v = job_gate(&db, &g, Role::Worker, "w1", a).await;
            assert!(matches!(v, Gate::Never(_)), "{a:?}: {v:?}");
        }
        for a in [Action::RunnerSwitch, Action::RunnerBench] {
            let v = job_gate(&db, &g, Role::Manager, "m1", a).await;
            assert!(matches!(v, Gate::Never(_)), "{a:?}: {v:?}");
        }
        g.apply_setting(&json!({"preset": "balanced", "cells": [
            {"action": "runner.switch", "column": {"role": "worker"}, "verdict": "allow"}]}))
            .unwrap();
        assert_eq!(
            job_gate(&db, &g, Role::Worker, "w1", Action::RunnerSwitch).await,
            Gate::Allow
        );
        // the other roles and the other rows stay Never
        assert!(matches!(
            job_gate(&db, &g, Role::Manager, "m1", Action::RunnerSwitch).await,
            Gate::Never(_)
        ));
        assert!(matches!(
            job_gate(&db, &g, Role::Worker, "w1", Action::RunnerBench).await,
            Gate::Never(_)
        ));
    })
}
