use runstav::methods::tasks::{BelowSum, OutlineKind, OutlineRow};
use runstav::types::Capped;
use serde_json::json;

use super::*;

fn row(id: &str, title: &str, parent: Option<&str>) -> OutlineRow {
    OutlineRow {
        id: id.to_owned(),
        kind: OutlineKind::Task,
        parent: parent.map(str::to_owned),
        title: title.to_owned(),
        word: None,
        state: "open".to_owned(),
        can_claim: true,
        parts: 0,
        waits_for: Capped::default(),
        priority: None,
        labels: Capped::default(),
        holder: None,
        ver: 3,
        below: BelowSum::default(),
        steps: None,
        from_file: false,
    }
}

fn tree() -> Tree {
    let mut t = Tree::default();
    t.put(row("task:a", "Release 2", None));
    t.put(row("task:b", "Offline mode", Some("task:a")));
    t.put(row("task:c", "Offline tests", None));
    t
}

#[test]
fn a_move_names_the_parent_that_the_user_saw_and_is_taken_back_from_the_new_one() {
    let asking = Asking::Move {
        id: "task:b".into(),
    };
    let (params, undo) = write_of(&tree(), &asking, "offline tests", None)
        .expect("found")
        .expect("a write");
    assert_eq!(
        params["moves"][0],
        json!({ "id": "task:b", "parent": "task:c", "from": "task:a" })
    );
    let back = undo_of(&tree(), undo.expect("an undo")).expect("possible");
    assert_eq!(
        back["moves"][0],
        json!({ "id": "task:b", "parent": "task:a", "from": "task:c" })
    );
}

#[test]
fn words_of_two_titles_name_no_task() {
    let asking = Asking::Move {
        id: "task:b".into(),
    };
    let why = write_of(&tree(), &asking, "offline", None).expect_err("two hits");
    assert!(why.contains("2 tasks"), "{why}");
}

#[test]
fn an_undo_of_a_field_that_somebody_changed_since_writes_nothing() {
    let undo = Undo::Field {
        id: "task:a".into(),
        field: "title",
        wrote: "Release 3".into(),
        old: "Release 2".into(),
    };
    assert!(undo_of(&tree(), undo).is_err());
}

#[test]
fn a_proposal_and_a_conflict_are_refusals() {
    assert!(refusal(&json!({ "proposed": { "card": 1 } })).is_some());
    assert!(refusal(&json!({ "set_conflict": {} })).is_some());
    assert!(refusal(&json!({ "tx": 1 })).is_none());
}
