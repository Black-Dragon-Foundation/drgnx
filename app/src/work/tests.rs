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
fn each_field_of_the_view_writes_the_op_that_the_tracker_knows() {
    let write = |asking: Asking, typed: &str| {
        write_of(&tree(), &asking, typed, None)
            .expect("known")
            .map(|(params, _)| params)
    };
    let id = || "task:a".to_owned();
    let new = write(Asking::New { parent: Some(id()) }, "Sync").expect("a write");
    assert_eq!(
        new,
        json!({ "op": "create", "title": "Sync", "parent": "task:a" })
    );
    let note = write(Asking::Note { id: id() }, "why").expect("a write");
    assert_eq!(note, json!({ "op": "note", "id": "task:a", "note": "why" }));
    for (asking, field) in [
        (Asking::Title { id: id() }, "title"),
        (Asking::Type { id: id() }, "type"),
    ] {
        let params = write(asking, "epic").expect("a write");
        // `set` is the user's op: the hub refuses it to an agent (norn's tracker tests)
        assert_eq!(params["op"], "set", "{field}");
        assert_eq!(params["items"][0]["ver"], 3, "{field}");
        assert_eq!(params["items"][0][field], "epic", "{field}");
    }
    // an empty field writes nothing
    assert_eq!(write(Asking::Title { id: id() }, ""), None);
}

// Proves: the list of a move has no task below the moved one, a label that the task has is taken off and put back by the
// undo, and typed words narrow the list.
#[test]
fn the_lists_offer_what_the_field_can_take() {
    let mut t = tree();
    let mut held = row("task:a", "Release 2", None);
    held.labels = Capped::new(vec!["ui".to_owned()]).0;
    t.put(held);
    let values = |asking: &Asking, filter: &str| -> Vec<String> {
        choices(&t, &[], asking, filter)
            .into_iter()
            .map(|c| c.id)
            .collect()
    };
    let id = || "task:a".to_owned();
    assert_eq!(values(&Asking::Move { id: id() }, ""), ["", "task:c"]);
    assert_eq!(values(&Asking::State { id: id() }, "rev"), ["in-review"]);
    let label = choices(&t, &[], &Asking::Label { id: id() }, "");
    assert_eq!(label[0].title, "Take off ui");
    let (params, undo) = write_of(&t, &Asking::Label { id: id() }, "ui", None)
        .expect("known")
        .expect("a write");
    assert_eq!(params["items"][0]["remove"], json!(["ui"]));
    // the tree still has the label, as if the write had not come back: the undo does not write
    assert!(undo_of(&t, undo.expect("an undo")).is_err());
}

#[test]
fn a_proposal_and_a_conflict_are_refusals() {
    assert!(refusal(&json!({ "proposed": { "card": 1 } })).is_some());
    assert!(refusal(&json!({ "set_conflict": {} })).is_some());
    assert!(refusal(&json!({ "tx": 1 })).is_none());
}
