//! The conversations of the Agents panel on the real hub link (`drgnx::agents`): what shows of them in the panel and in a
//! tab, and what becomes of the messages that the user writes. test-pattern: real socket (the stub hub of
//! `erindi::stub`); the blocks are fixed by the test, and its events pushed as the hub would.

use drgnx::frame::App;
use lykill::{KeyEvent, Named};
use serde_json::{Value, json};

use crate::agents::{Bench, WIDE, agent, asks, named, notices, place, says, talk, words};
use crate::common;
use crate::explorer::{Wire, app_at};
use crate::work::restarts;

fn said(id: u64, text: &str) -> Value {
    json!({"id": id, "kind": "text", "text": text})
}

/// The lines "line N" for each N of IDS.
fn lines(ids: std::ops::Range<u64>) -> Vec<Value> {
    ids.map(|n| said(n, &format!("line {n}"))).collect()
}

/// The hub says that the blocks of SESSION from FROM on are BLOCKS now: its event SEQ.
fn news(t: &Bench, session: &str, seq: u64, from: u64, blocks: &[Value]) {
    t.stub.push(&json!({"event": "agent-talk", "data": {
        "session": session, "epoch": 1, "seq": seq, "from": from, "blocks": blocks}}));
}

/// The conversation of the agent "a", which is selected, shows in the panel of window OS, with the keys in its field.
fn open(t: &mut Bench, os: u64) {
    t.press(os, "agent.focus");
    t.press(os, "agent.open");
    t.until("the conversation", |app| app.agents_reads(os));
    field(t, "a");
}

/// The text that was written before is read, so the field of SESSION is there.
fn field(t: &mut Bench, session: &str) {
    t.until("the field", |app| app.agents_draft(session).is_some());
    t.turn();
}

fn typed(t: &mut Bench, os: u64, text: &str) {
    let b = t.b;
    common::type_keys(&mut t.app, b, os, text);
}

/// The file IO that [`typed_before_the_read`] holds. It goes on when the test says so, and at the latest when this
/// drops: a failed assertion ends the test at once.
struct Held(Option<std::sync::Arc<std::sync::Barrier>>);

impl Held {
    fn go(mut self) {
        self.lets_go();
    }

    fn lets_go(&mut self) {
        if let Some(hold) = self.0.take() {
            hold.wait();
        }
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.lets_go();
    }
}

/// The conversation of the agent "a" opens and "early" is typed for its field while the read of its journal waits. The
/// file IO goes on when the caller says so.
///
/// The IO is held before the panel knows the agent: the steps under the list are of the selected agent, and their
/// arrival asks for its draft. A hold taken later lets that read pass now and then, and the field is there at once.
fn typed_before_the_read(t: &mut Bench) -> Held {
    let hold = Held(Some(t.app.hold_io()));
    t.says("1 running");
    t.press(1, "agent.focus");
    t.press(1, "agent.open");
    t.until("the conversation", |app| app.agents_reads(1));
    typed(t, 1, "early");
    assert_eq!(t.app.agents_draft("a"), None, "the journal is not read yet");
    hold
}

fn draft(t: &Bench, session: &str) -> String {
    t.app.agents_draft(session).unwrap_or_default()
}

/// A click on the button of the agents panel in the status bar of window 1, and the next frame.
fn status_button(t: &mut Bench) {
    let b = t.b;
    common::draw(&mut t.app, b, 1);
    let boxes = t.app.window_boxes(1);
    let icon = boxes
        .iter()
        .find(|f| f.kind == "icon" && f.text == "panel-right");
    let r = icon.expect("the button of the status bar").rect;
    common::click(&mut t.app, b, 1, (r.x.0 + r.w.0 / 2.0, r.y.0 + r.h.0 / 2.0));
    common::draw(&mut t.app, b, 1);
}

fn shift(n: Named) -> KeyEvent {
    KeyEvent {
        shift: true,
        ..named(n)
    }
}

/// The top edge of what says WORDS in window OS.
fn top(app: &App, os: u64, words: &str) -> f32 {
    let boxes = app.agents_boxes(os);
    let it = boxes.iter().find(|x| x.text == words);
    it.unwrap_or_else(|| panic!("nothing says {words}"))
        .rect
        .y
        .0
}

