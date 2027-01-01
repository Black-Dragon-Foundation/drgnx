//! "New agent" and "Earlier conversations" in the Agents panel on the real hub link (`drgnx::agents`), and the pages of the
//! guide that they open. test-pattern: real socket (the stub hub of `erindi::stub`); what the hub answers is fixed by the
//! test, and no agent runs.

use drgnx::frame::App;
use lykill::{KeyCode, KeyEvent, Named};
use serde_json::{Value, json};

use crate::agents::{Bench, WIDE, agent, named, notices, place, says, talk, words};
use crate::common;
use crate::kept::hold_saves;

/// What the hub says of the agents that can start: Claude and Codex, and whether they are INSTALLED.
fn profiles(root: &str, installed: bool) -> Value {
    json!({"profiles": [
        {"name": "claude", "word": "Claude", "sign": "C", "provider": "claude", "default": true, "installed": installed},
        {"name": "codex", "word": "Codex", "sign": "X", "provider": "codex", "default": false, "installed": true},
    ], "folders": [{"path": root, "branch": "main", "last": true}, {"path": "/srv/trees/retry", "last": false}]})
}

fn root(t: &Bench) -> String {
    let root = eitri::fs::canonicalize(t.b, t.dir.path().join("proj")).unwrap();
    root.to_string_lossy().into_owned()
}

/// The text in the form of the project.
fn first(t: &Bench) -> String {
    let key = format!("new/{}", root(t));
    t.app.agents_draft(&key).unwrap_or_default()
}

/// "New agent" is open in window OS and its field is there.
fn form(t: &mut Bench, os: u64) {
    t.press(os, "agent.new");
    let key = format!("new/{}", root(t));
    t.until("the field", |app| app.agents_draft(&key).is_some());
    t.until("the agents that can start", |app| {
        words(app, os).iter().any(|w| w == "Claude")
    });
    t.turn();
}

fn typed(t: &mut Bench, os: u64, text: &str) {
    let b = t.b;
    common::type_keys(&mut t.app, b, os, text);
}

/// The conversation of the agent "a", which is selected, has the panel of window 1, with the keys in its field. A click
/// on its row only selects it.
fn conversation(t: &mut Bench) {
    t.press(1, "agent.focus");
    t.press(1, "agent.open");
    t.until("its conversation", |app| app.agents_reads(1));
    t.until("its field", |app| app.agents_draft("a").is_some());
    t.turn();
}

fn go() -> KeyEvent {
    KeyEvent {
        ctrl: true,
        ..named(Named::Enter)
    }
}

/// How many requests of METHOD the hub got: a question that is sent now arrives after them. The first of the two can be one
/// that was on its way before.
fn got(t: &mut Bench, method: &str) -> usize {
    while t.stub.waiting("agents/profiles") > 0 {
        t.asked("agents/profiles");
    }
    for _ in 0..2 {
        t.press(1, "agent.read-agents");
        t.asked_later("agents/profiles");
    }
    t.stub.waiting(method)
}

/// A conversation that drgnx saved, of so many hours ago.
fn saved(session: &str, title: &str, hours: u32) -> Value {
    let now = stund::wall().duration_since(std::time::UNIX_EPOCH).unwrap();
    let at = now.as_secs_f64() - f64::from(hours) * 3_600.0;
    json!({"session": session, "title": title, "name": "Claude", "sign": "C", "number": 1, "project": "7",
        "folder": "/srv/aurora", "at": at, "lives": false})
}

fn cli(id: &str, title: &str) -> Value {
    json!({"snippet": "", "session": {"program": {"word": "codex", "name": "Codex", "sign": "X"}, "id": id, "title": title, "cwd": "/srv/other",
        "updated": "2026-01-02T10:00:00Z", "turns": 3}})
}

/// The page of earlier conversations is open in window 1 over what drgnx saved (OURS) and what Codex did (THEIRS).
fn shelf(t: &mut Bench, ours: &[Value], theirs: &[Value]) {
    t.stub.answer(
        "agents/conversation/list",
        json!({"conversations": ours, "count": ours.len()}),
    );
    t.stub
        .answer("agents/history/search", json!({"hits": theirs}));
    t.press(1, "agent.earlier");
    let first = ours
        .first()
        .and_then(|o| o["title"].as_str().map(str::to_owned));
    let first = first.expect("a conversation");
    t.says(&first);
}

