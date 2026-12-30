//! Questions of the Agents panel that come late, or that another agent's state could mislead (docs/guide/agents-panel.md).
//! What the user did in the meantime is what counts: where their keys are, which agent they selected, whether they
//! cancelled. test-pattern: real socket (the stub hub of `erindi::stub`); the answers that come late are held by the stub
//! and pushed by the test.

use serde_json::{Value, json};

use crate::agents::{Bench, WIDE, agent, asks, named, notices, out_of_budget, says, words};
use crate::common;
use lykill::Named;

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

/// The answer of `agents/get` for the chat of "a", in which a subagent runs.
fn busy() -> Value {
    let runs = json!([{
        "kind": "subagent", "id": "1", "description": "review the retry", "started_ms": 5,
        "status": "running", "can_cancel": true}]);
    json!({"seq": 1, "session": {"id": "a", "background": runs}})
}

fn claude() -> Value {
    agent("a", "Claude", &json!({"working": false, "since": 10.0}))
}

/// The user clicks the file a.rs in the Explorer of window 1: their keys are not in the panel.
fn go_to_a_file(t: &mut Bench) {
    t.until("the files", |app| app.window_text(1).contains("a.rs"));
    let at = common::middle(&mut t.app, 1, "a.rs");
    let b = t.b;
    common::click(&mut t.app, b, 1, at);
    t.turn();
    assert!(!t.app.agents_have_keys(1));
}

/// The folder NAME, another project, with a file in it.
fn other_project(t: &Bench, name: &str) -> std::path::PathBuf {
    let other = t.dir.path().join(name);
    eitri::fs::create_dir_all(t.b, &other).unwrap();
    eitri::fs::write(t.b, other.join("a.rs"), "x\n").unwrap();
    eitri::fs::canonicalize(t.b, other).unwrap()
}

/// The hub says that an agent of the project at FOLDER needs the user, and the panel says so.
fn one_needs_you_in(t: &mut Bench, rows: &[Value], folder: &std::path::Path) {
    let other = json!({"project": "2", "folder": folder, "needs_you": 1});
    t.answers(rows, std::slice::from_ref(&other));
    t.event(&["a"]);
    let name = folder.file_name().unwrap().to_string_lossy();
    t.says(&format!("{name}: 1 needs you"));
}

fn titled(name: &str) -> bool {
    common::titles()
        .iter()
        .any(|(_, title)| title.contains(name))
}

