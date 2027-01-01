//! What the list says of an agent, over each state that the hub's rows can have.
//!
//! test-pattern: table

use serde_json::{Value, json};

use super::*;

#[test]
fn the_first_agents_of_the_known_programs_have_five_colours() {
    let signs = ["C", "X", "A", "O", "K"];
    let colours: Vec<_> = signs.map(|s| crate::agents::identity(s, 1)).into();
    for (i, colour) in colours.iter().enumerate() {
        assert!(!colours[..i].contains(colour), "{}", signs[i]);
    }
    let second = crate::agents::identity("C", 2);
    assert_ne!(second, colours[0]);
    // the colours come again after six, and then the number tells the two apart
    let (seventh, first) = (("C", 7), ("C", 1));
    let look = |(s, n)| (crate::agents::identity(s, n), crate::agents::mark(s, n));
    assert_eq!(look(seventh).0, look(first).0);
    assert_eq!((look(seventh).1, look(first).1), ("C7".into(), "C".into()));
}

fn made(id: &str, more: Value) -> AgentRow {
    super::made(id, more).expect("a row of the hub")
}

fn state(more: Value) -> RowState {
    row_state(&made("s", more))
}

fn says(more: Value) -> String {
    sentence(&state(more), None)
}

fn ended_by(reason: Value) -> Value {
    json!({ "life": { "state": "ended", "reason": reason } })
}

fn holds(hold: Value) -> Value {
    json!({ "holds": [hold] })
}

fn request(id: u64, title: &str) -> Value {
    json!({
        "id": id,
        "title": title,
        "kind": "execute",
        "options": [
            { "id": "yes", "name": "Yes", "kind": "allow_once" },
            { "id": "no", "name": "No", "kind": "reject_once" },
        ],
    })
}

