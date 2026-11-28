//! The view watcher's rules, one row each: the hub's own render, a checkout, an agent's claimed change, a text that
//! does not parse, a conflict with a newer record, a deleted view, an edit made while the hub was down, and the
//! notices a user's edit runs.
//! test-pattern: D (a temp org folder and work.db; the user's edit written to the file, then the watcher called).

use super::*;
use crate::records::adopt::tests::{
    SMALL, adopted, head_id, notes_about, one, set_field, set_status, status, task_id,
};
use crate::records::fixture::{Fix, fix};
use crate::records::render::render_view;
use urdr::graph::entity::Changes;
use urdr::graph::{Class, TxMeta};

const REL: &str = "docs/plans/drgnx/w.md";

/// The file at P with FROM replaced by TO (the user's save).
fn edit(p: &Path, from: &str, to: &str) {
    let text = crate::fsio::read_to_string(p).unwrap();
    assert!(text.contains(from), "{from:?} in {text:?}");
    crate::fsio::write(p, text.replacen(from, to, 1)).unwrap();
}

fn text(p: &Path) -> String {
    crate::fsio::read_to_string(p).unwrap()
}

/// An agent's claim on the file at P now (what the shell hook sends through `report_edit`).
async fn claim(f: &Fix, p: &Path) {
    let root = f.root.to_string_lossy().into_owned();
    let rel = p
        .strip_prefix(&f.root)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    f.db.write(
        TxMeta::new("ext:claude:1-ab", Class::Ext, "mcp:report_edit"),
        move |tx| {
            norn::write::event::event(
                tx,
                norn::write::event::Event {
                    at: crate::clock::wall_secs(),
                    agent: Some("ext:claude:1-ab".into()),
                    job: None,
                    task: None,
                    kind: norn::write::event::EventKind::Edit,
                    summary: "sed".into(),
                    data: Some(serde_json::json!({"root": root, "paths": [rel], "claim": true})),
                    turn: false,
                },
            )?;
            Ok(())
        },
    )
    .await
    .unwrap();
}

/// Pattern D. The user's edit of a status line is applied in the user's class.
#[test]
fn a_user_edit_of_a_status_applies_as_the_user() {
    saman::block_on_current(async move {
        let f = fix();
        let p = adopted(&f, REL, SMALL).await;
        edit(
            &p,
            "**Status:** review — built",
            "**Status:** done — merged",
        );
        let out = on_view_changed(&f.db, &p).await.unwrap();
        let ViewOutcome::AppliedAsUser(tx) = out else {
            panic!("{out:?}")
        };
        assert_eq!(status(&f, &p, "1").await, "done");
        let class = one(
            &f,
            "select class from tx where id = ?1",
            vec![tx.to_string()],
        )
        .await;
        assert_eq!(class, "user");
        assert!(text(&p).contains("**Status:** done — merged"));
    })
}

/// Pattern D. The bytes the hub rendered are its own: nothing is applied.
#[test]
fn the_hubs_own_render_is_ignored() {
    saman::block_on_current(async move {
        let f = fix();
        let p = adopted(&f, REL, SMALL).await;
        set_status(&f, &p, "1", "blocked").await;
        render_view(&f.db, &crate::records::adopt::tests::view_of(&f, &p).await)
            .await
            .unwrap();
        assert_eq!(on_view_changed(&f.db, &p).await.unwrap(), ViewOutcome::Ours);
        assert_eq!(status(&f, &p, "1").await, "blocked");
    })
}

/// Pattern D. A git checkout brings back an earlier render: no edit; the current render is written again.
#[test]
fn a_git_checkout_of_an_older_view_is_not_an_edit() {
    saman::block_on_current(async move {
        let f = fix();
        let p = adopted(&f, REL, SMALL).await;
        let old = text(&p);
        set_status(&f, &p, "1", "blocked").await;
        render_view(&f.db, &crate::records::adopt::tests::view_of(&f, &p).await)
            .await
            .unwrap();
        let now = text(&p);
        crate::fsio::write(&p, &old).unwrap();
        assert_eq!(
            on_view_changed(&f.db, &p).await.unwrap(),
            ViewOutcome::Checkout
        );
        assert_eq!(status(&f, &p, "1").await, "blocked");
        assert_eq!(text(&p), now, "the current render is back");
    })
}

/// Pattern D. A change an agent claimed (a shell edit of the view) is not applied; a rule note says so and the view is
/// rendered again.
#[test]
fn a_claimed_agent_edit_is_not_applied_and_noted() {
    saman::block_on_current(async move {
        let f = fix();
        let p = adopted(&f, REL, SMALL).await;
        let before = text(&p);
        claim(&f, &p).await;
        edit(&p, "**Status:** review — built", "**Status:** done — sed");
        assert_eq!(
            on_view_changed(&f.db, &p).await.unwrap(),
            ViewOutcome::AgentRefused
        );
        assert_eq!(status(&f, &p, "1").await, "in-review");
        assert_eq!(text(&p), before);
        let notes = notes_about(&f, &head_id(&f, &p).await).await;
        assert!(
            notes
                .iter()
                .any(|(k, b)| k == "rule" && b.contains("ext:claude:1-ab")),
            "{notes:?}"
        );
    })
}

