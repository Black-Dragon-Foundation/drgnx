//! test-pattern: D
//! The list of a project's rules (`app::rules`): what the field says, the kinds of a program that is too wide, the
//! notice of a new rule with its Remove and Undo, and the line under a step that a rule allowed.

use serde_json::{Value, json};

use crate::agents::{Bench, WIDE, agent, notices, says, talk};
use crate::common;

/// A rule of the project, as `agents/rules/list` has it.
fn rule() -> Value {
    json!({"id": "grant:r1", "title": "cargo test", "exact": false, "path": "/srv/aurora", "at": 1_700_000_000.0,
        "chips": ["cargo test"], "holes": ["any package", "any test"], "files": false,
        "also_runs": ["cargo test -p core"], "still_asks": ["cargo run"],
        "can": ["Run code of the project, which agents can change. The sandbox holds it."],
        "changed": [], "changes": []})
}

fn list(rules: &[Value], added: &[&str]) -> Value {
    json!({"rules": rules, "added": added})
}

/// The list is open in window 1, and has the keys in its field.
fn at_list<'b>(b: &'b saman::Blocking, rules: &[Value]) -> Bench<'b> {
    let mut t = Bench::start(b, WIDE, &[agent("a", "Claude", &json!({}))]);
    t.stub.answer("agents/rules/list", list(rules, &[]));
    t.says("1 running");
    t.press(1, "agent.rules");
    t.asked("agents/rules/list");
    let rows = rules.len();
    t.until("the list", |app| {
        app.rules_rows(1).is_some_and(|(_, r)| r.len() == rows)
    });
    t.turn();
    t
}

fn typed(t: &mut Bench, text: &str) {
    let b = t.b;
    common::type_keys(&mut t.app, b, 1, text);
}

fn head_is(t: &mut Bench, want: &str) {
    t.until(want, |app| {
        app.rules_rows(1).is_some_and(|(head, _)| head == want)
    });
}

/// Clicks the button WORDS of a notice.
fn click_notice(t: &mut Bench, words: &str) {
    t.turn();
    let boxes = t.app.notice_boxes(1);
    let button = boxes.iter().find(|x| x.text == words);
    let r = button.unwrap_or_else(|| panic!("no button {words}")).rect;
    common::click(
        &mut t.app,
        t.b,
        1,
        (r.x.0 + r.w.0 / 2.0, r.y.0 + r.h.0 / 2.0),
    );
}

fn noticed(t: &mut Bench, words: &str) {
    t.until(words, |app| notices(app).iter().any(|n| n == words));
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
// Proves: the list shows each rule with what can change, and the field shows what the hub says a command would do.
fn the_field_says_what_the_check_does(b) {
    let mut t = at_list(b, &[rule()]);
    let (_, rows) = t.app.rules_rows(1).expect("the page");
    assert_eq!(rows, ["cargo test [any package, any test]"]);
    let part = |words: Value, free: bool, by: Value| {
        json!({"words": words, "free": free, "covered_by": by, "proposal": null, "exact": false, "why": null})
    };
    t.stub.answer("agents/rules/try", json!({"readable": true, "seen": "s", "too_wide": null, "parts": [
        part(json!(["cargo", "test"]), false, json!("grant:r1")),
        part(json!(["tail", "-20"]), true, Value::Null),
    ]}));
    typed(&mut t, "cargo test | tail -20");
    t.asked("agents/rules/try");
    head_is(&mut t, "It runs without a question");
    let shown = t.app.window_text(1);
    assert!(shown.contains("your rule \u{201c}cargo test, any package, any test\u{201d}"), "{shown}");
    assert!(shown.contains("only reads"), "{shown}");
    t
}

// Proves: a program with no subcommand says why it is too wide, and a button allows one of its kinds.
fn a_program_alone_offers_its_kinds(b) {
    let mut t = at_list(b, &[]);
    t.stub.answer("agents/rules/try", json!({"readable": true, "seen": "s", "parts": [
        {"words": ["git"], "free": false, "covered_by": null, "proposal": null, "exact": false,
            "why": "the program alone is too wide for a rule"}],
        "too_wide": {"program": "git", "why": "It would also allow git push and git reset --hard.",
            "kinds": [{"chips": ["git status", "diff"], "holes": ["only read"], "command": "git status"}]}}));
    t.stub.answer("agents/rules/add", list(&[rule()], &["grant:r1"]));
    typed(&mut t, "git");
    head_is(&mut t, "\u{201c}git\u{201d} alone is too wide for a rule");
    t.press(1, "rules.allow-0");
    let sent = t.asked("agents/rules/add");
    assert_eq!(sent["params"]["command"], "git status");
    assert_eq!(sent["params"]["writes"], true);
    noticed(&mut t, "Allowed in aurora: cargo test");
    t
}

// Proves: a new rule has a notice whose Remove takes it back, and the removal has a notice whose Undo gives the same
// rule again.
fn remove_can_be_undone(b) {
    let mut t = at_list(b, &[rule()]);
    t.stub.answer("agents/rules/try", json!({"readable": true, "seen": "s", "parts": [], "too_wide": {
        "program": "cargo", "why": "w", "kinds": [{"chips": ["cargo test"], "holes": [], "command": "cargo test"}]}}));
    t.stub.answer("agents/rules/add", list(&[rule()], &["grant:r1"]));
    t.stub.answer("agents/rules/remove", json!(true));
    t.stub.answer("agents/rules/restore", json!(true));
    typed(&mut t, "cargo");
    head_is(&mut t, "\u{201c}cargo\u{201d} alone is too wide for a rule");
    t.press(1, "rules.allow-0");
    t.asked("agents/rules/add");
    noticed(&mut t, "Allowed in aurora: cargo test");
    click_notice(&mut t, "Remove");
    let removed = t.asked("agents/rules/remove");
    assert_eq!(removed["params"], json!({"id": "grant:r1"}));
    noticed(&mut t, "Removed: cargo test");
    click_notice(&mut t, "Undo");
    let restored = t.asked("agents/rules/restore");
    assert_eq!(restored["params"], json!({"id": "grant:r1"}));
    t
}

// Proves: the line of a step that a rule allowed says so, and only the opened step names the rules and leads to the list.
fn a_step_names_its_rule(b) {
    let mut t = Bench::start(b, WIDE, &[agent("a", "Claude", &json!({}))]);
    let block = json!({"id": 1, "kind": "step", "title": "cargo test -p norn", "tool": "execute",
        "status": "completed", "secs": 4, "ruled": ["cargo test, any package, any test", "read git"]});
    t.stub.answer("agents/talk/open", talk(&[block], false, false));
    t.stub
        .answer("agents/talk/block", json!({"steps": [], "diffs": []}));
    t.says("1 running");
    t.press(1, "agent.next-needs-you");
    t.press(1, "agent.open");
    t.says("\u{b7} your rule");
    assert!(!says(&t.app, 1, "Show the rule"));
    t.click(1, "cargo test -p norn");
    t.says("Allowed by your rule cargo test, any package, any test and read git.");
    assert!(says(&t.app, 1, "Show the rule"));
    t
}
}