macro_rules! tests {
    ($($(#[$m:meta])* fn $name:ident($b:ident) $body:block)*) => {
        $(
            $(#[$m])*
            #[test]
            fn $name() {
                saman::entry(|$b: &saman::Blocking| drop($body)).unwrap();
            }
        )*
    };
}

tests! {

// Proves: the x in the head of a conversation hides the panel and the status bar's button brings back the same
// conversation with the text that was not sent; the keys are in the file meanwhile; a restart keeps the panel hidden.
fn a_hidden_panel_comes_back_with_the_conversation_and_stays_hidden(b) {
    let mut t = Bench::start(b, WIDE, &[agent("a", "Claude", &json!({}))]);
    let file = eitri::fs::canonicalize(b, t.dir.path().join("proj")).unwrap().join("a.rs");
    eitri::fs::write(b, &file, "text\n").unwrap();
    t.app.open_now(b, &file).unwrap();
    t.app.open_named_file(1).unwrap();
    t.turn();
    t.says("1 running");
    crate::pane::read_done(b, &t.rt, &mut t.app, &file);
    open(&mut t, 1);
    typed(&mut t, 1, "half");
    common::draw(&mut t.app, b, 1);
    let all = t.app.cards(1).len();
    let x = t.app.agents_boxes(1).into_iter().find(|f| f.kind == "button" && f.text == "Hide the agents panel").expect("the x").rect;
    common::click(&mut t.app, b, 1, (x.x.0 + x.w.0 / 2.0, x.y.0 + x.h.0 / 2.0));
    common::draw(&mut t.app, b, 1);
    assert_eq!(t.app.cards(1).len(), all - 1, "hidden");
    typed(&mut t, 1, "zz");
    common::draw(&mut t.app, b, 1);
    let shown = t.app.window_text(1);
    assert!(shown.contains("Not saved"), "the keys are in the file: {shown}");
    assert_eq!(draft(&t, "a"), "half");
    status_button(&mut t);
    assert_eq!(t.app.cards(1).len(), all, "shown again");
    assert!(t.app.agents_reads(1), "the same conversation");
    assert_eq!(draft(&t, "a"), "half");

    let mut t = restarts(t, true);
    t.says("1 running");
    t.press(1, "agent.toggle");
    common::draw(&mut t.app, b, 1);
    let hidden = t.app.cards(1).len();
    let mut t = restarts(t, false);
    common::draw(&mut t.app, b, 1);
    assert_eq!(t.app.cards(1).len(), hidden, "hidden over a restart");
    t
}

// Proves: while the panel is hidden it does not open by itself, the button says how many agents wait, and a press
// shows it; a narrow window opens and closes it as a drawer.
fn a_hidden_panel_says_who_waits(b) {
    let mut t = Bench::start(b, WIDE, &[agent("a", "Claude", &json!({}))]);
    t.says("1 running");
    common::draw(&mut t.app, b, 1);
    let all = t.app.cards(1).len();
    t.press(1, "agent.toggle");
    t.becomes(&[asks("a", "Claude", &[1])]);
    let waits = |app: &mut App| {
        let boxes = app.window_boxes(1);
        let icon = boxes.iter().find(|f| f.kind == "icon" && f.text == "panel-right");
        icon.is_some_and(|i| {
            boxes.iter().any(|f| f.text == "1" && (i.rect.x.0 - f.rect.x.0 - f.rect.w.0).abs() < 12.0
                && (f.rect.y.0 - i.rect.y.0).abs() < 12.0)
        })
    };
    t.until("the number on the button", |app| {
        common::draw(app, b, 1);
        waits(app)
    });
    assert_eq!(t.app.cards(1).len(), all - 1, "still hidden");
    status_button(&mut t);
    assert_eq!(t.app.cards(1).len(), all, "shown");

    let mut t = Bench::start(b, (640, 900), &[agent("a", "Claude", &json!({}))]);
    t.turn();
    t.press(1, "agent.toggle");
    t.says("1 running");
    t.press(1, "agent.toggle");
    common::draw(&mut t.app, b, 1);
    assert!(!says(&t.app, 1, "1 running"), "the drawer closed");
    t
}

// Proves: the last steps stand under the list; Enter opens the conversation with the keys in its field, Enter sends, Shift
// Enter makes a line, and Esc goes back with the text that was not sent.
fn a_conversation_opens_over_the_list_and_goes_back(b) {
    let mut t = Bench::start(b, WIDE, &[agent("a", "Claude", &json!({"task": "repair the retry"}))]);
    let blocks = [
        json!({"id": 1, "kind": "you", "text": "Repair the retry"}),
        said(2, "I read the gateway first."),
        json!({"id": 3, "kind": "step", "title": "Read src/gateway.rs", "tool": "read", "status": "completed", "secs": 3}),
    ];
    t.stub.answer("agents/talk/open", talk(&blocks, false, false));
    t.says("Claude \u{b7} repair the retry");
    t.says("src/gateway.rs");
    assert!(!says(&t.app, 1, "I read the gateway first."), "the list has the steps only");
    t.press(1, "agent.focus");
    t.key(named(Named::Enter));
    t.says("I read the gateway first.");
    assert!(says(&t.app, 1, "repair the retry"));
    assert!(!says(&t.app, 1, "1 running"), "the list is not there");
    field(&mut t, "a");
    typed(&mut t, 1, "one");
    t.key(shift(Named::Enter));
    typed(&mut t, 1, "two");
    assert_eq!(draft(&t, "a"), "one\ntwo");
    assert_eq!(t.sent("agents/send"), 0);
    t.key(named(Named::Escape));
    t.says("1 running");
    assert_eq!(draft(&t, "a"), "one\ntwo");
    t.key(named(Named::Enter));
    t.says("I read the gateway first.");
    t.turn();
    t.key(named(Named::Enter));
    let sent = t.asked("agents/send");
    assert_eq!(sent["params"]["text"], "one\ntwo");
    t.until("an empty field", |app| app.agents_draft("a").as_deref() == Some(""));
    t
}

// Proves: text that comes does not move what the user reads, and a button says how much came; it goes to the end.
fn text_that_comes_does_not_move_what_you_read(b) {
    let mut t = Bench::start(b, WIDE, &[agent("a", "Claude", &json!({}))]);
    t.stub.answer("agents/talk/open", talk(&lines(1..101), false, false));
    t.says("1 running");
    open(&mut t, 1);
    t.says("line 100");
    // at its end it follows
    news(&t, "a", 1, 100, &[said(100, "line 100"), said(101, "line 101")]);
    t.says("line 101");
    let at = place(&t.app, 1, "line 101");
    common::wheel(&mut t.app, b, 1, at, -900.0, 0);
    t.turn();
    assert!(!says(&t.app, 1, "line 101"));
    let seen = words(&t.app, 1).into_iter().filter(|w| w.starts_with("line ")).nth(8);
    let seen = seen.expect("lines are there");
    let before = top(&t.app, 1, &seen);
    for seq in 2..5 {
        let id = 100 + seq;
        news(&t, "a", seq, id, &[said(id, &format!("line {id}"))]);
        t.says(&format!("{} newer", seq - 1));
        assert_eq!(top(&t.app, 1, &seen), before);
    }
    t.click(1, "3 newer");
    t.says("line 104");
    t.turn();
    assert!(!says(&t.app, 1, "3 newer"));
    t
}

// Proves: of a long conversation the editor holds the part round the place where the user reads, and reads the rest page by
// page while he goes up; each page comes in over what he reads and does not move it.
fn ten_thousand_blocks_stay_in_the_memory_limit(b) {
    let mut t = Bench::start(b, WIDE, &[agent("a", "Claude", &json!({}))]);
    t.stub.answer("agents/talk/open", talk(&lines(9_901..10_001), true, false));
    t.stub.hold("agents/talk/page");
    t.says("1 running");
    open(&mut t, 1);
    t.says("line 10000");
    let (mut first, mut most) = (9_901, 0);
    let mut pages = 0;
    for _ in 0..400 {
        // the middle of the panel
        common::wheel(&mut t.app, b, 1, (1_240.0, 400.0), -1_200.0, 0);
        t.turn();
        if t.stub.waiting("agents/talk/page") > 0 {
            let ask = t.asked("agents/talk/page");
            assert_eq!(ask["params"]["before"], first);
            first -= 200;
            let seen = words(&t.app, 1).into_iter().find(|w| w.starts_with("line "));
            let seen = seen.expect("lines are there");
            let before = top(&t.app, 1, &seen);
            let page = talk(&lines(first..first + 200), first > 1, true);
            t.stub.push(&json!({"id": ask["id"], "result": page}));
            let had = t.app.agents_holds(1);
            t.until("the page", |app| app.agents_holds(1) != had);
            t.turn();
            assert_eq!(top(&t.app, 1, &seen), before, "{seen}");
            pages += 1;
        }
        most = most.max(t.app.agents_holds(1).0);
        if pages == 8 {
            break;
        }
    }
    assert_eq!(pages, 8, "the first block here is {first}");
    assert!(most <= 800, "{most} blocks");
    t
}

// Proves: the user stands on the line that says that earlier text is on its way: when that text comes, the lines that he
// reads stay where they are.
fn the_text_that_comes_over_its_first_line_moves_nothing(b) {
    let mut t = Bench::start(b, WIDE, &[agent("a", "Claude", &json!({}))]);
    t.stub.answer("agents/talk/open", talk(&lines(101..201), true, false));
    t.stub.hold("agents/talk/page");
    t.says("1 running");
    open(&mut t, 1);
    t.says("line 200");
    common::wheel(&mut t.app, b, 1, (1_240.0, 400.0), -100_000.0, 0);
    t.turn();
    t.says("Earlier text is on its way");
    let before = top(&t.app, 1, "line 101");
    let ask = t.asked("agents/talk/page");
    let had = t.app.agents_holds(1);
    // still earlier text: the line that says it stays over what came
    t.stub.push(&json!({"id": ask["id"], "result": talk(&lines(51..101), true, true)}));
    t.until("the page", |app| app.agents_holds(1) != had);
    t.turn();
    assert_eq!(top(&t.app, 1, "line 101"), before);
    t
}

// Proves: what the user writes is one text for an agent: it is in the other window at once, both can write in it, and it
// is there after a restart.
fn a_draft_is_there_after_a_restart_and_in_the_other_window(b) {
    let rows = [agent("a", "Claude", &json!({}))];
    let mut t = Bench::start(b, WIDE, &rows);
    t.says("1 running");
    t.second_window();
    open(&mut t, 1);
    open(&mut t, 2);
    typed(&mut t, 1, "one ");
    typed(&mut t, 2, "two");
    let all = draft(&t, "a");
    assert!(all.contains("one ") && all.contains("two"), "{all}");
    t.app.keep_unsaved(b).unwrap();
    let root = eitri::fs::canonicalize(b, t.dir.path().join("proj")).unwrap();
    let Bench { app, stub, rt, dir, .. } = t;
    drop(app);
    let mut app = app_at(b, &rt, dir.path(), stub.socket());
    common::configure(&mut app, 1, WIDE);
    app.open_now(b, &root).unwrap();
    let mut t = Bench::over(b, app, stub, rt, dir);
    t.until("the text of before", |app| app.agents_draft("a").as_deref() == Some(all.as_str()));
    assert_eq!(t.app.unsaved_tabs(), Vec::<String>::new());
    t
}

// Proves: letters that are typed while the journal of a message is read are in the message after a quit.
fn letters_typed_before_a_message_is_read_are_kept_over_a_quit(b) {
    let mut t = Bench::start(b, WIDE, &[agent("a", "Claude", &json!({}))]);
    let hold = typed_before_the_read(&mut t);
    hold.go();
    t.app.keep_unsaved(b).unwrap();
    let root = eitri::fs::canonicalize(b, t.dir.path().join("proj")).unwrap();
    let Bench { app, stub, rt, dir, .. } = t;
    drop(app);
    let mut app = app_at(b, &rt, dir.path(), stub.socket());
    common::configure(&mut app, 1, WIDE);
    app.open_now(b, &root).unwrap();
    let mut t = Bench::over(b, app, stub, rt, dir);
    t.says("1 running");
    open(&mut t, 1);
    t.until("the letters", |app| app.agents_draft("a").as_deref() == Some("early"));
    t
}

// Proves: letters that are typed while the journal of a message is read are in the message after the window showed
// another project, also when the user comes back before the read has answered.
fn letters_typed_before_a_message_is_read_are_kept_over_another_project(b) {
    let mut t = Bench::start(b, WIDE, &[agent("a", "Claude", &json!({}))]);
    let hold = typed_before_the_read(&mut t);
    let other = t.dir.path().join("other");
    eitri::fs::create_dir_all(b, &other).unwrap();
    let root = eitri::fs::canonicalize(b, t.dir.path().join("proj")).unwrap();
    hold.go();
    t.app.open_now(b, &other).unwrap();
    t.app.open_now(b, &root).unwrap();
    t.says("1 running");
    open(&mut t, 1);
    t.until("the letters", |app| app.agents_draft("a").as_deref() == Some("early"));
    t
}

// Proves: letters that wait for the read of a message at a project change are not lost without a word when the agent
// ends before the user comes back.
fn letters_of_an_agent_that_ends_while_another_project_shows_are_not_lost(b) {
    let mut t = Bench::start(b, WIDE, &[agent("a", "Claude", &json!({}))]);
    let hold = typed_before_the_read(&mut t);
    let other = t.dir.path().join("other");
    eitri::fs::create_dir_all(b, &other).unwrap();
    let root = eitri::fs::canonicalize(b, t.dir.path().join("proj")).unwrap();
    hold.go();
    t.app.open_now(b, &other).unwrap();
    t.goes("a", &[]);
    t.app.open_now(b, &root).unwrap();
    t.until("the notice", |app| {
        notices(app).iter().any(|n| n == "Your message to the agent was not sent")
    });
    t
}

// Proves: when the conversation goes, its text is not lost without a word, and no journal keeps it for nobody.
fn a_deleted_conversation_does_not_leave_a_draft_without_an_owner(b) {
    let c = agent("c", "Codex", &json!({}));
    let mut t = Bench::start(b, WIDE, &[agent("a", "Claude", &json!({})), c.clone()]);
    t.says("2 running");
    open(&mut t, 1);
    typed(&mut t, 1, "do not lose this");
    t.goes("a", &[c]);
    t.until("the notice", |app| {
        notices(app).iter().any(|n| n == "Your message to the agent was not sent")
    });
    assert_eq!(t.app.agents_draft("a"), None);
    t.turn();
    let boxes = t.app.notice_boxes(1);
    let r = boxes.iter().find(|x| x.text == "Copy the text").expect("the button").rect;
    common::click(&mut t.app, b, 1, (r.x.0 + r.w.0 / 2.0, r.y.0 + r.h.0 / 2.0));
    let clip = common::clipboard().map(|(text, _)| text);
    assert_eq!(clip.as_deref(), Some("do not lose this"));
    t
}

// Proves: two conversations that end at once leave two notices, and each button copies the message of its own.
fn two_messages_to_conversations_that_end_at_once_are_both_kept(b) {
    let rows = [agent("a", "Claude", &json!({})), agent("c", "Codex", &json!({}))];
    let mut t = Bench::start(b, WIDE, &rows);
    t.says("2 running");
    open(&mut t, 1);
    typed(&mut t, 1, "for the first");
    t.press(1, "agent.back");
    t.says("Codex");
    t.click(1, "Codex");
    t.press(1, "agent.open");
    field(&mut t, "c");
    typed(&mut t, 1, "for the second");
    t.goes("a", &[]);
    t.goes("c", &[]);
    let buttons = |app: &mut App| {
        let boxes = app.notice_boxes(1).into_iter();
        boxes.filter(|x| x.text == "Copy the text").map(|x| x.rect).collect::<Vec<_>>()
    };
    t.until("both notices", |app| buttons(app).len() == 2);
    t.turn();
    let mut copied = Vec::new();
    for r in buttons(&mut t.app) {
        common::click(&mut t.app, b, 1, (r.x.0 + r.w.0 / 2.0, r.y.0 + r.h.0 / 2.0));
        copied.extend(common::clipboard().map(|(text, _)| text));
    }
    copied.sort();
    assert_eq!(copied, ["for the first", "for the second"]);
    t
}

// Proves: "Delete a text" finds a message that is not sent, and takes it out of its journal and its field.
fn delete_a_text_finds_a_message_that_is_not_sent(b) {
    let mut t = Bench::start(b, WIDE, &[agent("a", "Claude", &json!({}))]);
    let none = json!({"files": [], "commits": [], "snapshots": [], "copies": [], "clean": true});
    t.stub.answer("history/forget-text", none);
    t.says("1 running");
    open(&mut t, 1);
    typed(&mut t, 1, "the-word-of-the-day");
    t.key(shift(Named::Home));
    t.app.run_id(b, 1, "history.forget-text", Value::Null);
    let message = |app: &App| {
        let rows = app.forget_rows(1).filter(|(rests, _)| *rests);
        rows.map(|(_, rows)| rows.iter().any(|r| r.contains("A message that is not sent")))
    };
    t.until("the row of the message", |app| message(app) == Some(true));
    crate::cursor::keys(&mut t.app, b, &["space", "ctrl+enter"]);
    t.until("no row of the message", |app| message(app) == Some(false));
    assert_eq!(t.app.agents_draft("a").unwrap_or_default(), "");
    t
}

// Proves: when the connection ends before the answer, the message stays, the editor says that it is not certain, and sends
// it again with the number that it had: the hub takes a number once. After the answer the field is empty.
fn a_message_is_not_sent_twice_when_the_connection_ends(b) {
    let mut t = Bench::start(b, WIDE, &[agent("a", "Claude", &json!({}))]);
    t.says("1 running");
    open(&mut t, 1);
    t.stub.hold("agents/send");
    typed(&mut t, 1, "go on");
    t.key(named(Named::Enter));
    // a second Enter sends nothing more
    t.key(named(Named::Enter));
    let first = t.asked("agents/send");
    assert_eq!(t.sent("agents/send"), 0);
    typed(&mut t, 1, " and more");
    t.stub.drop_connection();
    let again = t.asked_later("agents/send");
    assert_eq!(again["params"], first["params"]);
    assert_eq!(draft(&t, "a"), "go on and more");
    t.stub.push(&json!({"id": again["id"], "result": true}));
    t.until("what was written after it", |app| app.agents_draft("a").as_deref() == Some(" and more"));
    t.key(named(Named::Enter));
    let next = t.asked("agents/send");
    assert_eq!(next["params"]["text"], "and more");
    assert_ne!(next["params"]["request"], first["params"]["request"]);
    t
}

// Proves: with the hub away a message stays in the field, and the user hears why.
fn a_message_with_the_hub_away_stays_in_the_field(b) {
    let mut t = Bench::start(b, WIDE, &[agent("a", "Claude", &json!({}))]);
    t.stub.answer("agents/talk/open", talk(&lines(1..4), false, false));
    t.says("1 running");
    open(&mut t, 1);
    t.says("line 3");
    let gone = Wire::start(&t.rt);
    drop(std::mem::replace(&mut t.stub, gone));
    t.says("Hub away");
    assert!(says(&t.app, 1, "line 3"), "the text of the last connection stays");
    typed(&mut t, 1, "later");
    t.key(named(Named::Enter));
    t.turn();
    assert_eq!(draft(&t, "a"), "later");
    assert!(!notices(&mut t.app).is_empty());
    t
}

// Proves: two conversations are two tabs, side by side, each with its own text and its own field; keys in one do nothing
// in the other or in the panel.
fn two_conversations_stand_side_by_side(b) {
    let rows = [agent("a", "Claude", &json!({"task": "the retry"})), agent("c", "Codex", &json!({"task": "the lease"}))];
    let mut t = Bench::start(b, WIDE, &rows);
    t.stub.hold("agents/talk/open");
    t.says("2 running");
    let mut answered = std::collections::BTreeSet::new();
    for id in ["a", "c"] {
        t.press(1, "agent.focus");
        t.key(named(if id == "a" { Named::Home } else { Named::End }));
        t.press(1, "agent.open-tab");
        t.turn();
        if id == "c" {
            let group = t.app.group_ids(1)[0];
            let moved = t.app.intent(1, |d, w| {
                let tab = d.active_tab(w).expect("the second tab");
                d.move_tab(tab, smidja::MoveTarget::NewGroup(group, smidja::Side::Right), smidja::Origin::User)
            });
            moved.unwrap();
        }
        t.turn();
        while t.stub.waiting("agents/talk/open") > 0 {
            let ask = t.asked("agents/talk/open");
            let session = ask["params"]["session"].as_str().unwrap().to_owned();
            let text = [said(1, &format!("the text of {session}"))];
            t.stub.push(&json!({"id": ask["id"], "result": talk(&text, false, false)}));
            answered.insert(session);
            t.turn();
        }
    }
    t.until("both texts", |app| says(app, 1, "the text of a") && says(app, 1, "the text of c"));
    assert_eq!(answered.len(), 2);
    for title in ["the retry", "the lease"] {
        assert!(t.app.window_boxes(1).iter().any(|x| x.text == title && x.rect.y.0 < 80.0), "{title}");
    }
    field(&mut t, "a");
    field(&mut t, "c");
    typed(&mut t, 1, "for one");
    let (a, c) = (draft(&t, "a"), draft(&t, "c"));
    assert_eq!((a.as_str(), c.as_str()), ("", "for one"), "the keys are in the tab that opened last");
    assert!(!t.app.agents_have_keys(1));
    t.key(named(Named::Enter));
    assert_eq!(t.asked("agents/send")["params"]["id"], "c");
    t
}

// Proves: the menu of a conversation in a tab is about its agent, and not the one that is selected in the panel; it opens from
// the button and from the keys. The field has the menu of a text that is no file.
fn the_menu_of_a_tab_is_about_its_agent(b) {
    let rows = [agent("a", "Claude", &json!({"task": "the retry"})), agent("c", "Codex", &json!({"task": "the lease"}))];
    let mut t = Bench::start(b, WIDE, &rows);
    t.stub.answer("agents/talk/open", talk(&[said(1, "some words")], false, false));
    t.stub.answer("agents/stop", json!(true));
    t.says("2 running");
    t.press(1, "agent.focus");
    t.key(named(Named::Home));
    t.press(1, "agent.open-tab");
    field(&mut t, "a");
    t.press(1, "agent.focus");
    t.key(named(Named::End));
    t.turn();
    let tab = t.app.intent(1, |d, w| Ok(d.active_tab(w))).unwrap().expect("the tab");
    t.more(&format!("agents-talk-more:tab-{}", tab.0));
    let of_tab = t.menu();
    assert!(of_tab.iter().any(|r| r == "Take over"), "{of_tab:?}");
    assert!(!of_tab.iter().any(|r| r == "Read the conversation"), "{of_tab:?}");
    t.choose("Stop");
    assert_eq!(t.asked("agents/stop")["params"]["id"], "a");
    t.says("some words");
    t.click(1, "some words");
    t.key(named(Named::Menu));
    t.turn();
    assert_eq!(t.menu(), of_tab);
    t.key(named(Named::Escape));
    t.press(1, "agent.focus");
    t.press(1, "agent.open");
    t.until("the conversation", |app| app.agents_reads(1));
    field(&mut t, "c");
    typed(&mut t, 1, "one");
    t.key(named(Named::Menu));
    t.turn();
    let rows = ["Cut", "Copy", "Paste", "Paste an older piece\u{2026}", "Select all matches", "All commands\u{2026}"];
    assert_eq!(t.menu(), rows);
    t
}

// Proves: the text of a step with a private file is not in the editor, and a private file does not go into a message.
fn a_private_file_never_shows_its_text(b) {
    let mut t = Bench::start(b, WIDE, &[agent("a", "Claude", &json!({}))]);
    let step = json!({"id": 1, "kind": "step", "title": "Read secrets.env", "tool": "read",
        "status": "completed", "private": true, "secs": 1});
    t.stub.answer("agents/talk/open", talk(&[step], false, false));
    t.stub.answer("search/files", json!({"files": ["secrets.env"]}));
    t.stub.answer("files/private", json!({"files": ["denied"]}));
    t.says("1 running");
    open(&mut t, 1);
    t.says("\u{b7} private file, text not kept");
    t.click(1, "secrets.env");
    assert_eq!(t.sent("agents/talk/block"), 0);
    t.press(1, "agent.mention");
    typed(&mut t, 1, "secrets");
    t.until("the files", |app| app.palette_text(1).contains("secrets.env"));
    t.key(named(Named::Enter));
    t.until("the refusal", |app| {
        notices(app).iter().any(|n| n.contains("private files"))
    });
    assert_eq!(draft(&t, "a"), "");
    t.stub.answer("files/private", json!({"files": ["normal"]}));
    t.press(1, "agent.mention");
    typed(&mut t, 1, "secrets");
    t.until("the files again", |app| app.palette_text(1).contains("secrets.env"));
    t.key(named(Named::Enter));
    t.until("its path", |app| app.agents_draft("a").as_deref() == Some("@secrets.env "));
    t
}

// Proves: a message waits for its turn; the user takes it back into the field, before what he wrote meanwhile, or away.
fn a_message_that_waits_goes_back_into_the_field(b) {
    let queue = json!({"queue": [{"item": 7, "text": "add a line"}, {"item": 9, "text": "and test"}]});
    let mut t = Bench::start(b, WIDE, &[agent("a", "Claude", &queue)]);
    t.stub.answer("agents/do", json!(true));
    t.says("add a line");
    assert!(says(&t.app, 1, "and 1 more"));
    open(&mut t, 1);
    typed(&mut t, 1, "new");
    t.press(1, "agent.queue-edit");
    let sent = t.asked("agents/do");
    assert_eq!(sent["params"], json!({"id": "a", "op": "unqueue", "item": 7}));
    t.until("the text", |app| app.agents_draft("a").as_deref() == Some("add a line\n\nnew"));
    // it was gone already: another window was first
    t.stub.answer("agents/do", json!(false));
    t.press(1, "agent.queue-edit");
    t.asked("agents/do");
    assert_eq!(t.sent("agents/do"), 0);
    assert_eq!(draft(&t, "a"), "add a line\n\nnew");
    t
}

// Proves: a click on a step shows what is inside it, and the next part of a long output; a second click hides it.
fn a_step_shows_what_is_inside_it(b) {
    let mut t = Bench::start(b, WIDE, &[agent("a", "Claude", &json!({}))]);
    let step = json!({"id": 5, "kind": "step", "title": "aurora test", "tool": "execute",
        "status": "completed", "secs": 9});
    t.stub.answer("agents/talk/open", talk(&[step], false, false));
    t.stub.answer("agents/talk/block", json!({"steps": [], "diffs": [], "output": "call-1"}));
    t.stub.answer("agents/tool-output", json!({"text": "first part\n", "total_bytes": 20, "truncated": true}));
    t.says("1 running");
    open(&mut t, 1);
    t.says("aurora test");
    t.click(1, "aurora test");
    assert_eq!(t.asked("agents/talk/block")["params"], json!({"session": "a", "epoch": 1, "block": 5}));
    t.says("first part");
    assert_eq!(t.asked("agents/tool-output")["params"]["from"], 0);
    t.stub.answer("agents/tool-output", json!({"text": "last one\n", "total_bytes": 20, "truncated": false}));
    t.click(1, "Show more");
    t.says("last one");
    assert_eq!(t.asked("agents/tool-output")["params"]["from"], 11);
    assert!(says(&t.app, 1, "first part") && !says(&t.app, 1, "Show more"));
    t.click(1, "aurora test");
    t.turn();
    assert!(!says(&t.app, 1, "first part"));
    t
}

// Proves: the question of an agent whose conversation is open stands over the field; Esc answers it only when it has the
// keys, and else goes back to the list.
fn a_question_stands_over_the_field_and_takes_no_keys(b) {
    let mut t = Bench::start(b, WIDE, &[agent("a", "Claude", &json!({}))]);
    t.says("1 running");
    open(&mut t, 1);
    typed(&mut t, 1, "wait");
    t.becomes(&[asks("a", "Claude", &[1])]);
    t.says("Claude wants to run a command");
    typed(&mut t, 1, " for it");
    assert_eq!(draft(&t, "a"), "wait for it");
    assert!(!t.app.agents_ask_has_keys(1));
    t.key(named(Named::Escape));
    t.turn();
    assert!(says(&t.app, 1, "1 needs you") || says(&t.app, 1, "Agents"), "the list is back");
    assert_eq!(t.sent("agents/permission"), 0);
    t
}

}
