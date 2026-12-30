//! The review of an agent's changes and the card of an undo on the real hub link (`drgnx::review`): what the user sees of
//! the hub's answers, and what the hub is asked for when they press a key or a button. test-pattern: real socket (the stub
//! hub of `erindi::stub`); the changes are fixed by the test, and the bus is pushed as the hub would.

use drgnx::frame::App;
use lykill::{KeyEvent, Named};
use serde_json::{Value, json};

use crate::agents::{Bench, WIDE, agent, named, notices, talk};
use crate::common;

const HALF: (i32, i32) = (620, 760);
const NARROW: (i32, i32) = (400, 760);
/// A row of text is about this high.
const ROW: f32 = 40.0;

/// The change of the line LINE (0 is the first one) with the fields of MORE.
fn part(line: u32, more: &Value) -> Value {
    let mut part = json!({
        "now": {"start": line, "end": line + 1},
        "text": ["now it is new\n"], "old": ["it was old\n"],
        "before": ["over it\n"], "behind": ["under it\n"],
        "writers": [{"who": "agent", "session": "a", "name": "Claude"}],
        "proof": "recorded", "state": {"state": "open"}, "mixed": false,
    });
    let fields = part.as_object_mut().expect("a part");
    fields.extend(more.as_object().expect("its fields").clone());
    part
}

/// The user changed the same line after the agent.
fn mixed(line: u32) -> Value {
    let more = json!({
        "text": ["you wrote this\n"], "after": ["the agent wrote this\n"], "mixed": true, "also": [31],
        "writers": [{"who": "agent", "session": "a", "name": "Claude"}, {"who": "you"}],
    });
    part(line, &more)
}

fn text(path: &str, hash: &str, parts: &[Value]) -> Value {
    json!({"path": path, "kind": "edited", "hash": hash, "version": 1, "parts": parts})
}

fn row(path: &str, open: u32) -> Value {
    json!({
        "path": path, "kind": "edited",
        "marks": {"not_certain": false, "mixed": false, "no_old_text": false},
        "plus": 1, "minus": 1, "open": open, "kept": 1 - open.min(1), "undone": 0,
        "writers": [{"who": "agent", "session": "a", "name": "Claude"}], "hash": "h1",
    })
}

fn files(rows: &[Value]) -> Value {
    json!({"version": 1, "files": rows, "unreviewed": rows.len(), "keepable": rows.len()})
}

fn of_card(path: &str, hash: &str, selected: bool) -> Value {
    json!({
        "path": path, "kind": "edited",
        "marks": {"not_certain": false, "mixed": !selected, "no_old_text": false},
        "hash": hash, "parts": [if selected { part(4, &json!({})) } else { mixed(4) }],
        "selected": selected, "kept": 0, "unsaved": false,
    })
}

fn card(files: &[Value]) -> Value {
    json!({"version": 1, "files": files, "commands": 0})
}

fn run(paths: &[&str], state: &Value, refused: &Value) -> Value {
    let files: Vec<Value> = paths
        .iter()
        .map(|p| json!({"path": p, "private": false}))
        .collect();
    json!({
        "operation": 9, "session": "a", "choice": {"kind": "session"}, "files": files,
        "run": state, "refused": refused, "seen": false,
    })
}

/// The editor with the agent "a", whose panel has the keys.
fn start(b: &saman::Blocking) -> Bench<'_> {
    start_with(b, &[])
}

/// The same, and the hub has these answers from the start.
fn start_with<'b>(b: &'b saman::Blocking, more: &[(&str, Value)]) -> Bench<'b> {
    let row = agent("a", "Claude", &json!({"working": false, "review": 2}));
    let mut t = Bench::start(b, WIDE, &[row]);
    t.stub.answer("undo/runs", json!({"runs": []}));
    t.stub.answer("undo/turns", json!({"turns": []}));
    for (method, value) in more {
        t.stub.answer(method, value.clone());
    }
    t.says("2 files changed");
    t.press(1, "agent.focus");
    t.turn();
    t
}