/// Pattern D. A record changed since the last render and the user's edit of the same task: the record wins, the
/// view shows it, and the file's text is a `records-conflict` note on the task.
#[test]
fn a_record_change_and_a_view_edit_keep_the_record_and_note_the_text() {
    saman::block_on_current(async move {
        let f = fix();
        let p = adopted(&f, REL, SMALL).await;
        set_status(&f, &p, "1", "blocked").await;
        edit(
            &p,
            "**Status:** review — built",
            "**Status:** done — merged",
        );
        let id = task_id(&f, &p, "1").await;
        assert_eq!(
            on_view_changed(&f.db, &p).await.unwrap(),
            ViewOutcome::Conflict(id.clone())
        );
        assert_eq!(status(&f, &p, "1").await, "blocked");
        assert!(
            text(&p).contains("**Status:** blocked — built"),
            "{}",
            text(&p)
        );
        let notes = notes_about(&f, &id).await;
        assert!(
            notes
                .iter()
                .any(|(k, b)| k == "records-conflict" && b.contains("done — merged")),
            "{notes:?}"
        );
    })
}

/// Pattern D. A deleted view is rendered again from its records, which stay; a note says so.
#[test]
fn deleting_a_view_rerenders_it_and_keeps_the_records() {
    saman::block_on_current(async move {
        let f = fix();
        let p = adopted(&f, REL, SMALL).await;
        let before = text(&p);
        std::fs::remove_file(&p).unwrap();
        assert_eq!(
            on_view_changed(&f.db, &p).await.unwrap(),
            ViewOutcome::Deleted
        );
        assert_eq!(text(&p), before);
        assert_eq!(status(&f, &p, "1").await, "in-review");
        let notes = notes_about(&f, &head_id(&f, &p).await).await;
        assert!(notes.iter().any(|(k, _)| k == "rule"), "{notes:?}");
    })
}

/// Pattern D. An edit made while the hub was down is applied when it starts (every view against its last render).
#[test]
fn an_edit_made_while_the_hub_was_down_is_applied_at_start() {
    saman::block_on_current(async move {
        let f = fix();
        let p = adopted(&f, REL, SMALL).await;
        edit(
            &p,
            "**Status:** review — built",
            "**Status:** waiting — on B2",
        );
        let all = reconcile_all(&f.db).await.unwrap();
        assert!(
            all.iter()
                .any(|(q, o)| *q == p && matches!(o, ViewOutcome::AppliedAsUser(_))),
            "{all:?}"
        );
        assert_eq!(status(&f, &p, "1").await, "waiting");
    })
}

/// Pattern D. A view edit with a word that is no status is refused, the word named in a rule note, and the view is
/// rendered again.
#[test]
fn an_unknown_status_in_a_view_edit_is_refused_and_named() {
    saman::block_on_current(async move {
        let f = fix();
        let p = adopted(&f, REL, SMALL).await;
        let before = text(&p);
        edit(
            &p,
            "**Status:** review — built",
            "**Status:** wibble — built",
        );
        let out = on_view_changed(&f.db, &p).await.unwrap();
        let ViewOutcome::Refused(problems) = out else {
            panic!("{out:?}")
        };
        assert!(
            problems.iter().any(|x| x.message.contains("wibble")),
            "{problems:?}"
        );
        assert_eq!(status(&f, &p, "1").await, "in-review");
        assert_eq!(text(&p), before);
        let notes = notes_about(&f, &head_id(&f, &p).await).await;
        assert!(
            notes
                .iter()
                .any(|(k, b)| k == "rule" && b.contains("wibble")),
            "{notes:?}"
        );
    })
}

/// Pattern D. A task heading removed from a view deletes no task: the edit is refused and the task comes back.
#[test]
fn removing_a_task_heading_in_a_view_does_not_delete_the_task() {
    saman::block_on_current(async move {
        let f = fix();
        let p = adopted(&f, REL, SMALL).await;
        let before = text(&p);
        edit(&p, "### Task 2: b\n\n**Depends:** Task 1\n\n- [ ] y\n", "");
        let out = on_view_changed(&f.db, &p).await.unwrap();
        assert!(
            matches!(&out, ViewOutcome::Refused(v) if !v.is_empty()),
            "{out:?}"
        );
        assert_ne!(task_id(&f, &p, "2").await, "", "task 2 is still a record");
        assert_eq!(text(&p), before);
    })
}

/// Pattern D. The user closes a blocker in the view: the waiting task's assignee hears "now ready".
#[test]
fn a_view_edit_that_closes_a_blocker_sends_now_ready() {
    saman::block_on_current(async move {
        let f = fix();
        let p = adopted(&f, REL, SMALL).await;
        set_field(
            &f,
            &p,
            "2",
            Changes {
                assignee: Some(Some("agent:c".into())),
                ..Default::default()
            },
        )
        .await;
        render_view(&f.db, &crate::records::adopt::tests::view_of(&f, &p).await)
            .await
            .unwrap();
        edit(
            &p,
            "**Status:** review — built",
            "**Status:** done — merged",
        );
        let out = on_view_changed(&f.db, &p).await.unwrap();
        assert!(matches!(out, ViewOutcome::AppliedAsUser(_)), "{out:?}");
        let told = one(
            &f,
            "select cast(count(*) as text) from message where recipient = ?1 and text like '%now ready%'",
            vec!["agent:c".into()],
        )
        .await;
        assert_eq!(told, "1");
    })
}