tests! {

// Proves: the question before an end names the agent for which it was asked, and ends that one, also when another agent
// is selected while it is open.
fn the_end_question_keeps_the_name_of_its_agent(b) {
    let codex = agent("c", "Codex", &json!({"working": false, "since": 20.0}));
    // Claude is the only agent at first, so it is the selected one
    let mut t = Bench::start(b, WIDE, &[claude()]);
    t.stub.answer("agents/get", busy());
    t.until("the agent", |app| says(app, 1, "Claude"));
    t.becomes(&[claude(), codex]);
    t.says("Codex");
    t.press(1, "agent.end");
    t.says("Stop it and end");
    assert!(says(&t.app, 1, "End the chat of Claude?"));
    t.becomes(&[claude(), asks("c", "Codex", &[1])]);
    t.until("Codex needs you", |app| words(app, 1).iter().any(|w| w.contains("needs you")));
    t.press(1, "agent.next-needs-you");
    t.turn();
    assert!(says(&t.app, 1, "End the chat of Claude?"), "{:?}", words(&t.app, 1));
    t.click(1, "Stop it and end");
    assert_eq!(t.asked("agents/kill")["params"], json!({"id": "a"}));
    t
}

// Proves: the question before a raise names no agent, so it goes when another agent is selected.
fn the_budget_question_goes_when_another_agent_is_selected(b) {
    let mut t = Bench::start(b, WIDE, &[out_of_budget("a", "Claude")]);
    t.says("Raise the budget\u{2026}");
    t.press(1, "agent.raise-budget");
    t.turn();
    assert!(says(&t.app, 1, "Raise the budget?"));
    assert!(says(&t.app, 1, "Do not raise it"));
    t.becomes(&[out_of_budget("a", "Claude"), asks("c", "Codex", &[1])]);
    t.says("Codex");
    t.press(1, "agent.next-needs-you");
    t.turn();
    assert!(!says(&t.app, 1, "Raise the budget?"), "{:?}", words(&t.app, 1));
    assert_eq!(t.sent("budget/raise"), 0);
    t
}

// Proves: an end that cannot ask, because the user selected another agent before the hub said what runs, says that the
// chat did not end, and its button shows that agent.
fn an_end_that_could_not_ask_says_so(b) {
    let mut t = Bench::start(b, WIDE, &[claude()]);
    t.until("the agent", |app| says(app, 1, "Claude"));
    t.stub.hold("agents/get");
    t.press(1, "agent.end");
    let sent = t.asked("agents/get");
    t.becomes(&[claude(), asks("c", "Codex", &[1])]);
    t.says("Codex");
    t.press(1, "agent.next-needs-you");
    t.turn();
    t.stub.push(&json!({"id": sent["id"], "result": busy()}));
    let said = "The chat of Claude did not end: something still runs in it.";
    t.until("the notice", |app| notices(app).iter().any(|w| w == said));
    assert!(!says(&t.app, 1, "Stop it and end"));
    let boxes = t.app.notice_boxes(1);
    let show = boxes.iter().find(|x| x.text == "Show");
    let show = show.unwrap_or_else(|| panic!("no button: {:?}", notices(&mut t.app))).rect;
    common::click(&mut t.app, b, 1, (show.x.0 + show.w.0 / 2.0, show.y.0 + show.h.0 / 2.0));
    t.turn();
    t.press(1, "agent.take-over");
    assert_eq!(t.asked("agents/wheel/take")["params"]["id"], "a");
    assert_eq!(t.stub.waiting("agents/kill"), 0);
    t
}

// Proves: a question that comes with an answer of the hub takes no keys from a file.
fn a_late_end_question_takes_no_keys_from_a_file(b) {
    let mut t = Bench::start(b, WIDE, &[claude()]);
    t.until("the agent", |app| says(app, 1, "Claude"));
    t.stub.hold("agents/get");
    t.press(1, "agent.end");
    let sent = t.asked("agents/get");
    go_to_a_file(&mut t);
    t.stub.push(&json!({"id": sent["id"], "result": busy()}));
    t.says("Stop it and end");
    t.turn();
    assert!(!t.app.agents_have_keys(1), "the question took the keys");
    t
}

// Proves: "Show" for an agent of another project gives its question the keys when the user waited for it.
fn show_gives_the_question_of_the_other_project_the_keys(b) {
    let mut t = Bench::start(b, WIDE, &[claude()]);
    let other = other_project(&t, "borealis");
    one_needs_you_in(&mut t, &[claude()], &other);
    t.answers(&[asks("c", "Codex", &[1])], &[]);
    t.press(1, "agent.show-project");
    t.says("Codex wants to run a command");
    t.turn();
    assert!(t.app.agents_ask_has_keys(1), "{:?}", words(&t.app, 1));
    assert!(titled("borealis"), "the other project did not open");
    t
}

// Proves: the user went to a file while the agents of the other project were read: their keys stay there.
fn show_takes_no_keys_from_a_file_that_the_user_went_to(b) {
    let mut t = Bench::start(b, WIDE, &[claude()]);
    let other = other_project(&t, "borealis");
    one_needs_you_in(&mut t, &[claude()], &other);
    while t.stub.waiting("agents/rows") > 0 {
        t.asked("agents/rows");
    }
    t.stub.hold("agents/rows");
    t.press(1, "agent.show-project");
    let sent = t.asked_later("agents/rows");
    t.turn();
    go_to_a_file(&mut t);
    t.stub.push(&json!({"id": sent["id"], "result": {"instance": "i1", "version": 9, "project": "2",
        "rows": [asks("c", "Codex", &[1])], "others": []}}));
    t.says("Codex wants to run a command");
    t.turn();
    assert!(!t.app.agents_have_keys(1), "the question took the keys");
    t.key(named(Named::Escape));
    assert_eq!(t.stub.waiting("agents/permission"), 0);
    t
}

// Proves: after "Show" and a cancel of the open, a later change of an agent does not open the project.
fn a_cancelled_open_for_an_agent_stays_cancelled(b) {
    let mut t = Bench::start(b, WIDE, &[claude()]);
    let other = other_project(&t, "borealis");
    one_needs_you_in(&mut t, &[claude()], &other);
    t.app.press(1, "agent.show-project", None);
    t.app.press(1, "open.cancel", None);
    t.turn();
    let both = [claude(), agent("c", "Codex", &json!({"working": false, "since": 20.0}))];
    let more = json!({"project": "2", "folder": other, "needs_you": 2});
    t.answers(&both, std::slice::from_ref(&more));
    t.event(&["c"]);
    t.says("borealis: 2 need you");
    common::settle(&mut t.app, b);
    t.turn();
    assert!(!titled("borealis"), "the cancelled project opened");
    t
}

// Proves: after "Show" for a project that does not open, a later change of an agent does not try it again.
fn a_failed_open_for_an_agent_is_not_tried_again(b) {
    let mut t = Bench::start(b, WIDE, &[claude()]);
    // a folder under a file does not open
    let plain = t.dir.path().join("plain");
    eitri::fs::write(b, &plain, "x").unwrap();
    one_needs_you_in(&mut t, &[claude()], &plain.join("corona"));
    t.press(1, "agent.show-project");
    common::settle(&mut t.app, b);
    t.turn();
    assert!(!notices(&mut t.app).is_empty(), "the failure said nothing");
    eitri::fs::remove_file(b, &plain).unwrap();
    let other = other_project(&t, "plain/corona");
    let both = [claude(), agent("c", "Codex", &json!({"working": false, "since": 20.0}))];
    let more = json!({"project": "2", "folder": other, "needs_you": 2});
    t.answers(&both, std::slice::from_ref(&more));
    t.event(&["c"]);
    t.says("corona: 2 need you");
    common::settle(&mut t.app, b);
    t.turn();
    assert!(!titled("corona"), "the failed open started again");
    t
}

}