// Proves: each state and each reason of an end has its own words, its dot and its place; no two that the user must tell
// apart say the same.
#[test]
fn each_state_and_each_ended_reason_has_a_sentence() {
    let needs = json!({ "needs_you": true, "requests": [request(1, "run the migration?")] });
    let table: Vec<(Value, &str, Dot, Group)> = vec![
        (
            json!({ "life": { "state": "starting" } }),
            "Starting\u{2026}",
            Dot::Waits,
            Group::Running,
        ),
        (
            json!({ "life": { "state": "changes", "swap": "rewind" } }),
            "Goes back\u{2026}",
            Dot::Waits,
            Group::Running,
        ),
        (
            json!({ "life": { "state": "changes", "swap": "rotate" } }),
            "Starts a new conversation\u{2026}",
            Dot::Waits,
            Group::Running,
        ),
        (
            json!({ "life": { "state": "changes", "swap": "move" } }),
            "Moves to another agent\u{2026}",
            Dot::Waits,
            Group::Running,
        ),
        (
            json!({ "life": { "state": "starts-again", "attempt": 2, "of": 4 } }),
            "Starts again, try 2 of 4",
            Dot::Waits,
            Group::Running,
        ),
        (
            needs,
            "Asks: run the migration?",
            Dot::NeedsYou,
            Group::NeedYou,
        ),
        (
            json!({ "working": true, "doing": "Editing `src/a.rs`" }),
            "Editing src/a.rs",
            Dot::Runs,
            Group::Running,
        ),
        (
            json!({ "working": true }),
            "Working",
            Dot::Runs,
            Group::Running,
        ),
        (
            json!({ "working": true, "holds": [{ "hold": "stopped", "pausing": true }] }),
            "Working, stops after this step",
            Dot::Runs,
            Group::Running,
        ),
        (
            json!({ "waiting_on": "tests" }),
            "Waits for the job \u{201c}tests\u{201d}",
            Dot::Waits,
            Group::Waiting,
        ),
        (
            json!({ "waiting_on": "tests,build" }),
            "Waits for 2 jobs",
            Dot::Waits,
            Group::Waiting,
        ),
        (
            holds(json!({ "hold": "budget", "pausing": false, "limits": [] })),
            "Waits: the budget is used up",
            Dot::NeedsYou,
            Group::NeedYou,
        ),
        (
            holds(json!({ "hold": "took-over", "pausing": false })),
            "Waits: you took over",
            Dot::Off,
            Group::Waiting,
        ),
        (
            holds(json!({ "hold": "stopped", "pausing": false })),
            "Stopped by you",
            Dot::Off,
            Group::Stopped,
        ),
        (
            holds(json!({ "hold": "paused", "by": "manager", "pausing": false })),
            "Paused by its manager",
            Dot::Off,
            Group::Stopped,
        ),
        (
            holds(json!({ "hold": "paused", "by": "supervisor", "pausing": false })),
            "Paused by drgnx's supervisor",
            Dot::Off,
            Group::Stopped,
        ),
        (
            holds(json!({ "hold": "moves", "why": "move", "pausing": false })),
            "Waits: drgnx moves it",
            Dot::Waits,
            Group::Waiting,
        ),
        (
            holds(json!({ "hold": "moves", "why": "revert", "pausing": false })),
            "Waits: drgnx puts files back",
            Dot::Waits,
            Group::Waiting,
        ),
        (
            holds(json!({ "hold": "failed", "kind": "not-sent" })),
            "Failed: the message was not sent",
            Dot::Failed,
            Group::Failed,
        ),
        (json!({}), "Ready", Dot::Done, Group::Done),
        (
            json!({ "files": 1 }),
            "Done: 1 file changed",
            Dot::Done,
            Group::Done,
        ),
        (
            json!({ "files": 3 }),
            "Done: 3 files changed",
            Dot::Done,
            Group::Done,
        ),
        (
            json!({ "life": { "state": "outside", "at": "terminal", "now": "unknown" } }),
            "In a terminal",
            Dot::Off,
            Group::Waiting,
        ),
        (
            json!({ "life": { "state": "program-ended", "code": 1, "last": [] } }),
            "Its program ended",
            Dot::Failed,
            Group::Failed,
        ),
        (
            json!({ "life": { "state": "did-not-start", "why": "login expired" } }),
            "Failed: login expired",
            Dot::Failed,
            Group::Failed,
        ),
        (
            json!({ "life": { "state": "closed", "why": "idle-on-job" } }),
            "Rests",
            Dot::Waits,
            Group::Waiting,
        ),
        (
            ended_by(json!({ "why": "user-stop" })),
            "You ended it",
            Dot::Off,
            Group::Ended,
        ),
        (
            ended_by(json!({ "why": "user-kill" })),
            "You ended it",
            Dot::Off,
            Group::Ended,
        ),
        (
            ended_by(json!({ "why": "lock-broken", "detail": "" })),
            "Its sandbox broke",
            Dot::Failed,
            Group::Ended,
        ),
        (
            ended_by(json!({ "why": "agent-exit", "code": 0 })),
            "Its program ended",
            Dot::Off,
            Group::Ended,
        ),
        (
            ended_by(json!({ "why": "agent-exit", "code": 3 })),
            "Its program ended with code 3",
            Dot::Failed,
            Group::Ended,
        ),
        (
            ended_by(json!({ "why": "resume-failed", "tries": 4, "detail": "" })),
            "Did not start after 4 tries",
            Dot::Failed,
            Group::Ended,
        ),
        (
            ended_by(json!({ "why": "profile-gone", "name": "kimi" })),
            "Its profile is gone",
            Dot::Failed,
            Group::Ended,
        ),
        (
            ended_by(json!({ "why": "unreadable", "detail": "" })),
            "Its saved state cannot be read",
            Dot::Failed,
            Group::Ended,
        ),
    ];
    for (more, words, wants_dot, wants_group) in table {
        let row = made("s", more);
        let now = row_state(&row);
        assert_eq!(sentence(&now, None), words);
        assert_eq!(dot(&now), wants_dot, "{words}");
        assert_eq!(group(&row, &now), wants_group, "{words}");
    }
    let managed = state(holds(
        json!({ "hold": "paused", "by": "manager", "pausing": false }),
    ));
    assert_eq!(
        sentence(&managed, Some("Claude 2")),
        "Paused by its manager, Claude 2"
    );
}

