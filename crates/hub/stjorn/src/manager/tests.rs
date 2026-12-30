use super::*;
use crate::matrix_gate::MatrixGate;
use norn::matrix::Widening;
use runstav::methods::matrix::Verdict;
use urdr::graph::entity::Home;

fn mgr() -> Who {
    Who {
        role: Some(Role::Manager),
        agent: Some("m".into()),
        provider: None,
    }
}

fn asking(action: Action, verdict: Verdict) -> Effective {
    Effective {
        cells: [(
            action,
            Cell {
                verdict,
                limit: None,
            },
        )]
        .into_iter()
        .collect(),
    }
}

#[test]
fn delegate_refuses_a_grant_wider_than_the_managers_own() {
    let conn = urdr::open_memory().unwrap();
    let g = MatrixGate::default();
    let ctx = ActionCtx::default();
    // push.main asks for a manager (Balanced): allowing it is wider
    let wider = g.delegate(
        &conn,
        &mgr(),
        &ctx,
        "w1",
        asking(Action::PushMain, Verdict::Allow),
        0.0,
    );
    assert_eq!(
        wider,
        Err(Widening {
            action: Action::PushMain
        })
    );
    // never is narrower than anything
    assert!(
        g.delegate(
            &conn,
            &mgr(),
            &ctx,
            "w1",
            asking(Action::PushMain, Verdict::Never),
            0.0
        )
        .is_ok()
    );
    // what the manager may do alone it may hand on
    assert!(
        g.delegate(
            &conn,
            &mgr(),
            &ctx,
            "w2",
            asking(Action::CodeEdit, Verdict::Allow),
            0.0
        )
        .is_ok()
    );
}

#[test]
fn no_grant_ever_opens_what_is_never_for_everyone() {
    let conn = urdr::open_memory().unwrap();
    let g = MatrixGate::default();
    let r = g.delegate(
        &conn,
        &mgr(),
        &ActionCtx::default(),
        "w1",
        asking(Action::Unsandboxed, Verdict::Allow),
        0.0,
    );
    assert_eq!(
        r,
        Err(Widening {
            action: Action::Unsandboxed
        })
    );
}

/// A graph file with urdr's real tables, written through urdr's primitives ([`urdr::graph::Tx::for_test`] and
/// `entity::create`), and the one table the digest also reads that urdr does not own: norn's `card`.
fn graph_stub() -> urdr::Connection {
    let c = urdr::open_memory().unwrap();
    c.execute_batch(urdr::graph::schema::GRAPH_DDL).unwrap();
    c.execute_batch("create table card (id integer primary key, task text, kind text, title text, state text, tx integer);")
        .unwrap();
    c
}

/// A tx of SESSION that creates the entities (id, kind, title, status); answers its id.
fn write_entities(
    c: &mut urdr::Connection,
    session: &str,
    rows: &[(String, &str, String, &str)],
) -> i64 {
    use urdr::graph::{Class, Tx, TxMeta, entity, guard::Guard};
    let mut meta = TxMeta::new(format!("agent:{session}"), Class::Agent, "test");
    meta.session = Some(format!("session:{session}"));
    let mut tx = Tx::for_test(c, meta, std::sync::Arc::new(Guard::default()));
    for (id, kind, title, status) in rows {
        entity::create(
            &mut tx,
            entity::EntityNew {
                id: id.clone(),
                kind: (*kind).to_owned(),
                home: Home::found(None, "a fixture"),
                title: Some(title.clone()),
                status: Some((*status).to_owned()),
                body: None,
                priority: None,
                assignee: None,
                data: json!({}),
                origin: entity::Origin::Recorded,
                source: None,
            },
        )
        .unwrap();
    }
    let id = tx.id();
    tx.commit_for_test().unwrap();
    id
}

#[test]
fn a_digest_is_at_most_4_kib_and_says_what_it_left_out() {
    let mut c = graph_stub();
    let rows: Vec<_> = (0..400)
        .map(|n| (format!("report:{n}"), "report", "x".repeat(300), "done"))
        .collect();
    let tx = write_entities(&mut c, "other", &rows);
    let (text, upto) = digest(&c, 0, "mgr", &[], &Default::default()).unwrap();
    assert!(text.len() <= DIGEST_MAX, "{} bytes", text.len());
    assert!(text.contains("and "), "{text}");
    assert_eq!(upto, tx);
    // nothing after the last look: nothing to say
    assert_eq!(
        digest(&c, tx, "mgr", &[], &Default::default()).unwrap().0,
        ""
    );
}

