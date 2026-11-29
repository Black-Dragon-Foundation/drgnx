//! `ratatoskr memory list|candidates|show|forget|confirm|check`: each command is one hub method, and its text says what
//! the user needs (the state, the authority, what waits).
//!
//! test-pattern: pure (D): the command parsed, run against a hub that records its calls and answers from a list.

use std::ffi::OsString;

use ratatoskr::door_cli::{execute, parse};
use serde_json::{Value, json};

fn run(args: &[&str], answers: Vec<Value>) -> (String, Vec<(String, Value)>) {
    let cmd = parse("memory", args.iter().map(OsString::from)).unwrap();
    let mut seen = Vec::new();
    let mut answers = answers;
    answers.reverse();
    let (text, _, ok) = {
        let mut hub = |m: &str, p: Value| {
            seen.push((m.to_owned(), p));
            Ok(answers.pop().expect("one answer per call"))
        };
        execute(&cmd.sub, &mut hub).unwrap()
    };
    assert!(ok);
    (text, seen)
}

#[test]
fn memory_cli_lists_forgets_and_shows_candidates() {
    let row = json!({"id": "memory:aaa", "name": "slot-queue", "description": "the queue", "state": "candidate",
                     "authority": "observation", "body": "The slot queue holds every run.", "why": null});
    let (text, seen) = run(&["candidates"], vec![json!({"rows": [row.clone()]})]);
    assert_eq!(
        seen,
        [(
            "memory/read".into(),
            json!({"op": "list", "candidates": true})
        )]
    );
    assert!(
        text.contains("candidate  observation  memory:aaa  slot-queue"),
        "{text}"
    );
    let (text, _) = run(&["list"], vec![json!({"rows": []})]);
    assert_eq!(text, "no memories\n");
    let (text, seen) = run(&["show", "memory:aaa"], vec![json!({"rows": [row]})]);
    assert_eq!(seen[0].1, json!({"op": "show", "id": "memory:aaa"}));
    assert!(
        text.contains("state: candidate") && text.contains("The slot queue"),
        "{text}"
    );
    let (text, seen) = run(
        &["forget", "memory:aaa", "it was wrong"],
        vec![json!({"id": "memory:aaa", "state": "invalid"})],
    );
    assert_eq!(
        seen[0],
        (
            "memory/write".into(),
            json!({"op": "forget", "id": "memory:aaa", "reason": "it was wrong"})
        )
    );
    assert_eq!(text, "memory:aaa: invalid\n");
    let (_, seen) = run(&["confirm", "memory:aaa"], vec![json!({"state": "active"})]);
    assert_eq!(seen[0].1, json!({"op": "confirm", "id": "memory:aaa"}));
    let (text, _) = run(
        &["check"],
        vec![json!({"rows": [{"id": "memory:aaa", "finding": "its anchor x is gone"}]})],
    );
    assert!(text.contains("memory:aaa: its anchor x is gone"), "{text}");
    assert!(
        parse(
            "memory",
            ["forget", "memory:aaa"].iter().map(OsString::from)
        )
        .is_err()
    );
}
