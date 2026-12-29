//! Births: a task's exit from none ([`task::born`], [`task::create`]), the file's own event ([`task::Event::File`],
//! [`task::of_file`]) and the plan's one writer ([`crate::plan::write`]). One row per rule of the births design.
//!
//! test-pattern: D (a schema-7 database in memory, `tracker::tests::Fx`, each step in its own committed tx).

use serde_json::{Value, json};
use urdr::graph::entity::Home;
use urdr::graph::entity::{self, EntityNew, Origin};
use urdr::graph::{Class, Tx, TxMeta};

use super::*;
use crate::plan::{self, PlanNew, PlanOp};
use crate::scope::Caller;
use crate::scope::testkit::guard;
use crate::tracker::TaskOp;
use crate::tracker::tests::Fx;

const FILE: &str = "docs/plans/p.md";

/// F as CALLER in a tx of its own, committed when it answered `Ok`.
fn as_<R, E>(
    fx: &mut Fx,
    caller: &Caller,
    f: impl FnOnce(&mut Tx<'_>) -> Result<R, E>,
) -> Result<R, E> {
    let mut tx = Tx::for_test(&mut fx.c, caller.tx_meta("test:births"), guard());
    let r = f(&mut tx);
    if r.is_ok() {
        tx.commit_for_test().unwrap();
    }
    r
}

/// The importer's caller (the user's import).
fn importer() -> Caller {
    Caller::user()
}

/// A plan head ID of FILE (MIRROR: adopted) in project alpha, as a record file's head is: its n.
fn file_plan(fx: &mut Fx, id: &str, mirror: bool) -> i64 {
    let p = fx.a;
    fx.write(TxMeta::new("user", Class::User, "test"), |tx| {
        entity::create(
            tx,
            EntityNew {
                id: id.into(),
                kind: "plan".into(),
                home: Home::project(p),
                title: Some("P".into()),
                status: Some("open".into()),
                body: None,
                priority: None,
                assignee: None,
                data: json!({"records": {"file": FILE, "mirror": mirror}}),
                origin: Origin::Imported,
                source: Some(FILE.into()),
            },
        )
        .map(|e| e.n)
    })
}

/// A birth of ID under PARENT, from FROM.
fn birth(id: &str, parent: Option<entity::Ent>, from: task::BirthFrom, data: Value) -> task::Birth {
    task::Birth {
        id: id.into(),
        home: Home::found(None, "a fixture"),
        title: Some(format!("Task {id}")),
        body: None,
        priority: None,
        data,
        parent,
        source: None,
        from,
    }
}

fn file(status: &str, reason: Option<&str>) -> task::BirthFrom {
    task::BirthFrom::File {
        file: FILE.into(),
        status: Some(status.into()),
        reason: reason.map(str::to_owned),
    }
}

fn events(fx: &Fx, id: &str, op: &str) -> i64 {
    fx.c.query_row(
        "select count(*) from event where kind = 'task' and task = ?1 and json_extract(data, '$.op') = ?2",
        (id, op),
        |r| r.get(0),
    )
    .unwrap()
}

fn has_parent_of(fx: &Fx, parent: i64, child: &str) -> bool {
    let n = fx.n(child);
    fx.c.query_row(
        "select exists (select 1 from link where src = ?1 and kind = 'parent_of' and dst = ?2 and tx_to = ?3)",
        (parent, n, urdr::graph::schema::SENTINEL),
        |r| r.get(0),
    )
    .unwrap()
}

/// B1: the tracker's create is a birth: the task's `data.state` is written from birth, and the op's one event stays
/// one.
#[test]
fn a_tracker_create_is_born_with_its_state_and_one_event() {
    let mut fx = Fx::new();
    let a = fx.agent("a");
    let t = fx.task(&a, "t");
    let e = fx.ent(&t);
    assert_eq!(e.status.as_deref(), Some("open"));
    assert!(
        e.data["state"].is_object(),
        "born with data.state: {}",
        e.data
    );
    assert_eq!(events(&fx, &t, "create"), 1);
}

/// B1, Q1: a closed parent gains no new part: the birth is refused, naming the parent, and the parent stays closed.
#[test]
fn a_birth_under_a_closed_parent_is_refused() {
    let mut fx = Fx::new();
    let user = fx.user(fx.a);
    let p = fx.task(&user, "parent");
    let close = task::Event::Close {
        as_: task::Close::Done,
    };
    as_(&mut fx, &user, |tx| task::transition(tx, &p, close, &user)).unwrap();
    let parent = fx.ent(&p);
    let got = as_(&mut fx, &user, |tx| {
        task::create(
            tx,
            birth(
                "task:child",
                Some(parent),
                task::BirthFrom::Tracker,
                json!({}),
            ),
            &user,
        )
    });
    assert_eq!(
        got.map(|_| ()),
        Err(Refused::ParentClosed { parent: p.clone() })
    );
    assert!(entity::by_id(&fx.c, "task:child").unwrap().is_none());
    assert_eq!(fx.ent(&p).status.as_deref(), Some("done"));
}

/// B1, B3: under a plan of a file only imported nothing is born; under an adopted plan the birth's `parent_of` is the
/// link writer's, while the tracker's own link op still refuses a parsed source.
#[test]
fn a_birth_under_a_plan_needs_its_file_adopted_and_links_through_the_writer() {
    let mut fx = Fx::new();
    let user = fx.user(fx.a);
    let a = fx.agent("a");
    file_plan(&mut fx, "plan:imported", false);
    let parent = entity::by_id(&fx.c, "plan:imported").unwrap().unwrap();
    let got = as_(&mut fx, &user, |tx| {
        task::create(
            tx,
            birth(
                "task:under-imported",
                Some(parent),
                task::BirthFrom::Tracker,
                json!({}),
            ),
            &user,
        )
    });
    // the link writer's refusal (`ends`), as the store's error
    let why = got.map(|_| ()).unwrap_err().to_string();
    assert!(why.contains("imported but not adopted"), "{why}");
    assert!(
        entity::by_id(&fx.c, "task:under-imported")
            .unwrap()
            .is_none()
    );
    let adopted = file_plan(&mut fx, "plan:adopted", true);
    let parent = entity::by_id(&fx.c, "plan:adopted").unwrap().unwrap();
    let data = json!({"records": {"file": FILE, "mirror": true}});
    as_(&mut fx, &user, |tx| {
        task::create(
            tx,
            birth(
                "task:under-adopted",
                Some(parent),
                task::BirthFrom::Tracker,
                data,
            ),
            &user,
        )
    })
    .unwrap();
    assert!(has_parent_of(&fx, adopted, "task:under-adopted"));
    let other = fx.task(&a, "other");
    let linked = fx.run(
        &a,
        TaskOp::Link {
            src: "plan:adopted".into(),
            kind: "parent_of".into(),
            dst: other,
        },
    );
    assert!(
        linked.is_err(),
        "the op's link from a parsed plan stays refused: {linked:?}"
    );
}

/// Q2: a file's word is its state when the state needs nothing the hub would move (no bound, no lease, no card); a
/// wait, a block or a question is open with the word kept for the views.
#[test]
fn a_files_word_is_a_state_with_no_bound() {
    let by = || FILE.to_owned();
    assert_eq!(
        task::of_file("done", None, FILE).0,
        task::State::Done { by: by() }
    );
    assert_eq!(
        task::of_file("in-review", None, FILE).0,
        task::State::InReview { by: by() }
    );
    assert_eq!(
        task::of_file("open", None, FILE),
        (task::State::Open, json!({}))
    );
    assert_eq!(
        task::of_file("running", None, FILE),
        (task::State::Open, json!({}))
    );
    assert_eq!(
        task::of_file("dropped", None, FILE).0,
        task::State::Dropped {
            why: Reason::new("the file says dropped").unwrap()
        }
    );
    for word in ["waiting", "blocked", "needs-input"] {
        assert_eq!(
            task::of_file(word, Some("on task:x"), FILE),
            (
                task::State::Open,
                json!({"status_word": word, "status_reason": "on task:x"})
            ),
            "{word}"
        );
    }
}

/// Q2: an imported file's task is born in its file's state, `data.state` written and its event row there from birth;
/// a kept wait has no bound.
#[test]
fn an_imported_files_task_is_born_with_its_state_and_event_row() {
    let mut fx = Fx::new();
    let who = importer();
    let data = json!({"records": {"file": FILE}});
    let (_, s) = as_(&mut fx, &who, |tx| {
        task::create(
            tx,
            birth("task:rec-1", None, file("done", None), data.clone()),
            &who,
        )
    })
    .unwrap();
    assert_eq!(s, task::State::Done { by: FILE.into() });
    let e = fx.ent("task:rec-1");
    assert_eq!(e.status.as_deref(), Some("done"));
    assert_eq!(e.data["state"]["by"], json!(FILE));
    assert_eq!(events(&fx, "task:rec-1", "create"), 1);
    as_(&mut fx, &who, |tx| {
        task::create(
            tx,
            birth(
                "task:rec-2",
                None,
                file("waiting", Some("on task:rec-1")),
                data,
            ),
            &who,
        )
    })
    .unwrap();
    let e = fx.ent("task:rec-2");
    assert_eq!(e.status.as_deref(), Some("open"));
    assert_eq!(e.data["records"]["status_word"], json!("waiting"));
    assert_eq!(
        e.data["state"]["until"],
        Value::Null,
        "no bound on a file the hub does not own"
    );
}

/// Q2: an imported piece's state is written by its file's event only: the file's status change goes through the
/// writer (its event row), every other event stays refused until the file is adopted.
#[test]
fn the_files_event_is_an_imported_pieces_one_writer() {
    let mut fx = Fx::new();
    let who = importer();
    let a = fx.agent("a");
    let data = json!({"records": {"file": FILE}});
    as_(&mut fx, &who, |tx| {
        task::create(
            tx,
            birth("task:rec-3", None, file("open", None), data),
            &who,
        )
    })
    .unwrap();
    let to = task::Event::File {
        to: task::State::Done { by: FILE.into() },
    };
    let moved = as_(&mut fx, &who, |tx| {
        task::transition(tx, "task:rec-3", to, &who)
    });
    assert_eq!(moved, Ok(task::State::Done { by: FILE.into() }));
    assert_eq!(events(&fx, "task:rec-3", "file"), 1);
    let claim = as_(&mut fx, &a, |tx| {
        task::transition(tx, "task:rec-3", task::Event::Claim, &a)
    });
    assert_eq!(
        claim.map(|_| ()),
        Err(Refused::ImportedNotAdopted { file: FILE.into() })
    );
}

/// B2: a plan is made by its writer, and its title is refused while its file is only imported.
#[test]
fn a_plan_is_made_and_retitled_by_its_writer() {
    let mut fx = Fx::new();
    let user = fx.user(fx.a);
    let p = fx.a;
    let made = as_(&mut fx, &user, |tx| {
        plan::write(
            tx,
            PlanOp::Create(PlanNew {
                id: None,
                home: Home::project(p),
                title: Some("A plan".into()),
                body: None,
                status: None,
                data: json!({}),
                origin: Origin::Recorded,
                source: None,
            }),
            &user,
        )
    })
    .unwrap();
    assert_eq!(made.kind, "plan");
    assert_eq!(made.status.as_deref(), Some("open"));
    let retitled = as_(&mut fx, &user, |tx| {
        plan::write(
            tx,
            PlanOp::Title {
                plan: made.clone(),
                title: "B plan".into(),
            },
            &user,
        )
    })
    .unwrap();
    assert_eq!(retitled.title.as_deref(), Some("B plan"));
    file_plan(&mut fx, "plan:file", false);
    let imported = entity::by_id(&fx.c, "plan:file").unwrap().unwrap();
    let got = as_(&mut fx, &user, |tx| {
        plan::write(
            tx,
            PlanOp::Title {
                plan: imported,
                title: "C".into(),
            },
            &user,
        )
    });
    assert!(
        matches!(&got, Err(e) if e.to_string().contains("records adopt")),
        "{got:?}"
    );
}

/// A plan file is one entity: its imported head, found by its file whether adopted or not; a file not imported is
/// none.
#[test]
fn a_plan_file_is_found_by_its_file() {
    let mut fx = Fx::new();
    file_plan(&mut fx, "plan:by-file", false);
    let got = plan::by_file(&fx.c, FILE).unwrap().map(|e| e.id);
    assert_eq!(got.as_deref(), Some("plan:by-file"));
    assert_eq!(plan::by_file(&fx.c, "docs/plans/none.md").unwrap(), None);
}
