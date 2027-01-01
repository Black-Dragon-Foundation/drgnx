//! The Work view over the hub (`drgnx::work`): the rows are what `tasks/outline` answers, and an act is one `tasks/write`.
//! test-pattern: real socket (the stub hub of `erindi::stub`); the hub's answers are fixed by the test.

use std::path::PathBuf;

use lykill::Named;
use runstav::methods::tasks::{BelowSum, OutlineAnswer, OutlineKind, OutlineRow};
use runstav::types::Capped;
use serde_json::json;

use crate::agents::{Bench, WIDE, named};
use crate::common;
use crate::explorer::{Wire, app_without_window};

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

/// The hub's tasks are the one task ID, named TITLE.
fn hub_tasks(t: &mut Bench<'_>, id: &str, title: &str) {
    let answer = OutlineAnswer {
        version: 1,
        rows: Capped::new(vec![row(id, title, &[])]).0,
        ..OutlineAnswer::default()
    };
    let answer = serde_json::to_value(&answer).expect("an answer");
    t.stub.answer("tasks/outline", answer);
}

/// The editor ends and starts again as the program does it, with the places of its windows. OPENS: they remember no
/// window, so the project is opened in the new one; else the window of the last time brings it back.
pub(crate) fn restarts(t: Bench<'_>, opens: bool) -> Bench<'_> {
    let socket = t.stub.socket();
    restarts_at(t, opens, socket)
}

/// As [`restarts`], the new editor over the hub at SOCKET.
fn restarts_at(t: Bench<'_>, opens: bool, socket: PathBuf) -> Bench<'_> {
    let b = t.b;
    let root = eitri::fs::canonicalize(b, t.dir.path().join("proj")).unwrap();
    let Bench {
        mut app,
        stub,
        rt,
        dir,
        ..
    } = t;
    app.end_places(b);
    drop(app);
    // a call that the stub never answers keeps the old link's connection, and the stub serves one at a time
    stub.drop_connection();
    let mut app = app_without_window(b, &rt, dir.path(), socket);
    let start = app
        .start_places(b, &dir.path().join("windows"), None)
        .unwrap();
    app.add_window(1, start.size, 120);
    app.begin_places(1).unwrap();
    common::configure(&mut app, 1, WIDE);
    common::draw(&mut app, b, 1);
    if opens {
        app.open_now(b, &root).unwrap();
    }
    Bench::over(b, app, stub, rt, dir)
}

// Proves: a Work tab comes back after a restart with what was kept of it; one whose selected task is gone shows the board
// and says so.
#[test]
fn a_work_tab_comes_back_after_a_restart_and_says_that_its_task_is_gone() {
    saman::entry(|b| {
        // the first editor keeps no places: it starts again before the user opens the tab
        let mut t = restarts(Bench::start(b, WIDE, &[]), true);
        hub_tasks(&mut t, "task:a", "Release two");
        t.press(1, "work.open");
        t.until("the task", |app| app.window_text(1).contains("Release two"));
        t.press(1, "work.next");
        let mut t = restarts(t, false);
        t.until("the task in the tab", |app| {
            app.window_text(1).contains("Release two")
        });
        assert!(!t.app.window_text(1).contains("is gone"));
        hub_tasks(&mut t, "task:b", "Release three");
        let mut t = restarts(t, false);
        t.until("that the task is gone", |app| {
            let text = app.window_text(1);
            text.contains("The task that this tab showed is gone")
        });
    })
    .unwrap();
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

/// A Work tab with one task, selected, and the field of a note open with `why` in it.
fn note_typed(t: &mut Bench<'_>) {
    hub_tasks(t, "task:a", "Release two");
    t.press(1, "work.open");
    t.until("the task", |app| app.window_text(1).contains("Release two"));
    t.press(1, "work.next");
    t.press(1, "work.note");
    common::type_keys(&mut t.app, t.b, 1, "why");
}

// Proves: a note that the hub refused stays in its field with the reason; a second Enter during the wait sends nothing,
// Enter after the refusal sends the same words again, and the field goes only at the hub's yes.
#[test]
fn a_refused_note_stays_in_its_field_and_is_sent_again() {
    saman::entry(|b| {
        let mut t = Bench::start(b, WIDE, &[]);
        t.stub.hold("tasks/write");
        note_typed(&mut t);
        t.key(named(Named::Enter));
        let first = t.asked_later("tasks/write");
        assert_eq!(first["params"]["note"], "why");
        t.key(named(Named::Enter));
        t.stub
            .push(&json!({ "id": first["id"], "result": { "conflict": {} } }));
        t.until("the reason", |app| {
            app.window_text(1).contains("Somebody changed it since")
        });
        assert!(t.app.window_text(1).contains("Cancel"), "the field is gone");
        t.key(named(Named::Enter));
        let again = t.asked_later("tasks/write");
        assert_eq!(again["params"]["note"], "why");
        // what the second Enter sent would have arrived before this one
        assert_eq!(t.stub.waiting("tasks/write"), 0);
        t.stub
            .push(&json!({ "id": again["id"], "result": { "tx": 1 } }));
        t.until("the field to go", |app| {
            !app.window_text(1).contains("Cancel")
        });
    })
    .unwrap();
}

// Proves: with the hub away a note stays in its field, and the view says that nothing was changed.
#[test]
fn a_note_stays_in_its_field_while_the_hub_is_away() {
    saman::entry(|b| {
        let mut t = Bench::start(b, WIDE, &[]);
        note_typed(&mut t);
        let gone = Wire::start(&t.rt);
        drop(std::mem::replace(&mut t.stub, gone));
        t.until("the hub to be away", |app| {
            app.window_text(1).contains("The hub is away")
        });
        t.key(named(Named::Enter));
        let text = t.app.window_text(1);
        assert!(text.contains("nothing was changed"), "{text}");
        assert!(text.contains("Cancel"), "the field is gone: {text}");
    })
    .unwrap();
}

// Proves: the answer to a note is lost. Enter sends the same write again with the same `req`, so the hub applies it once;
// other words are another write with another `req`.
#[test]
fn a_note_whose_answer_is_lost_is_sent_again_as_the_same_write() {
    saman::entry(|b| {
        let mut t = Bench::start(b, WIDE, &[]);
        t.stub.hold("tasks/write");
        note_typed(&mut t);
        t.key(named(Named::Enter));
        let first = t.asked_later("tasks/write");
        assert!(first["params"]["req"].is_string(), "{first}");
        let lost = json!({ "code": "internal", "message": "no answer came" });
        t.stub.push(&json!({ "id": first["id"], "error": lost }));
        t.until("the reason", |app| {
            app.window_text(1).contains("no answer came")
        });
        t.key(named(Named::Enter));
        let again = t.asked_later("tasks/write");
        assert_eq!(again["params"], first["params"]);
        t.stub.push(&json!({ "id": again["id"], "error": lost }));
        t.until("the reason", |app| {
            app.window_text(1).contains("no answer came")
        });
        common::type_keys(&mut t.app, t.b, 1, " not");
        t.key(named(Named::Enter));
        let other = t.asked_later("tasks/write");
        assert_eq!(other["params"]["note"], "why not");
        assert_ne!(other["params"]["req"], first["params"]["req"]);
    })
    .unwrap();
}

// Proves: the window goes to another project while a note is not answered, and the hub then refuses it: the field and
// its words are there with the reason when the window comes back.
#[test]
fn a_note_refused_while_the_window_is_in_another_project_is_there_on_its_return() {
    saman::entry(|b| {
        let mut t = Bench::start(b, WIDE, &[]);
        t.stub.hold("tasks/write");
        note_typed(&mut t);
        t.key(named(Named::Enter));
        let sent = t.asked_later("tasks/write");
        t.goes_to(1, "other");
        t.until("the field to go", |app| {
            !app.window_text(1).contains("Cancel")
        });
        t.stub
            .push(&json!({ "id": sent["id"], "result": { "conflict": {} } }));
        t.goes_to(1, "proj");
        t.press(1, "work.open");
        t.until("the reason", |app| {
            app.window_text(1).contains("Somebody changed it since")
        });
        let text = t.app.window_text(1);
        assert!(text.contains("why") && text.contains("Cancel"), "{text}");
    })
    .unwrap();
}

// Proves: a window closes while its note is not answered, and the hub then refuses it: the Work view of another window
// on the project has the field, its words and the reason.
#[test]
fn a_note_of_a_closed_window_comes_to_the_next_work_view_of_its_project() {
    saman::entry(|b| {
        let mut t = Bench::start(b, WIDE, &[]);
        t.stub.hold("tasks/write");
        hub_tasks(&mut t, "task:a", "Release two");
        t.second_window();
        t.goes_to(2, "proj");
        t.press(2, "work.open");
        t.until("the task", |app| app.window_text(2).contains("Release two"));
        t.press(2, "work.next");
        t.press(2, "work.note");
        common::type_keys(&mut t.app, t.b, 2, "why");
        common::key(&mut t.app, t.b, 2, named(Named::Enter));
        let sent = t.asked_later("tasks/write");
        t.windows.retain(|w| *w != 2);
        t.app.window_closed(2);
        t.stub
            .push(&json!({ "id": sent["id"], "result": { "conflict": {} } }));
        t.press(1, "work.open");
        t.until("the reason", |app| {
            app.window_text(1).contains("Somebody changed it since")
        });
        let text = t.app.window_text(1);
        assert!(text.contains("why") && text.contains("Cancel"), "{text}");
    })
    .unwrap();
}

/// The editor starts again, its drafts kept: what was typed in the Work view before is in them. The new link has its
/// connection: a press before that sends nothing.
fn starts_again(t: Bench<'_>) -> Bench<'_> {
    let socket = t.stub.socket();
    let mut t = starts_again_at(t, socket);
    // the title is in the hub's answer alone, so it came over the new link
    t.until("the tasks over the new link", |app| {
        let text = app.window_text(1);
        text.contains("Release two") && !text.contains("The hub is away")
    });
    t
}

/// The editor starts again over the hub at SOCKET, its drafts kept.
fn starts_again_at(mut t: Bench<'_>, socket: PathBuf) -> Bench<'_> {
    t.until("the draft", |app| {
        app.work_draft_text(1).is_some_and(|d| d.contains("why"))
    });
    t.app.keep_unsaved(t.b).unwrap();
    let mut t = restarts_at(t, false, socket);
    t.app.keep_unsaved(t.b).unwrap();
    t
}

/// A bench whose editor keeps drafts and the places of its window, with a note typed in a Work tab.
fn keeps_and_types(b: &saman::Blocking) -> Bench<'_> {
    let mut t = restarts(Bench::start(b, WIDE, &[]), true);
    t.app.keep_unsaved(b).unwrap();
    t.stub.hold("tasks/write");
    note_typed(&mut t);
    t
}

// Proves: a refused note, its words, its task and the reason are there after the editor ends and starts again.
#[test]
fn a_refused_note_is_there_after_the_editor_starts_again() {
    saman::entry(|b| {
        let mut t = keeps_and_types(b);
        t.key(named(Named::Enter));
        let sent = t.asked_later("tasks/write");
        t.stub
            .push(&json!({ "id": sent["id"], "result": { "conflict": {} } }));
        t.until("the reason", |app| {
            app.window_text(1).contains("Somebody changed it since")
        });
        let mut t = starts_again(t);
        t.until("the field", |app| {
            let text = app.window_text(1);
            text.contains("Somebody changed it since") && text.contains("why")
        });
        t.press(1, "work.input-ok");
        let again = t.asked_later("tasks/write");
        assert_eq!(again["params"]["id"], "task:a");
        assert_eq!(again["params"]["note"], "why");
        // the hub refused the first one, so this is another write
        assert_ne!(again["params"]["req"], sent["params"]["req"]);
    })
    .unwrap();
}

// Proves: the editor ends before a write is answered: Enter after the start sends the same write with the same `req`, so
// the hub applies it once.
#[test]
fn a_note_on_its_way_at_the_end_is_sent_again_with_its_key() {
    saman::entry(|b| {
        let mut t = keeps_and_types(b);
        t.key(named(Named::Enter));
        let first = t.asked_later("tasks/write");
        let mut t = starts_again(t);
        t.until("the field", |app| {
            app.window_text(1)
                .contains("The editor ended before the hub answered")
        });
        t.press(1, "work.input-ok");
        let again = t.asked_later("tasks/write");
        assert_eq!(again["params"], first["params"]);
    })
    .unwrap();
}

// Proves: Enter before the link of the editor has a connection sends nothing: the view says that nothing was changed,
// and the words stay in the field.
#[test]
fn words_pressed_before_the_hub_is_there_stay_and_are_not_sent() {
    saman::entry(|b| {
        let t = keeps_and_types(b);
        // a socket where no hub answers, so the link never has a connection
        let gone = t.dir.path().join("no-hub").join("hub.sock");
        let mut t = starts_again_at(t, gone);
        t.until("the field", |app| {
            let text = app.window_text(1);
            text.contains("why") && text.contains("Cancel")
        });
        t.press(1, "work.input-ok");
        let text = t.app.window_text(1);
        assert!(text.contains("nothing was changed"), "{text}");
        assert!(
            text.contains("why") && text.contains("Cancel"),
            "the words are gone: {text}"
        );
    })
    .unwrap();
}

// Proves: words that are typed and not sent are there after the editor starts again.
#[test]
fn words_that_are_not_sent_are_there_after_the_editor_starts_again() {
    saman::entry(|b| {
        let t = keeps_and_types(b);
        let mut t = starts_again(t);
        t.until("the field", |app| {
            let text = app.window_text(1);
            text.contains("why") && text.contains("Cancel")
        });
        t.press(1, "work.input-ok");
        let sent = t.asked_later("tasks/write");
        assert_eq!(sent["params"]["note"], "why");
    })
    .unwrap();
}

fn outline(title: &str) -> serde_json::Value {
    let answer = OutlineAnswer {
        version: 1,
        rows: Capped::new(vec![row("task:a", title, &[])]).0,
        ..OutlineAnswer::default()
    };
    serde_json::to_value(&answer).expect("an answer")
}

// Proves: two windows on two projects: each Work tab shows the tasks of its window's project, and a window that goes
// to another project leaves the tasks of the other window as they are.
#[test]
fn each_window_shows_the_tasks_of_its_own_project() {
    saman::entry(|b| {
        let mut t = Bench::start(b, WIDE, &[]);
        t.stub.answer("tasks/outline", outline("Release two"));
        t.press(1, "work.open");
        t.until("the task", |app| app.window_text(1).contains("Release two"));
        t.second_window();
        t.stub.answer("tasks/outline", outline("Another plan"));
        t.goes_to(2, "other");
        t.press(2, "work.open");
        t.until("its task", |app| {
            app.window_text(2).contains("Another plan")
        });
        assert!(!t.app.window_text(2).contains("Release two"));
        assert!(t.app.window_text(1).contains("Release two"));
        assert!(!t.app.window_text(1).contains("Another plan"));
    })
    .unwrap();
}