// Proves: the agents that need the user come first, then the others by group, and in a group the newest change is first.
#[test]
fn the_order_is_by_group_and_then_by_the_newest_change() {
    let rows = [
        made("done", json!({ "since": 900.0 })),
        made("old", json!({ "working": true, "since": 100.0 })),
        made("new", json!({ "working": true, "since": 200.0 })),
        made("ended", ended_by(json!({ "why": "user-stop" }))),
        made(
            "asks",
            json!({ "needs_you": true, "requests": [request(1, "a?")], "since": 1.0 }),
        ),
    ];
    let lines = in_order(&rows);
    let ids: Vec<&str> = lines.iter().map(|l| l.row.id.as_str()).collect();
    assert_eq!(ids, ["asks", "new", "old", "done", "ended"]);
    assert_eq!(counts(&lines, false), "2 running \u{b7} 1 needs you");
    assert_eq!(counts(&lines, true), "1 needs you");
    assert_eq!(counts(&lines[1..], true), "2 running");
}

// Proves: an outside agent is in no count, and a panel says two counts at most.
#[test]
fn an_outside_agent_is_not_counted() {
    let rows = [
        made(
            "a",
            json!({ "life": { "state": "outside", "at": "terminal", "now": "waits" } }),
        ),
        made("b", json!({ "life": { "state": "starting" } })),
        made(
            "c",
            json!({ "life": { "state": "did-not-start", "why": "" } }),
        ),
        made("d", json!({ "waiting_on": "tests" })),
    ];
    assert_eq!(counts(&in_order(&rows), false), "1 starts \u{b7} 1 failed");
    assert_eq!(counts(&in_order(&rows[..1]), false), "");
}

// Proves: the time of a row is short, the next change of it is the only moment that the panel has to wake at, and a time
// that is not known is not there: not as a great number of days either.
#[test]
fn a_time_changes_at_the_next_minute_or_hour() {
    let at = 1_800_000_000.0;
    assert_eq!(ago(at, at + 30.0), "now");
    assert_eq!(ago(at, at + 60.0), "1m");
    assert_eq!(ago(at, at + 7200.0), "2h");
    assert_eq!(next_words(at, at + 30.0), Some(30.0));
    assert_eq!(next_words(at, at + 5400.0), Some(1800.0));
    for unknown in [0.0, 1.5] {
        assert_eq!(ago(unknown, at), "");
        assert_eq!(clock(unknown), "");
        assert_eq!(next_words(unknown, at), None);
    }
}

// Proves: when nothing can be raised from here, the words promise nothing.
#[test]
fn a_budget_with_no_limit_to_raise_promises_nothing() {
    let hold = json!({ "hold": "budget", "pausing": false, "limits": [] });
    let row = made("s", holds(hold));
    let got = notes(&row, &row_state(&row), None);
    assert_eq!(got[0].act, None);
    assert!(!got[0].words.contains("raise"), "{}", got[0].words);
}

// Proves: a question has the buttons that the agent offers and no other one.
#[test]
fn the_buttons_are_the_options_of_the_agent() {
    let row = made(
        "s",
        json!({ "requests": [{
            "id": 1,
            "title": "pick",
            "options": [
                { "id": "n", "name": "No", "kind": "reject_once" },
                { "id": "own", "name": "Use the  other one", "kind": "" },
                { "id": "y", "name": "Yes", "kind": "allow_once" },
            ],
        }] }),
    );
    let got = answers(&row.requests[0]);
    let got: Vec<(&str, &str, &str)> = got
        .iter()
        .map(|a| (a.option.as_str(), a.words.as_str(), a.command))
        .collect();
    assert_eq!(
        got,
        [
            ("y", "Allow once", "agent.allow-once"),
            ("n", "Deny", "agent.deny"),
            ("own", "Use the other one", "agent.answer"),
        ]
    );
    assert_eq!(ask_reason(&row.requests[0]), "Outside its grant.");
    assert_eq!(
        ask_title("Claude", &row.requests[0]),
        "Claude asks for your answer"
    );
}

// Proves: a question that asks for no permission says nothing of a grant.
#[test]
fn a_question_with_its_own_answers_says_nothing_of_a_grant() {
    let row = made(
        "s",
        json!({ "requests": [{
            "id": 1,
            "title": "Which name?",
            "options": [{ "id": "a", "name": "ledger_row", "kind": "" }],
        }] }),
    );
    assert_eq!(ask_reason(&row.requests[0]), "");
}