/// A cleared wait point (`norn::tracker::notices::wait_cleared`'s `wait-cleared` note) wakes a hub-run manager: its
/// text is a line of the digest; any other note is not.
#[test]
fn a_cleared_wait_is_in_the_managers_digest() {
    use urdr::graph::{Class, Tx, TxMeta, entity, guard::Guard};
    let mut c = graph_stub();
    let mut tx = Tx::for_test(
        &mut c,
        TxMeta::new("hub", Class::System, "refs"),
        std::sync::Arc::new(Guard::default()),
    );
    for (id, kind, body) in [
        (
            "note:w1",
            "wait-cleared",
            "task:b-2 landed in rel/0.1.0 at c0ffee; task:a-3 is ready",
        ),
        ("note:w2", "handoff", "some hand-off"),
    ] {
        entity::create(
            &mut tx,
            entity::EntityNew {
                id: id.into(),
                kind: "note".into(),
                home: Home::found(None, "a fixture"),
                title: None,
                status: None,
                body: Some(body.into()),
                priority: None,
                assignee: None,
                data: json!({"kind": kind}),
                origin: entity::Origin::Recorded,
                source: None,
            },
        )
        .unwrap();
    }
    tx.commit_for_test().unwrap();
    let (text, _) = digest(&c, 0, "mgr", &[], &Default::default()).unwrap();
    assert!(
        text.contains("wait cleared: task:b-2 landed in rel/0.1.0 at c0ffee; task:a-3 is ready"),
        "{text}"
    );
    assert!(!text.contains("hand-off"), "{text}");
}

#[test]
fn a_digest_leaves_out_what_the_manager_wrote_itself() {
    let mut c = graph_stub();
    write_entities(
        &mut c,
        "mgr",
        &[("task:a".into(), "task", "mine".into(), "open")],
    );
    let theirs = write_entities(
        &mut c,
        "w1",
        &[("report:b".into(), "report", "theirs".into(), "done")],
    );
    c.execute(
        "insert into card (id, kind, title, state, tx) values (7, 'matrix', 'push', 'open', ?1)",
        [theirs],
    )
    .unwrap();
    let (text, _) = digest(&c, 0, "mgr", &["job j1 Done".into()], &Default::default()).unwrap();
    assert!(!text.contains("mine"), "{text}");
    assert!(
        text.contains("report report:b") && text.contains("card 7") && text.contains("job j1"),
        "{text}"
    );
}

#[test]
fn agent_start_args_carry_a_role_the_hub_refuses() {
    // the role is the user's: nothing a message says is read as a role
    assert_eq!(
        serde_json::from_value::<verk::manager::AgentStartArgs>(
            json!({"profile": "p", "role": "manager"})
        )
        .unwrap()
        .role,
        Some(Role::Manager)
    );
}

#[test]
fn delegated_cells_round_trip_through_the_store() {
    let e = Effective {
        cells: [
            (
                Action::CodeEdit,
                Cell {
                    verdict: Verdict::Never,
                    limit: None,
                },
            ),
            (
                Action::CommandRun,
                Cell {
                    verdict: Verdict::Never,
                    limit: None,
                },
            ),
            (
                Action::Spend,
                Cell {
                    verdict: Verdict::Allow,
                    limit: Some(runstav::methods::matrix::Limit {
                        amount: 2.0,
                        unit: Unit::Usd,
                    }),
                },
            ),
        ]
        .into_iter()
        .collect(),
    };
    let d = Delegation {
        cells: e,
        manager: Some(Manager {
            who: mgr(),
            project: Some("project:q".into()),
            plan: None,
        }),
    };
    assert_eq!(cells_from(&cells_json(&d)), Some(d.clone()));
    // one kept with no `command.run` gives the commands that its edits give
    let mut old = d.clone();
    old.cells.cells.remove(&Action::CommandRun);
    assert_eq!(cells_from(&cells_json(&old)), Some(d));
    // a lost one stays lost
    assert_eq!(
        cells_from(&cells_json(&Delegation::default())),
        Some(Delegation::default())
    );
    // unreadable (or the old form without its manager): nothing, and the caller gives the worker nothing
    assert_eq!(cells_from("not json"), None);
    assert_eq!(cells_from("[]"), None);
    assert_eq!(
        Effective::default().cell(Action::CodeEdit).verdict,
        Verdict::Never
    );
}

/// A card's title quotes its task: the card of a task that the list keeps out is no line of the digest.
#[test]
fn a_digest_has_no_card_of_a_kept_out_task() {
    let c = graph_stub();
    c.execute_batch(
        "insert into tx (id, at, actor, class, tool) values (1, 1.0, 'hub', 'system', 'fixture');
         insert into card (task, kind, title, state, tx) values ('J#1', 'agent', 'CANARY title', 'open', 1);
         insert into card (task, kind, title, state, tx) values ('J#2', 'agent', 'open title', 'open', 1);",
    )
    .unwrap();
    let kept = KeptOut::of(&["task:J#1"]);
    let (text, _) = digest(&c, 0, "mgr", &[], &kept).unwrap();
    assert!(
        text.contains("open title") && !text.contains("CANARY"),
        "{text}"
    );
    assert_eq!(kept.left_out(), 1);
}