/// Window 1 has SIZE now: in a small one the panel of the agents is a strip.
fn resize(t: &mut Bench, size: (i32, i32)) {
    common::configure(&mut t.app, 1, size);
    t.turn();
}

fn says(app: &mut App, os: u64, words: &str) -> bool {
    app.window_boxes(os).iter().any(|x| x.text == words)
}

fn sees(t: &mut Bench, words: &str) {
    t.until(words, |app| says(app, 1, words));
    t.turn();
}

/// The button of a notice in window OS.
fn show_it(t: &mut Bench, os: u64) {
    common::draw(&mut t.app, t.b, os);
    let boxes = t.app.notice_boxes(os);
    let r = boxes
        .iter()
        .find(|x| x.text == "Show it")
        .expect("the button")
        .rect;
    let b = t.b;
    common::click(
        &mut t.app,
        b,
        os,
        (r.x.0 + r.w.0 / 2.0, r.y.0 + r.h.0 / 2.0),
    );
}

fn click(t: &mut Bench, os: u64, words: &str) {
    let at = common::middle(&mut t.app, os, words);
    let b = t.b;
    common::click(&mut t.app, b, os, at);
}

/// The secondary button is clicked at AT in window 1.
fn right_click(t: &mut Bench, at: (f32, f32)) {
    t.right(at, true);
    t.right(at, false);
}

fn ctrl_enter() -> KeyEvent {
    KeyEvent {
        ctrl: true,
        ..named(Named::Enter)
    }
}

/// How many requests of METHOD came up to now that no wait took: one that is sent now comes after them.
fn sent(t: &mut Bench, method: &str) -> usize {
    t.sent(method)
}

/// The review of the agent "a" in window 1, on `src/a.rs` with PARTS.
fn review(t: &mut Bench, parts: &[Value]) {
    t.stub.answer(
        "review/files",
        files(&[row("src/a.rs", 1), row("src/b.rs", 1)]),
    );
    t.stub.answer("review/file", text("src/a.rs", "h1", parts));
    t.press(1, "agent.review");
    sees(t, "a.rs");
    sees(t, "Keep");
}