/// The last row of a menu.
const ALL: &str = "All commands\u{2026}";

/// Whether window 1 says WANT, or the text of its tab does.
fn window_says(app: &mut App, want: &str) -> bool {
    app.window_text(1).contains(want) || format!("{:?}", app.window_rows(1)).contains(want)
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

// Proves: an agent whose program is not here says so, and neither the button nor the key asks the hub for a start; the link
// opens the guide's page at the part about it, which nobody can change.
fn an_agent_that_is_not_installed_turns_start_off_with_a_reason(b) {
    let mut t = Bench::start(b, WIDE, &[]);
    let here = root(&t);
    t.stub.answer("agents/profiles", profiles(&here, false));
    t.says("No agent is running");
    form(&mut t, 1);
    t.says("Claude is not on this machine.");
    typed(&mut t, 1, "repair it");
    t.key(go());
    let at = place(&t.app, 1, "Start");
    common::click(&mut t.app, b, 1, at);
    assert_eq!(got(&mut t, "agents/start"), 0);
    assert_eq!(first(&t), "repair it");
    t.click(1, "How to install it");
    t.until("the page", |app| window_says(app, "Guide: Claude Code (read only)"));
    assert!(window_says(&mut t.app, "drgnx does not install Claude Code"));
    typed(&mut t, 1, "x");
    assert!(notices(&mut t.app).iter().any(|n| n == "This page is read only"));
    // another agent, which is here
    t.press(1, "agent.new");
    t.turn();
    t.press(1, "agent.pick-agent");
    t.turn();
    t.key(named(Named::Down));
    t.key(named(Named::Enter));
    t.turn();
    assert!(!says(&t.app, 1, "Claude is not on this machine."));
    t.stub.hold("agents/start");
    t.key(go());
    assert_eq!(t.asked("agents/start")["params"]["profile"], "codex");
    t
}

// Proves: when the agent does not start, the message stays and the panel shows the agent's own words, with the link to the
// page about the sign-in when they are about it.
fn a_start_that_fails_keeps_your_message_and_shows_the_words_of_the_agent(b) {
    let mut t = Bench::start(b, WIDE, &[]);
    let here = root(&t);
    t.stub.answer("agents/profiles", profiles(&here, true));
    t.stub.hold("agents/start");
    t.says("No agent is running");
    form(&mut t, 1);
    typed(&mut t, 1, "one");
    t.key(named(Named::Enter));
    typed(&mut t, 1, "two");
    // with no Ctrl it is a new line
    assert_eq!(got(&mut t, "agents/start"), 0);
    t.key(go());
    let sent = t.asked("agents/start");
    assert_eq!(sent["params"]["profile"], "claude");
    assert_eq!(sent["params"]["cwd"], here.as_str());
    assert_eq!(sent["params"]["message"], "one\ntwo");
    t.turn();
    assert!(says(&t.app, 1, "Starting\u{2026}"));
    t.stub.push(&json!({"id": sent["id"], "error": {"code": "internal", "message": "Login expired."}}));
    t.says("Claude did not start. It says: \u{201c}Login expired\u{201d}.");
    assert_eq!(first(&t), "one\ntwo");
    assert!(says(&t.app, 1, "Start again"));
    t.click(1, "How to sign in");
    t.until("the page", |app| window_says(app, "drgnx does not sign Claude Code in"));
    // the text is there again after the page
    t.press(1, "agent.new");
    t.turn();
    assert_eq!(first(&t), "one\ntwo");
    t
}

// Proves: a click and Enter on the row of an agent of another program open its page with what the hub knows; Back and
// Escape return to the list; its button opens the form of a new agent.
fn an_agent_of_another_program_opens_a_short_page(b) {
    let mut t = Bench::start(b, WIDE, &[]);
    let here = root(&t);
    t.stub.answer("agents/profiles", profiles(&here, true));
    let more = json!({"life": {"state": "outside", "at": "terminal", "now": "unknown"}, "working": false, "folder": here});
    t.becomes(&[agent("ext:1", "Claude", &more)]);
    t.says("In a terminal");
    t.click(1, "Claude");
    t.says("Connected since");
    assert!(says(&t.app, 1, &here));
    t.press(1, "agent.back");
    t.turn();
    assert!(!says(&t.app, 1, "Connected since"));
    t.key(named(Named::Enter));
    t.says("Connected since");
    t.key(named(Named::Escape));
    t.turn();
    assert!(!says(&t.app, 1, "Connected since"));
    t.key(named(Named::Enter));
    t.says("Connected since");
    t.press(1, "agent.new-here");
    t.says("What must it do?");
    t
}

// Proves: "New agent in this folder" for a folder that is not of the project says so and starts nothing until the user
// chooses a folder.
fn a_folder_that_is_not_of_the_project_is_not_replaced_without_a_word(b) {
    let mut t = Bench::start(b, WIDE, &[]);
    let here = root(&t);
    t.stub.answer("agents/profiles", profiles(&here, true));
    let more = json!({"life": {"state": "outside", "at": "terminal", "now": "unknown"}, "working": false, "folder": "/srv/elsewhere"});
    t.becomes(&[agent("ext:1", "Claude", &more)]);
    t.says("In a terminal");
    t.click(1, "Claude");
    t.says("Connected since");
    t.press(1, "agent.new-here");
    t.says("/srv/elsewhere is not a folder of this project. Choose a folder.");
    typed(&mut t, 1, "repair it");
    t.key(go());
    t.turn();
    assert_eq!(got(&mut t, "agents/start"), 0);
    t
}

// Proves: while the hub reads the login shell, an agent that is not found does not yet say that it is not on the machine.
fn an_agent_is_not_called_missing_while_the_login_shell_is_read(b) {
    let mut t = Bench::start(b, WIDE, &[]);
    let here = root(&t);
    let mut answer = profiles(&here, false);
    answer["reading"] = json!(true);
    t.stub.answer("agents/profiles", answer);
    t.says("No agent is running");
    form(&mut t, 1);
    t.says("drgnx still reads your login shell, to find Claude.");
    assert!(!says(&t.app, 1, "Claude is not on this machine."));
    t
}

// Proves: an agent that is here, but not the program that drgnx talks to it with, is not called missing.
fn an_agent_that_is_here_without_its_bridge_says_which_program_is_missing(b) {
    let mut t = Bench::start(b, WIDE, &[]);
    let here = root(&t);
    let mut answer = profiles(&here, false);
    answer["profiles"][0]["bridged"] = json!(true);
    answer["profiles"][0]["program"] = json!("claude-agent-acp");
    t.stub.answer("agents/profiles", answer);
    t.says("No agent is running");
    form(&mut t, 1);
    t.says("Claude is on this machine. drgnx needs the program claude-agent-acp to talk to it, and it is not on your PATH.");
    let shown = words(&t.app, 1);
    assert!(shown.iter().any(|w| w == "default \u{b7} needs claude-agent-acp"), "{shown:?}");
    assert!(!shown.iter().any(|w| w.contains("is not on this machine")), "{shown:?}");
    t.click(1, "How to install it");
    t.until("the page", |app| window_says(app, "drgnx does not install Claude Code"));
    t
}

// Proves: an agent that cannot sign in says why before Start, neither the button nor the key asks the hub for a start,
// and the link opens the guide's page.
fn an_agent_that_cannot_sign_in_says_why_before_start(b) {
    let mut t = Bench::start(b, WIDE, &[]);
    let here = root(&t);
    let mut answer = profiles(&here, true);
    answer["profiles"][0]["no_sign_in"] = json!("Your keyring is locked. Unlock it, then start Antigravity again.");
    t.stub.answer("agents/profiles", answer);
    t.says("No agent is running");
    form(&mut t, 1);
    t.says("Claude cannot sign in: Your keyring is locked. Unlock it, then start Antigravity again. Choose another agent, or read what Claude needs.");
    let shown = words(&t.app, 1);
    assert!(shown.iter().any(|w| w == "default \u{b7} cannot sign in"), "{shown:?}");
    typed(&mut t, 1, "repair it");
    t.key(go());
    t.turn();
    assert_eq!(got(&mut t, "agents/start"), 0);
    t.click(1, "What you can do");
    t.until("the guide's page", |app| window_says(app, "Guide: Claude Code"));
    t
}

// Proves: two presses, two windows and a connection that ends make one start with one number; at its end the text is gone
// from the field and the conversation of the new agent has the keys.
fn a_repeated_start_makes_one_agent(b) {
    let mut t = Bench::start(b, WIDE, &[]);
    let here = root(&t);
    t.stub.answer("agents/profiles", profiles(&here, true));
    t.stub.hold("agents/start");
    t.says("No agent is running");
    t.second_window();
    form(&mut t, 1);
    form(&mut t, 2);
    typed(&mut t, 1, "repair it");
    t.key(go());
    t.key(go());
    t.press(2, "agent.start");
    let first_one = t.asked("agents/start");
    assert_eq!(got(&mut t, "agents/start"), 0);
    t.stub.drop_connection();
    let again = t.asked_later("agents/start");
    assert_eq!(again["params"], first_one["params"]);
    assert!(first_one["params"]["request"].as_str().is_some_and(|r| r.len() == 32));
    t.stub.push(&json!({"id": again["id"], "result": {"id": "s1", "name": "Claude"}}));
    t.until("an empty field", |app| {
        app.agents_draft(&format!("new/{here}")).unwrap_or_default().is_empty()
    });
    t.becomes(&[agent("s1", "Claude", &json!({}))]);
    t.until("its conversation", |app| app.agents_reads(1));
    t.until("its field", |app| app.agents_draft("s1").is_some());
    t.turn();
    typed(&mut t, 1, "and test it");
    assert_eq!(t.app.agents_draft("s1").as_deref(), Some("and test it"));
    // the other window stays where its user is
    assert!(!t.app.agents_reads(2));
    t
}

// Proves: two windows on two projects: a window that goes to another project shows the agents of that one; the start
// form of the other window, what is written in it and its agents stay.
fn a_window_that_goes_to_another_project_leaves_the_start_form_of_the_other(b) {
    let mut t = Bench::start(b, WIDE, &[agent("a", "Claude", &json!({}))]);
    let here = root(&t);
    t.stub.answer("agents/profiles", profiles(&here, true));
    t.says("1 running");
    t.second_window();
    form(&mut t, 1);
    typed(&mut t, 1, "repair it");
    t.answers(&[agent("b", "Codex", &json!({}))], &[]);
    t.goes_to(2, "other");
    t.until("its agents", |app| says(app, 2, "Codex"));
    assert!(!says(&t.app, 2, "Claude"));
    assert!(!says(&t.app, 1, "Codex"));
    assert_eq!(first(&t), "repair it");
    t
}

// Proves: two windows on one project: one goes to another project, and the conversation that the other has open stays
// open, with its unsent message.
fn a_window_that_leaves_a_shared_project_leaves_the_conversation_of_the_other(b) {
    let mut t = Bench::start(b, WIDE, &[agent("a", "Claude", &json!({}))]);
    t.says("1 running");
    t.second_window();
    conversation(&mut t);
    typed(&mut t, 1, "and test it");
    assert_eq!(t.app.agents_draft("a").as_deref(), Some("and test it"));
    t.answers(&[], &[]);
    t.goes_to(2, "other");
    t.turn();
    assert!(t.app.agents_reads(1));
    assert_eq!(t.app.agents_draft("a").as_deref(), Some("and test it"));
    assert!(says(&t.app, 1, "Claude"));
    t
}

// Proves: a message that was not sent stays when the only window goes to another project: it is in the field again when
// the window comes back.
fn an_unsent_message_is_there_when_the_window_comes_back_to_its_project(b) {
    let mut t = Bench::start(b, WIDE, &[agent("a", "Claude", &json!({}))]);
    // as the editor does at its start: a message has its journal
    t.app.keep_unsaved(b).unwrap();
    t.says("1 running");
    conversation(&mut t);
    typed(&mut t, 1, "and test it");
    assert_eq!(t.app.agents_draft("a").as_deref(), Some("and test it"));
    t.goes_to(1, "other");
    assert_eq!(t.app.agents_draft("a"), None);
    t.goes_to(1, "proj");
    t.says("1 running");
    conversation(&mut t);
    t.until("its text", |app| app.agents_draft("a").as_deref() == Some("and test it"));
    // the text was read before the field was made: what is typed goes after it
    t.turn();
    typed(&mut t, 1, " now");
    assert_eq!(t.app.agents_draft("a").as_deref(), Some("and test it now"));
    t
}

// Proves: the keys that a user presses before the text of a field is read are all in it, in their order, and none of them
// is in the file.
fn keys_before_the_draft_is_read_are_not_lost(b) {
    let mut t = Bench::start(b, WIDE, &[agent("a", "Claude", &json!({}))]);
    // as the editor does at its start: the text is read from its journal, and is there before its field is made
    t.app.keep_unsaved(b).unwrap();
    // the read of the draft's journal waits behind this, until the keys are queued
    let read = hold_saves(&mut t.app);
    t.says("1 running");
    t.app.press(1, "agent.focus", None);
    t.app.press(1, "agent.open", None);
    for c in ['a', 'x'] {
        t.app.queue_key(1, KeyEvent::ch(c));
    }
    t.app.queue_key(1, named(Named::Backspace));
    t.app.queue_key(1, KeyEvent::ch('b'));
    assert_eq!(t.app.agents_draft("a"), None, "its text is not read yet");
    read.wait();
    t.turn();
    t.until("the field", |app| app.agents_draft("a").is_some_and(|d| !d.is_empty()));
    t.turn();
    typed(&mut t, 1, "cd");
    assert_eq!(t.app.agents_draft("a").as_deref(), Some("abcd"));
    t
}

// Proves: a send that comes before the text of the field is read sends all that was typed before it, once, and what comes
// after it is the next message.
fn a_send_before_the_draft_is_read_sends_all_that_was_typed(b) {
    let mut t = Bench::start(b, WIDE, &[agent("a", "Claude", &json!({}))]);
    t.stub.hold("agents/send");
    // the read of the draft's journal waits behind this, until the keys are queued
    let read = hold_saves(&mut t.app);
    t.says("1 running");
    t.app.press(1, "agent.focus", None);
    t.app.press(1, "agent.open", None);
    for key in [KeyEvent::ch('g'), KeyEvent::ch('o'), named(Named::Enter), KeyEvent::ch('x')] {
        t.app.queue_key(1, key);
    }
    assert_eq!(t.app.agents_draft("a"), None, "its text is not read yet");
    read.wait();
    assert_eq!(t.asked_later("agents/send")["params"]["text"], "go");
    t.until("the next message", |app| app.agents_draft("a").is_some_and(|d| d.ends_with('x')));
    assert_eq!(t.stub.waiting("agents/send"), 0);
    t
}

// Proves: the conversations of drgnx and of Codex are one list; Enter reads one, the head says whose it is and when, and
// "Go on" starts its agent again, whose conversation then has the keys.
fn an_earlier_conversation_is_read_and_goes_on(b) {
    let mut t = Bench::start(b, WIDE, &[]);
    t.says("No agent is running");
    shelf(&mut t, &[saved("s1", "the lease page", 2)], &[cli("c9", "which port")]);
    t.says("which port");
    assert_eq!(t.asked("agents/history/search")["params"]["query"], "");
    let said = json!({"id": 1, "kind": "text", "text": "Two files read it."});
    t.stub.answer("agents/talk/open", talk(&[said], false, false));
    t.turn();
    t.key(named(Named::Enter));
    t.says("Two files read it.");
    t.says("This conversation has ended.");
    // back is the list that it came from
    t.key(named(Named::Escape));
    t.says("the lease page");
    t.click(1, "which port");
    let bound = t.asked_later("agents/talk/open");
    let read = if bound["params"]["session"] == "s1" { t.asked_later("agents/talk/open") } else { bound };
    assert_eq!(read["params"]["session"], "codex:c9");
    t.press(1, "agent.back");
    t.turn();
    t.click(1, "the lease page");
    t.says("Two files read it.");
    t.stub.answer("agents/resume", json!(true));
    t.click(1, "Go on");
    assert_eq!(t.asked("agents/resume")["params"], json!({"id": "s1"}));
    t.becomes(&[agent("s1", "Claude", &json!({}))]);
    t.until("its field", |app| app.agents_draft("s1").is_some());
    t.turn();
    typed(&mut t, 1, "more");
    assert_eq!(t.app.agents_draft("s1").as_deref(), Some("more"));
    t
}

// Proves: a conversation of another project goes on there, and the user hears where; this window opens nothing.
fn a_conversation_of_another_project_says_where_it_goes_on(b) {
    let mut t = Bench::start(b, WIDE, &[]);
    t.says("No agent is running");
    let mut other = saved("s1", "the lease page", 2);
    other["project"] = json!("8");
    shelf(&mut t, &[other], &[]);
    t.stub.answer("agents/resume", json!(true));
    t.turn();
    t.press(1, "agent.go-on");
    assert_eq!(t.asked("agents/resume")["params"], json!({"id": "s1"}));
    t.until("the notice", |app| {
        notices(app).iter().any(|n| n == "The conversation goes on in another project")
    });
    assert!(!t.app.agents_reads(1));
    t
}

// Proves: a delete asks first, and the safe button has the keys; the question about all says the number, and the hub gets
// the number that it said. When another number is so now, nothing is deleted and the user is asked again.
fn delete_asks_and_says_the_number(b) {
    let mut t = Bench::start(b, WIDE, &[]);
    t.says("No agent is running");
    let all = [saved("s1", "the lease page", 2), saved("s2", "the store", 3)];
    shelf(&mut t, &all, &[]);
    t.stub.hold("agents/conversation/delete");
    let list = "agents/conversation/list";
    let none = |t: &mut Bench| {
        while t.stub.waiting(list) > 0 {
            t.asked(list);
        }
        for _ in 0..2 {
            t.press(1, "agent.read-earlier");
            t.asked_later(list);
        }
        assert_eq!(t.stub.waiting("agents/conversation/delete"), 0);
    };
    t.turn();
    t.press(1, "agent.delete-conversation");
    t.turn();
    assert!(says(&t.app, 1, "Delete this conversation?"));
    t.key(named(Named::Enter));
    t.turn();
    assert!(!says(&t.app, 1, "Delete this conversation?"), "the safe button had the keys");
    none(&mut t);
    t.press(1, "agent.delete-conversation");
    t.turn();
    t.click(1, "Delete");
    let one = t.asked("agents/conversation/delete");
    assert_eq!(one["params"], json!({"sessions": ["s1"], "count": 1}));
    t.stub.push(&json!({"id": one["id"], "result": {"deleted": 1}}));
    t.press(1, "agent.delete-all-conversations");
    t.says("Delete all 2");
    t.turn();
    t.click(1, "Delete all 2");
    let sent = t.asked("agents/conversation/delete");
    assert_eq!(sent["params"], json!({"all": true, "count": 2}));
    t.stub.push(&json!({"id": sent["id"], "error": {"code": "conflict", "message": "The number changed.",
        "data": {"kind": "count-changed", "count": 3}}}));
    t.says("Delete all 3");
    none(&mut t);
    t
}

// Proves: the menu of an earlier conversation is about the one that was clicked, and not the selected one; only what drgnx
// saved can be deleted; the release of the button never runs the red row, and under a question there is no menu.
fn the_menu_of_an_earlier_conversation_is_about_the_clicked_one(b) {
    let mut t = Bench::start(b, WIDE, &[]);
    t.says("No agent is running");
    let all = [saved("s1", "the lease page", 2), saved("s2", "the store", 3)];
    shelf(&mut t, &all, &[cli("c9", "which port")]);
    t.says("which port");
    t.turn();
    t.secondary("which port");
    assert_eq!(t.menu(), ["Open", "Go on", ALL]);
    t.key(named(Named::Escape));
    t.drag_to_row("the lease page", "Delete\u{2026}");
    assert_eq!(t.menu(), ["Open", "Go on", "Delete\u{2026}", ALL]);
    assert!(!says(&t.app, 1, "Delete this conversation?"), "the release ran the red row");
    t.key(named(Named::Escape));
    // the first one is selected again, and the menu is of the second one
    t.secondary("the store");
    t.choose("Delete\u{2026}");
    t.turn();
    assert!(says(&t.app, 1, "Delete this conversation?"));
    t.secondary("the lease page");
    assert_eq!(t.menu(), Vec::<String>::new());
    t.stub.hold("agents/conversation/delete");
    t.click(1, "Delete");
    let sent = t.asked("agents/conversation/delete");
    assert_eq!(sent["params"], json!({"sessions": ["s2"], "count": 1}));
    t
}

// Proves: the keys open the menu of the selected earlier conversation and of the one that is read, and the button at the
// top opens the menu of all of them.
fn the_keys_open_the_menu_of_an_earlier_conversation(b) {
    let mut t = Bench::start(b, WIDE, &[]);
    t.says("No agent is running");
    shelf(&mut t, &[saved("s1", "the lease page", 2)], &[]);
    t.turn();
    // the search has the keys, and the arrows and the menu are for the list
    for key in [named(Named::Menu), KeyEvent { shift: true, ..named(Named::F(10)) }] {
        t.key(key);
        t.turn();
        assert_eq!(t.menu(), ["Open", "Go on", "Delete\u{2026}", ALL]);
        t.key(named(Named::Escape));
        t.turn();
    }
    t.more("agents-earlier-more:1");
    assert_eq!(t.menu(), ["Delete all\u{2026}", ALL]);
    t.key(named(Named::Escape));
    t.click(1, "the lease page");
    t.says("This conversation has ended.");
    t.turn();
    t.key(named(Named::Menu));
    t.turn();
    assert_eq!(t.menu(), ["Go on", "Delete\u{2026}", ALL]);
    t.stub.answer("agents/resume", json!(true));
    t.choose("Go on");
    assert_eq!(t.asked("agents/resume")["params"], json!({"id": "s1"}));
    t
}

// Proves: the choices of a field of the form are a menu under it, as wide as the field; the one that is clicked is in the
// field then, and the message has the keys.
fn the_choices_of_new_agent_are_a_menu_under_the_field(b) {
    let mut t = Bench::start(b, WIDE, &[]);
    let here = root(&t);
    t.stub.answer("agents/profiles", profiles(&here, true));
    t.says("No agent is running");
    form(&mut t, 1);
    t.click(1, "Claude");
    t.turn();
    assert_eq!(t.menu(), ["Claude", "Codex"]);
    let under = t.app.menu_place(1).expect("the menu");
    let field = place(&t.app, 1, "Claude");
    assert!(under.y.0 > field.1 && under.w.0 > 300.0, "{under:?} under {field:?}");
    t.choose("Codex");
    t.turn();
    assert!(says(&t.app, 1, "Codex") && !says(&t.app, 1, "Claude"));
    t.press(1, "agent.pick-folder");
    t.turn();
    t.choose("trees/retry");
    t.turn();
    assert!(says(&t.app, 1, "trees/retry"));
    typed(&mut t, 1, "go");
    assert_eq!(first(&t), "go");
    t
}

// Proves: an agent that may do all in the window reads nothing of the earlier conversations, and cannot run what opens or
// deletes one.
fn an_agent_cannot_open_or_delete_an_earlier_conversation(b) {
    let mut t = Bench::start(b, WIDE, &[]);
    t.says("No agent is running");
    shelf(&mut t, &[saved("s1", "the lease page", 2)], &[]);
    let grants = mynd::Grants::of(&["*"]);
    let (panes, _) = t.app.agent_ui("x", &grants, "ui.panes", json!({})).unwrap();
    for pane in panes["panes"].as_array().unwrap() {
        let args = json!({"pane": pane["pane"]});
        let (read, _) = t.app.agent_ui("x", &grants, "ui.read", args).unwrap();
        assert!(!read.to_string().contains("the lease page"), "{read}");
    }
    let commands = ["agent.earlier", "agent.open-earlier", "agent.go-on", "agent.delete-conversation",
        "agent.delete-yes", "agent.delete-all",
        "agent.go-on-yes"];
    for id in 0..200 {
        for command in commands {
            let args = json!({"command": command, "type": "KeptLine", "id": id});
            assert!(t.app.agent_ui("x", &grants, "ui.run", args).is_err(), "{command} on {id}");
        }
    }
    t.turn();
    assert!(!t.app.agents_reads(1));
    assert!(!says(&t.app, 1, "Delete this conversation?"));
    t
}

// Proves: the head of the list has the way to a new agent and to the earlier conversations, and Esc goes back from both.
fn the_head_of_the_list_leads_to_both_and_esc_goes_back(b) {
    let mut t = Bench::start(b, WIDE, &[agent("a", "Claude", &json!({}))]);
    let here = root(&t);
    t.stub.answer("agents/profiles", profiles(&here, true));
    t.stub.answer("agents/conversation/list", json!({"conversations": [], "count": 0}));
    t.stub.answer("agents/history/search", json!({"hits": []}));
    t.says("1 running");
    t.key(KeyEvent { ctrl: true, shift: true, ..KeyEvent::ch('a') });
    t.says("What must it do?");
    t.turn();
    t.key(named(Named::Escape));
    t.says("1 running");
    t.more("agents-more:1");
    assert_eq!(t.menu(), ["Earlier conversations", ALL]);
    t.key(named(Named::Enter));
    t.says("No earlier conversation");
    typed(&mut t, 1, "port");
    t.says("No match");
    t.key(named(Named::Escape));
    t.says("1 running");
    // the list has the keys again
    t.turn();
    t.key(named(Named::Enter));
    t.until("the conversation", |app| app.agents_reads(1));
    t
}

// Proves: the title row counts the agents that run in the project.
fn the_title_row_says_how_many_agents_run(b) {
    let idle = agent("c", "Codex", &json!({"working": false}));
    // an agent that ended is not one that runs
    let ended = json!({"working": false, "life": {"state": "ended", "reason": {"why": "user-stop"}}});
    let rows = [agent("a", "Claude", &json!({})), agent("d", "Kimi", &json!({})), idle.clone(), agent("e", "Pi", &ended)];
    let mut t = Bench::start(b, WIDE, &rows);
    let chip = |app: &mut App, want: &str| {
        app.window_boxes(1).iter().any(|x| x.text == want && x.rect.y.0 < 38.0)
    };
    t.until("the number", |app| chip(app, "3 agents"));
    t.goes("d", &[agent("a", "Claude", &json!({})), idle.clone()]);
    t.until("the new number", |app| chip(app, "2 agents"));
    t.goes("c", &[agent("a", "Claude", &json!({}))]);
    t.until("one", |app| chip(app, "1 agent"));
    t
}

// Proves: the text of a conversation is selected over two blocks with the pointer, and Ctrl C copies it; Ctrl A takes all.
fn the_text_of_a_conversation_is_copied(b) {
    let mut t = Bench::start(b, WIDE, &[agent("a", "Claude", &json!({}))]);
    let said = |id: u64, text: &str| json!({"id": id, "kind": "text", "text": text});
    t.stub.answer("agents/talk/open", talk(&[said(1, "first words"), said(2, "second words")], false, false));
    t.says("1 running");
    t.press(1, "agent.focus");
    t.press(1, "agent.open");
    t.says("second words");
    t.turn();
    let edge = |t: &Bench, words: &str, end: bool| {
        let boxes = t.app.agents_boxes(1);
        let r = boxes.iter().find(|x| x.text == words).expect("the words").rect;
        (if end { r.x.0 + r.w.0 - 1.0 } else { r.x.0 + 1.0 }, r.y.0 + r.h.0 / 2.0)
    };
    let (from, to) = (edge(&t, "first words", false), edge(&t, "second words", true));
    common::drag(&mut t.app, b, 1, from, to);
    assert_eq!(t.app.agents_picked(1), "first words\nsecond words");
    let ctrl = |c: char| KeyEvent { ctrl: true, ..KeyEvent::plain(KeyCode::Char(c)) };
    t.key(ctrl('c'));
    let clip = common::clipboard().map(|(text, _)| text);
    assert_eq!(clip.as_deref(), Some("first words\nsecond words"));
    common::drag(&mut t.app, b, 1, from, (from.0 + 30.0, from.1));
    assert!(t.app.agents_picked(1).len() < "first words".len());
    t.key(ctrl('a'));
    assert_eq!(t.app.agents_picked(1), "first words\nsecond words");
    t
}

}
