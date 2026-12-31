//! The Work view over the hub (`drgnx::work`): the rows are what `tasks/outline` answers, and an act is one `tasks/write`.
//! test-pattern: real socket (the stub hub of `erindi::stub`); the hub's answers are fixed by the test.

use runstav::methods::tasks::{BelowSum, OutlineAnswer, OutlineKind, OutlineRow};
use runstav::types::Capped;
use serde_json::json;

use crate::agents::{Bench, WIDE};
use crate::common;

fn row(id: &str, title: &str, labels: &[&str]) -> OutlineRow {
    OutlineRow {
        id: id.to_owned(),
        kind: OutlineKind::Task,
        parent: None,
        title: title.to_owned(),
        word: None,
        state: "open".to_owned(),
        can_claim: true,
        parts: 0,
        waits_for: Default::default(),
        priority: None,
        labels: Capped::new(labels.iter().map(|l| (*l).to_owned()).collect()).0,
        holder: None,
        ver: 3,
        below: BelowSum::default(),
        steps: None,
        from_file: false,
    }
}

// Proves: the tasks of the hub show in the Work tab, the label of the selected one is offered to be taken off, and a click
// on that line sends one `set` of the version that was read.
#[test]
fn a_label_is_taken_off_from_the_list_of_choices() {
    saman::entry(|b| {
        let mut t = Bench::start(b, WIDE, &[]);
        let answer = OutlineAnswer {
            version: 1,
            rows: Capped::new(vec![row("task:a", "Release two", &["ui"])]).0,
            ..OutlineAnswer::default()
        };
        let answer = serde_json::to_value(&answer).expect("an answer");
        t.stub.answer("tasks/outline", answer);
        t.stub.answer("tasks/write", json!({ "tx": 1 }));
        t.press(1, "work.open");
        t.until("the task", |app| app.window_text(1).contains("Release two"));
        t.press(1, "work.next");
        t.press(1, "work.label");
        t.until("the list", |app| app.window_text(1).contains("Take off ui"));
        let at = common::middle(&mut t.app, 1, "Take off ui");
        common::click(&mut t.app, t.b, 1, at);
        let sent = t.asked_later("tasks/write");
        assert_eq!(sent["params"]["op"], "set");
        let item = &sent["params"]["items"][0];
        assert_eq!(*item, json!({ "id": "task:a", "ver": 3, "remove": ["ui"] }));
    })
    .unwrap();
}