/// The card for all work of the agent "a" in window 1, with FILES.
fn undo_card(t: &mut Bench, files: &[Value], button: &str) {
    t.stub.answer("undo/card", card(files));
    t.press(1, "review.undo-all");
    sees(t, button);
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

// Proves: a button that is pressed while the page still works does nothing, and a notice says so.
fn a_press_while_the_page_works_says_that_nothing_was_done(b) {
    let mut t = start(b);
    review(&mut t, &[part(4, &json!({})), part(9, &json!({}))]);
    t.stub.hold("review/keep");
    t.press(1, "review.keep");
    t.asked("review/keep");
    assert!(!notices(&mut t.app).iter().any(|w| w.contains("Nothing was done")));
    t.press(1, "review.keep");
    assert!(
        notices(&mut t.app).iter().any(|w| w.contains("Nothing was done")),
        "{:?}",
        notices(&mut t.app)
    );
    assert_eq!(sent(&mut t, "review/keep"), 0);
    t
}

// Proves: a keep and an undo name the file by the hash and the lines that the page showed, and nothing else.
fn an_act_names_the_text_that_showed(b) {
    let mut t = start(b);
    review(&mut t, &[part(4, &json!({})), part(9, &json!({}))]);
    t.asked("review/files");
    t.stub.answer("review/keep", json!({"keep": 3, "refused": []}));
    t.stub.answer("review/undo", json!({"operation": 5, "refused": [], "ask": []}));
    t.press(1, "review.keep");
    let sent = t.asked("review/keep");
    assert_eq!(sent["params"]["session"], "a");
    let item = &sent["params"]["items"][0];
    assert_eq!(item["path"], "src/a.rs");
    assert_eq!(item["hash"], "h1");
    assert_eq!(item["parts"], json!([{"start": 4, "end": 5}]));
    // the list is read again after the answer
    t.asked_later("review/files");
    t.turn();
    t.press(1, "review.undo-file");
    let sent = t.asked_later("review/undo");
    assert_eq!(sent["params"]["path"], "src/a.rs");
    assert_eq!(sent["params"]["hash"], "h1");
    assert_eq!(sent["params"]["parts"], json!([{"start": 4, "end": 5}, {"start": 9, "end": 10}]));
    assert_eq!(sent["params"]["also"], json!([]));
    t
}

// Proves: the menu of a change has the acts of its buttons, acts on that change and not on the one that has the keys, and
// ends when the review shows another text.
fn the_menu_of_a_change_acts_on_that_change(b) {
    let mut t = start(b);
    review(&mut t, &[part(4, &json!({})), part(9, &json!({}))]);
    t.stub.answer("review/undo", json!({"operation": 5, "refused": [], "ask": []}));
    let at = common::middle(&mut t.app, 1, "Line 10");
    right_click(&mut t, at);
    let menu = t.menu();
    assert!(["Undo", "Keep"].iter().all(|w| menu.iter().any(|m| m == w)), "{menu:?}");
    t.choose("Undo");
    let sent = t.asked("review/undo");
    assert_eq!(sent["params"]["parts"], json!([{"start": 9, "end": 10}]));
    t.asked_later("review/files");
    t.turn();
    let at = common::middle(&mut t.app, 1, "Line 10");
    right_click(&mut t, at);
    assert!(!t.menu().is_empty());
    t.stub.answer("review/file", text("src/a.rs", "h2", &[part(6, &json!({}))]));
    t.stub.push(&json!({"event": "bus/change", "data": {
        "store": "edits", "instance_id": "i1", "version": 2,
        "delta": {"kind": "edits", "sessions": ["a"], "operations": []}}}));
    t.until("no menu", |app| app.menu_rows(1).is_empty() && says(app, 1, "Line 7"));
    t
}

// Proves: the menu of a file that does not show opens it, and the menu of a private file does not copy its path.
fn the_menu_of_a_file_is_about_that_file(b) {
    let mut t = start(b);
    let mut private = row("local.env", 0);
    private["kind"] = json!("private");
    private["hash"] = Value::Null;
    private["no_undo"] = json!({"why": "private"});
    t.stub.answer("review/files", files(&[row("src/a.rs", 1), row("src/b.rs", 1), private]));
    t.stub.answer("review/file", text("src/a.rs", "h1", &[part(4, &json!({}))]));
    t.press(1, "agent.review");
    sees(&mut t, "local.env");
    sees(&mut t, "Line 5");
    let at = common::middle(&mut t.app, 1, "local.env");
    right_click(&mut t, at);
    let menu = t.menu();
    assert!(!menu.iter().any(|w| w == "Copy path"), "{menu:?}");
    t.key(named(Named::Escape));
    t.asked("review/file");
    let at = common::middle(&mut t.app, 1, "b.rs");
    right_click(&mut t, at);
    t.choose("Show the changes");
    assert_eq!(t.asked_later("review/file")["params"]["path"], "src/b.rs");
    t
}

// Proves: the menu of a step opens the card of that step, and it is not the last one.
fn the_menu_of_a_step_opens_its_card(b) {
    let edit = |id: u32, path: &str| json!({
        "id": id, "kind": "edit", "path": path, "plus": 1, "minus": 1, "secs": 1, "status": "completed",
    });
    let blocks = [
        json!({"id": 1, "kind": "you", "text": "Repair the retry"}),
        edit(2, "src/first.rs"),
        edit(3, "src/last.rs"),
    ];
    let mut t = start_with(b, &[("agents/talk/open", talk(&blocks, false, false))]);
    t.stub.answer("undo/card", card(&[of_card("src/first.rs", "h1", true)]));
    t.press(1, "agent.focus");
    t.press(1, "agent.open");
    let step = |app: &App| {
        let boxes = app.agents_boxes(1);
        let it = boxes.iter().find(|x| x.text.contains("first.rs"))?.rect;
        Some((it.x.0 + it.w.0 / 2.0, it.y.0 + it.h.0 / 2.0))
    };
    t.until("the step", |app| step(app).is_some());
    let at = step(&t.app).unwrap();
    right_click(&mut t, at);
    t.choose("Undo this step\u{2026}");
    let asked = t.asked_later("undo/card");
    assert_eq!(asked["params"]["choice"], json!({"kind": "step", "entry": 2}));
    sees(&mut t, "Undo 1 file");
    t
}

// Proves: what cannot be taken back says so before the click, and asks.
fn an_undo_for_good_says_so_first(b) {
    let mut t = start(b);
    review(&mut t, &[part(4, &json!({"no_take_back": true}))]);
    assert!(says(&mut t.app, 1, "cannot be taken back"));
    t.press(1, "review.undo");
    sees(&mut t, "Undo this change for good?");
    assert_eq!(sent(&mut t, "review/undo"), 0);
    t
}

// Proves: when the user changed the same lines later, the three texts show, and the undo asks and names the operation that
// goes too; a yes sends it.
fn the_same_lines_changed_later_show_three_texts_and_ask(b) {
    let mut t = start(b);
    review(&mut t, &[mixed(4)]);
    for words in ["it was old", "the agent wrote this", "you wrote this"] {
        assert!(says(&mut t.app, 1, words), "{words}");
    }
    t.stub.answer("review/undo", json!({"operation": 5, "refused": [], "ask": []}));
    click(&mut t, 1, "Undo both\u{2026}");
    sees(&mut t, "Undo Claude\u{2019}s change and yours?");
    assert_eq!(sent(&mut t, "review/undo"), 0);
    click(&mut t, 1, "Undo both");
    let sent = t.asked("review/undo");
    assert_eq!(sent["params"]["also"], json!([31]));
    t
}

// Proves: Enter on a question that just came is Cancel, and so is Esc.
fn the_question_starts_on_cancel(b) {
    let mut t = start(b);
    review(&mut t, &[mixed(4)]);
    let title = "Undo Claude\u{2019}s change and yours?";
    t.press(1, "review.undo");
    sees(&mut t, title);
    t.key(named(Named::Enter));
    t.turn();
    assert!(!says(&mut t.app, 1, title));
    assert_eq!(sent(&mut t, "review/undo"), 0);
    t.press(1, "review.undo");
    sees(&mut t, title);
    t.key(named(Named::Escape));
    t.turn();
    assert!(!says(&mut t.app, 1, title));
    assert_eq!(sent(&mut t, "review/undo"), 0);
    t
}

// Proves: a held key undoes nothing, and an undo is about the text that shows now.
fn a_held_key_undoes_nothing(b) {
    let mut t = start(b);
    review(&mut t, &[part(4, &json!({}))]);
    t.key(named(Named::Enter));
    t.turn();
    t.app.queue_key_of(1, named(Named::Delete), true);
    t.turn();
    assert_eq!(sent(&mut t, "review/undo"), 0);
    t.stub.answer("review/file", text("src/a.rs", "h2", &[part(6, &json!({}))]));
    t.stub.answer("review/undo", json!({"operation": 5, "refused": [], "ask": []}));
    let news = json!({"event": "bus/change", "data": {
        "store": "edits", "instance_id": "i1", "version": 2,
        "delta": {"kind": "edits", "sessions": ["a"], "operations": []}}});
    t.stub.push(&news);
    sees(&mut t, "Line 7");
    t.key(named(Named::Delete));
    let sent = t.asked("review/undo");
    assert_eq!(sent["params"]["hash"], "h2", "the text that showed");
    t
}

// Proves: the reviews of two agents are two tabs, each with its own state.
fn two_reviews_stand_side_by_side(b) {
    let mut t = start(b);
    let two = [
        agent("a", "Claude", &json!({"working": false, "review": 2})),
        agent("c", "Codex", &json!({"working": false, "review": 1, "since": 1.0})),
    ];
    t.becomes(&two);
    t.says("Codex");
    review(&mut t, &[part(4, &json!({}))]);
    t.press(1, "agent.focus");
    t.key(named(Named::Down));
    t.press(1, "agent.review");
    sees(&mut t, "Review Codex\u{2019}s changes");
    let tabs = |app: &mut App, words: &str| {
        app.window_boxes(1).iter().filter(|x| x.text == words && x.rect.y.0 < 70.0).count()
    };
    assert_eq!(tabs(&mut t.app, "Review Claude\u{2019}s changes"), 1);
    assert_eq!(tabs(&mut t.app, "Review Codex\u{2019}s changes"), 1);
    // the same review does not open a second time
    t.press(1, "agent.review");
    t.turn();
    assert_eq!(tabs(&mut t.app, "Review Codex\u{2019}s changes"), 1);
    t
}

// Proves: one review in two windows shows one state of the hub, and what is selected is the window's own.
fn one_review_open_in_two_windows_shows_one_state(b) {
    let mut t = start(b);
    review(&mut t, &[part(4, &json!({}))]);
    t.second_window();
    t.press(2, "agent.focus");
    t.press(2, "agent.review");
    t.until("the review in both", |app| says(app, 2, "Line 5"));
    assert!(says(&mut t.app, 1, "Line 5"));
    t.stub.answer("review/file", text("src/a.rs", "h2", &[part(6, &json!({}))]));
    t.stub.push(&json!({"event": "bus/change", "data": {
        "store": "edits", "instance_id": "i1", "version": 2,
        "delta": {"kind": "edits", "sessions": ["a"], "operations": []}}}));
    t.until("the new text in both", |app| says(app, 1, "Line 7") && says(app, 2, "Line 7"));
    t
}

// Proves: with no room for both the files show first, a file shows its text, and the arrow and Esc go back.
fn a_narrow_pane_shows_the_list_or_the_text(b) {
    let mut t = start(b);
    t.stub.answer("review/files", files(&[row("src/a.rs", 1), row("src/b.rs", 1)]));
    t.stub.answer("review/file", text("src/a.rs", "h1", &[part(4, &json!({}))]));
    t.press(1, "agent.review");
    sees(&mut t, "b.rs");
    resize(&mut t, HALF);
    assert!(!says(&mut t.app, 1, "Line 5"), "the list has the page");
    click(&mut t, 1, "a.rs");
    sees(&mut t, "Line 5");
    assert!(!says(&mut t.app, 1, "b.rs"), "the text has the page");
    t.key(named(Named::Escape));
    sees(&mut t, "b.rs");
    assert!(!says(&mut t.app, 1, "Line 5"));
    t
}

// Proves: the arrows go through the files, and the text of the selected one shows.
fn an_arrow_shows_the_next_file(b) {
    let mut t = start(b);
    t.stub.answer("review/files", files(&[row("src/a.rs", 1), row("src/b.rs", 1)]));
    t.stub.answer("review/file", text("src/b.rs", "h1", &[part(4, &json!({}))]));
    t.press(1, "agent.review");
    sees(&mut t, "b.rs");
    assert!(!says(&mut t.app, 1, "Line 5"), "the first file is selected");
    t.key(named(Named::Down));
    sees(&mut t, "Line 5");
    t
}

// Proves: at 400 px a long line goes on in the next rows, and nothing is wider than the window.
fn a_long_line_can_be_read_in_a_narrow_pane(b) {
    let mut t = start(b);
    let long = "let the_name_of_this_value = the_name_of_a_function(with, many, arguments, in, it); ".repeat(3);
    let more = json!({"text": [format!("{long}\n")]});
    t.stub.answer("review/files", files(&[row("src/a.rs", 1), row("src/b.rs", 1)]));
    t.stub.answer("review/file", text("src/a.rs", "h1", &[part(4, &more)]));
    t.press(1, "agent.review");
    sees(&mut t, "b.rs");
    resize(&mut t, NARROW);
    click(&mut t, 1, "a.rs");
    sees(&mut t, "Line 5");
    let boxes = t.app.window_boxes(1);
    let line = boxes.iter().find(|x| x.text.contains("the_name_of_this_value"));
    let line = line.expect("the long line").rect;
    assert!(line.h.0 > ROW, "it stands in {} px", line.h.0);
    assert!(line.x.0 + line.w.0 <= 400.0, "{line:?}");
    t
}

// Proves: the card starts with what the hub selected, a check of the user adds a file, and the undo names exactly those
// files with the text that showed, and the operations that the user accepted.
fn an_undo_writes_only_what_the_card_showed(b) {
    let mut t = start(b);
    let first = [of_card("src/a.rs", "h1", true), of_card("src/b.rs", "h1", false), of_card("src/c.rs", "h1", true)];
    undo_card(&mut t, &first, "Undo 2 files");
    // the text of one file is another one now: it is not selected any more
    let then = [of_card("src/a.rs", "h1", true), of_card("src/b.rs", "h1", false), of_card("src/c.rs", "h9", true)];
    t.stub.answer("undo/card", card(&then));
    t.stub.push(&json!({"event": "bus/change", "data": {
        "store": "edits", "instance_id": "i1", "version": 2,
        "delta": {"kind": "edits", "sessions": ["a"], "operations": []}}}));
    sees(&mut t, "Undo 1 file");
    // the user selects the mixed one
    let boxes = t.app.window_boxes(1);
    let row = boxes.iter().find(|x| x.text == "b.rs").expect("its row").rect;
    // the box is before the picture of the file, which is before its name
    let at = (row.x.0 - 40.0, row.y.0 + row.h.0 / 2.0);
    common::click(&mut t.app, b, 1, at);
    sees(&mut t, "Undo 2 files");
    t.stub.answer("undo/start", json!({"operation": 9, "refused": [], "ask": []}));
    let runs = run(&["src/a.rs", "src/b.rs"], &json!({"state": "running", "done": 1, "of": 2}), &json!([]));
    t.stub.answer("undo/state", runs);
    t.key(ctrl_enter());
    let sent = t.asked("undo/start");
    let params = &sent["params"];
    assert_eq!(params["choice"], json!({"kind": "session"}));
    let files: Vec<_> = params["files"].as_array().unwrap().iter()
        .map(|f| (f["path"].as_str().unwrap(), f["hash"].as_str().unwrap())).collect();
    assert_eq!(files, [("src/a.rs", "h1"), ("src/b.rs", "h1")]);
    assert_eq!(params["also"], json!([31]));
    sees(&mut t, "Stop");
    // while it runs the key starts nothing more
    t.key(ctrl_enter());
    assert_eq!(self::sent(&mut t, "undo/start"), 0);
    t
}

// Proves: an undo whose card is closed says which files it left in a notice, and its button opens the card with them.
fn an_undo_whose_tab_is_closed_shows_its_refused_files(b) {
    let mut t = start(b);
    let refused = json!([{"path": "src/b.rs", "refused": {"why": "open-for-writing"}}]);
    let done = run(&["src/a.rs", "src/b.rs"], &json!({"state": "done", "done": 2, "of": 2}), &refused);
    t.stub.answer("undo/card", card(&[of_card("src/b.rs", "h1", true)]));
    t.stub.answer("undo/state", done.clone());
    t.stub.answer("undo/runs", json!({"runs": [done]}));
    t.stub.push(&json!({"event": "bus/change", "data": {
        "store": "edits", "instance_id": "i1", "version": 2,
        "delta": {"kind": "edits", "sessions": ["a"], "operations": ["9"]}}}));
    t.until("the notice", |app| notices(app).iter().any(|n| n == "1 file was not undone"));
    t.turn();
    show_it(&mut t, 1);
    sees(&mut t, "Not undone");
    assert_eq!(t.asked("undo/seen")["params"]["operation"], 9);
    t.until("no notice", |app| !notices(app).iter().any(|n| n == "1 file was not undone"));
    t
}

// Proves: the notice of an undo goes in all windows when its card opens in one.
fn a_notice_seen_in_one_window_goes_in_all(b) {
    let mut t = start(b);
    t.second_window();
    let stopped = run(&["src/a.rs", "src/b.rs"], &json!({"state": "stopped", "done": 1, "of": 2, "why": "crash"}), &json!([]));
    t.stub.answer("undo/card", card(&[of_card("src/b.rs", "h1", true)]));
    t.stub.answer("undo/state", stopped.clone());
    t.stub.answer("undo/runs", json!({"runs": [stopped]}));
    t.stub.push(&json!({"event": "bus/change", "data": {
        "store": "edits", "instance_id": "i1", "version": 2,
        "delta": {"kind": "edits", "sessions": ["a"], "operations": ["9"]}}}));
    let title = "An undo stopped at 1 of 2 files";
    let there = |app: &mut App, os: u64| app.notice_boxes(os).iter().any(|x| x.text == title);
    t.until("the notice in both", |app| there(app, 1) && there(app, 2));
    t.turn();
    show_it(&mut t, 2);
    t.until("no notice", |app| !there(app, 1) && !there(app, 2));
    t.until("its card", |app| says(app, 2, "Continue"));
    t
}

// Proves: a take-back of one change that the hub asks about shows the question, also when its answer names no
// operation.
fn a_take_back_of_a_change_asks_the_question_of_the_hub(b) {
    let mut t = start(b);
    let undone = part(4, &json!({"state": {"state": "undone", "operation": 9}}));
    t.stub.answer("review/files", files(&[row("src/a.rs", 1)]));
    t.stub.answer("review/file", text("src/a.rs", "h1", &[undone]));
    t.press(1, "agent.review");
    sees(&mut t, "Take back");
    t.stub.answer("review/take-back", json!({"refused": [], "ask": [40]}));
    t.press(1, "review.take-back");
    assert_eq!(t.asked("review/take-back")["params"]["operation"], 9);
    sees(&mut t, "Take the undo back?");
    t
}

// Proves: the take-back of a running undo is a run of its own, and the card says how far it is.
fn a_take_back_of_a_card_says_how_far_it_is(b) {
    let mut t = start(b);
    undo_card(&mut t, &[of_card("src/a.rs", "h1", true), of_card("src/b.rs", "h1", true)], "Undo 2 files");
    let paths = ["src/a.rs", "src/b.rs"];
    let done = run(&paths, &json!({"state": "done", "done": 2, "of": 2}), &json!([]));
    t.stub.answer("undo/start", json!({"operation": 9, "refused": [], "ask": []}));
    t.stub.answer("undo/state", done);
    t.key(ctrl_enter());
    sees(&mut t, "Take the undo back");
    let mut back = run(&paths, &json!({"state": "running", "done": 1, "of": 2}), &json!([]));
    back["operation"] = json!(11);
    back["takes_back"] = json!(9);
    t.stub.answer("review/take-back", json!({"operation": 11, "refused": [], "ask": []}));
    t.stub.answer("undo/state", back);
    click(&mut t, 1, "Take the undo back");
    sees(&mut t, "Putting back 1 of 2 files.");
    t
}

// Proves: the list says which undo is for good and which file the user deleted later, and how many files changed with
// no step that names them.
fn the_list_says_what_a_click_cannot_undo_and_what_has_no_record(b) {
    let mut t = start(b);
    let mut good = row("src/a.rs", 1);
    good["no_take_back"] = json!(true);
    let mut gone = row("src/gone.rs", 0);
    gone["no_undo"] = json!({"why": "deleted-later", "by": {"who": "you"}});
    let mut all = files(&[good, gone, row("src/b.rs", 1)]);
    all["unnamed"] = json!(3);
    t.stub.answer("review/files", all);
    t.stub.answer("review/file", text("src/a.rs", "h1", &[part(4, &json!({}))]));
    t.press(1, "agent.review");
    sees(&mut t, "cannot be taken back");
    sees(&mut t, "3 more files changed in this time, and drgnx does not know by whom.");
    t
}

// Proves: the text of a private file is not asked for, and the page says only its name.
fn a_private_file_shows_its_name_only(b) {
    let mut t = start(b);
    let mut private = row("local.env", 0);
    private["kind"] = json!("private");
    private["hash"] = Value::Null;
    private["kept"] = json!(0);
    private["no_undo"] = json!({"why": "private"});
    t.stub.answer("review/files", files(&[private, row("src/a.rs", 1)]));
    t.stub.answer("review/file", text("src/a.rs", "h1", &[part(4, &json!({}))]));
    t.press(1, "agent.review");
    sees(&mut t, "local.env");
    sees(&mut t, "Line 5");
    assert_eq!(t.asked("review/file")["params"]["path"], "src/a.rs");
    click(&mut t, 1, "local.env");
    sees(&mut t, "This is a private file. drgnx does not show its text, and does not undo its changes.");
    assert!(!says(&mut t.app, 1, "Undo file"));
    assert_eq!(sent(&mut t, "review/file"), 0);
    t
}

// Proves: the line over the message field is there while the hub says so, and its cross tells the hub which undos the
// agent does not hear of.
fn the_agent_hears_of_an_undo_until_the_user_says_no(b) {
    let mut t = start_with(b, &[
        ("agents/talk/open", talk(&[json!({"id": 1, "kind": "text", "text": "done"})], false, false)),
        ("undo/told", json!({"entries": [4, 7], "names": ["src/a.rs", "src/b.rs"], "put_back": false})),
    ]);
    t.press(1, "agent.focus");
    t.press(1, "agent.open");
    t.says("Tell Claude what you undid");
    t.press(1, "agent.told");
    t.says("Claude gets this with your message");
    t.says("src/b.rs");
    t.stub.answer("undo/untell", json!(true));
    t.stub.answer("undo/told", json!({"entries": [], "names": [], "put_back": false}));
    t.press(1, "agent.untell");
    assert_eq!(t.asked("undo/untell")["params"], json!({"session": "a", "entries": [4, 7]}));
    t.until("no line", |app| !crate::agents::says(app, 1, "Tell Claude what you undid"));
    t
}

// Proves: the line of a turn leads to the card of that turn, and a card that nobody confirms changes nothing.
fn the_line_of_a_turn_opens_its_card(b) {
    let blocks = [
        json!({"id": 1, "kind": "you", "text": "Repair the retry"}),
        json!({"id": 2, "kind": "text", "text": "done"}),
    ];
    let turns = json!({"turns": [
        {"turn": 3, "entry": 1, "at": 1_700_000_000.0, "works": false, "undo": {"line": "can"}}]});
    let mut t = start_with(b, &[
        ("agents/talk/open", talk(&blocks, false, false)),
        ("undo/turns", turns),
    ]);
    t.stub.answer("undo/card", card(&[of_card("src/a.rs", "h1", true)]));
    t.press(1, "agent.focus");
    t.press(1, "agent.open");
    t.says("Undo\u{2026}");
    t.turn();
    t.click(1, "Undo\u{2026}");
    let asked = t.asked_later("undo/card");
    assert_eq!(asked["params"], json!({"session": "a", "choice": {"kind": "turn", "turn": 3}}));
    sees(&mut t, "Undo 1 file");
    click(&mut t, 1, "Cancel");
    t.turn();
    assert!(!says(&mut t.app, 1, "Undo 1 file"));
    assert_eq!(sent(&mut t, "undo/start"), 0);
    t
}

}