// Proves: a command of several lines keeps them, a file that its title names is not there twice, and only a command and a
// path are code: a question in words is prose.
#[test]
fn a_question_shows_the_whole_command() {
    let row = made(
        "s",
        json!({ "requests": [
            { "id": 1, "title": "`a \\\n  --b`", "options": [] },
            { "id": 2, "title": "Edit src/a.rs", "detail": "src/a.rs", "options": [] },
            { "id": 3, "title": "Edit", "detail": "src/a.rs", "options": [] },
            { "id": 4, "title": "make all", "kind": "execute", "options": [] },
        ] }),
    );
    let lines = |at: usize| ask_lines(&row.requests[at]);
    let code = |t: &str| (t.to_owned(), false);
    let prose = |t: &str| (t.to_owned(), true);
    assert_eq!(lines(0), [code("a \\"), code("  --b")]);
    assert_eq!(lines(1), [prose("Edit src/a.rs")]);
    assert_eq!(lines(2), [prose("Edit"), code("src/a.rs")]);
    assert_eq!(lines(3), [code("make all")]);
}

// Proves: the question before a raise says the limit and what is used in the unit of the limit, and offers two times it.
#[test]
fn the_words_of_a_raise_have_the_unit_of_the_limit() {
    let table = [
        (
            "usd",
            5.0,
            5.02,
            "The limit is 5.00 USD, and 5.02 USD is used.",
            "Raise it to 10.00 USD",
        ),
        (
            "tokens",
            200_000.0,
            201_500.0,
            "The limit is 200,000 tokens, and 201,500 tokens is used.",
            "Raise it to 400,000 tokens",
        ),
    ];
    for (unit, most, spent, says, yes) in table {
        let unit = serde_json::from_value(json!(unit)).expect("a unit");
        let limit = RowLimit {
            card: 1,
            scope: runstav::methods::timeline::BudgetScope::Worker(
                serde_json::from_value(json!("w1")).expect("an id"),
            ),
            unit,
            limit: most,
            spent,
        };
        assert_eq!(raise_words(&limit), (says.to_owned(), yes.to_owned()));
    }
}

// Proves: no hold is hidden behind the one that the row says, and an ended agent has none.
#[test]
fn each_hold_has_a_line_of_its_own() {
    let both = json!([
        { "hold": "took-over", "pausing": false },
        { "hold": "stopped", "pausing": false },
    ]);
    let row = made("s", json!({ "name": "Codex", "holds": both }));
    let got = notes(&row, &row_state(&row), None);
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].act, Some(("agent.give-back", "Give it back")));
    assert_eq!(got[1].words, "Stopped by you.");
    let one = made("s", holds(json!({ "hold": "stopped", "pausing": false })));
    assert_eq!(notes(&one, &row_state(&one), None), Vec::new());
}

// Proves: a menu offers only what the hub takes in that state: an ended chat starts again or leaves the list, and an agent of
// another program has nothing.
#[test]
fn the_menu_has_only_what_the_hub_takes() {
    let of = |more: Value| {
        let row = made("s", more);
        acts(&row, &row_state(&row))
    };
    assert_eq!(
        of(json!({ "working": true })),
        [Act::Stop, Act::TakeOver, Act::End]
    );
    assert_eq!(of(json!({ "life": { "state": "starting" } })), [Act::Stop]);
    assert_eq!(
        of(ended_by(json!({ "why": "user-stop" }))),
        [Act::StartAgain, Act::Remove]
    );
    assert_eq!(
        of(json!({ "life": { "state": "program-ended", "code": 1, "last": [] } })),
        [Act::StartAgain, Act::End]
    );
    let outside = || json!({ "state": "outside", "at": "terminal", "now": "works" });
    assert_eq!(of(json!({ "life": outside() })), []);
    let menu_of = |more: Value| {
        let row = made("s", more);
        menu(&row, &row_state(&row), true)
    };
    assert_eq!(
        menu_of(json!({ "working": true, "review": 2 })),
        [Act::Stop, Act::TakeOver, Act::Undo, Act::End]
    );
    assert_eq!(menu_of(json!({ "review": 0 })), [Act::End]);
    assert_eq!(menu_of(json!({ "life": outside(), "review": 2 })), []);
    assert_eq!(
        says(json!({ "life": outside(), "title": "Fix the gate" })),
        "Fix the gate"
    );
}
