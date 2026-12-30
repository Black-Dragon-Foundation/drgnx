//! A place of an `at` that its text names: the lines it takes, the answer, and the refusals. A change never goes to a
//! place that the agent did not name.
//!
//! test-pattern: pure (A), and a property over random files and edits.

use std::collections::BTreeMap;

use proptest::prelude::*;

use super::*;
use crate::handle::{Checkout, Handle};

const MAIN: Checkout = Checkout::main();

/// The `at` of lines START to END of TEXT of `a.rs`, as an agent makes it from a read.
fn at(text: &str, start: u32, end: u32) -> String {
    MAIN.proof_line(
        Some("a.rs"),
        &Handle::in_file("a.rs", None, text, start, end),
    )
}

/// NOW after the call of CHANGES, the outcomes and the lines of the answer.
fn run(now: &str, changes: serde_json::Value) -> (String, Vec<Outcome>) {
    let changes = changes_from_args(&serde_json::json!({ "changes": changes })).unwrap();
    let mut texts = BTreeMap::from([("a.rs".to_owned(), now.to_owned())]);
    let out = apply(&mut texts, &changes, &|_| None);
    (texts.remove("a.rs").unwrap(), out)
}

fn said(out: &[Outcome]) -> Vec<String> {
    out.iter().map(|o| o.line(&MAIN)).collect()
}

/// Why the one change of a call was refused; the text is as it was.
fn refusal(now: &str, change: serde_json::Value) -> RefuseWhy {
    let (after, out) = run(now, serde_json::json!([change]));
    assert_eq!(
        after, now,
        "nothing is written by a refused change: {out:?}"
    );
    match &out[0] {
        Outcome::Refused { why, .. } => why.clone(),
        other => panic!("{other:?}"),
    }
}

const FILE: &str = "use a;\n\nfn one() {\n    x();\n}\n\nfn two() {\n    x();\n}\n";

#[test]
fn from_and_to_take_the_lines_between_and_the_answer_says_both_places() {
    let (after, out) = run(
        FILE,
        serde_json::json!([{"at": at(FILE, 1, 9), "from": "fn two() {", "to": "}", "new": "fn two() {\n    y();\n    z();\n}\n"}]),
    );
    assert_eq!(
        after,
        "use a;\n\nfn one() {\n    x();\n}\n\nfn two() {\n    y();\n    z();\n}\n"
    );
    assert_eq!(said(&out), ["7-9 -> 7-10"]);
}

/// `}` stands twice and `    x();` too: a place that is not one is refused with the lines, and two lines name it.
#[test]
fn a_text_that_stands_twice_is_refused_with_its_lines_and_two_lines_name_a_place() {
    let at = at(FILE, 1, 9);
    assert_eq!(
        refusal(
            FILE,
            serde_json::json!({"at": at, "from": "    x();", "new": "y\n"})
        ),
        RefuseWhy::Many("from", vec![4, 8])
    );
    assert_eq!(
        refusal(
            FILE,
            serde_json::json!({"at": at, "after": "    x();", "new": "y\n"})
        ),
        RefuseWhy::Many("after", vec![4, 8])
    );
    assert_eq!(
        refusal(
            FILE,
            serde_json::json!({"at": at, "old": "x()", "new": "y()"})
        ),
        RefuseWhy::Many("old", vec![4, 8])
    );
    assert_eq!(
        refusal(
            FILE,
            serde_json::json!({"at": at, "from": "fn one() {", "to": "}", "new": ""})
        ),
        RefuseWhy::Many("to", vec![5, 9])
    );
    // `from` alone with a whole body under the first line of a body would leave the old body behind
    assert_eq!(
        refusal(
            FILE,
            serde_json::json!({"at": at, "from": "fn one() {", "new": "fn one() {\n    y();\n}\n"})
        ),
        RefuseWhy::HeadAlone
    );
    assert_eq!(
        refusal(
            FILE,
            serde_json::json!({"at": at, "old": "nowhere", "new": "y"})
        ),
        RefuseWhy::NotFound("old", 1, 9)
    );
    let (after, out) = run(
        FILE,
        serde_json::json!([{"at": at, "from": "fn two() {\n    x();", "new": "fn two() {\n    y();\n"}]),
    );
    assert!(
        after.ends_with("fn two() {\n    y();\n}\n"),
        "{after} {out:?}"
    );
}

/// A place outside the range of the proof is not found: the range is all that the agent saw.
#[test]
fn a_place_outside_the_range_is_not_found() {
    assert_eq!(
        refusal(
            FILE,
            serde_json::json!({"at": at(FILE, 1, 5), "from": "fn two() {", "new": "x\n"})
        ),
        RefuseWhy::NotFound("from", 1, 5)
    );
}

/// The head of a body with a body as the new text would leave the old body below it.
#[test]
fn from_alone_with_a_body_for_the_head_of_a_body_is_refused() {
    assert_eq!(
        refusal(
            FILE,
            serde_json::json!({"at": at(FILE, 1, 9), "from": "fn two() {", "new": "fn two() {\n    y();\n}\n"})
        ),
        RefuseWhy::HeadAlone
    );
    let python = "def f():\n    return 1\n";
    assert_eq!(
        refusal(
            python,
            serde_json::json!({"at": at(python, 1, 2), "from": "def f():", "new": "def f():\n    return 2\n"})
        ),
        RefuseWhy::HeadAlone
    );
    // a new head alone, or with another attribute above it, goes in
    let (after, _) = run(
        FILE,
        serde_json::json!([{"at": at(FILE, 1, 9), "from": "fn two() {", "new": "/// Two.\nfn two() {\n"}]),
    );
    assert!(after.contains("/// Two.\nfn two() {\n    x();"), "{after}");
}

#[test]
fn after_puts_new_lines_below_the_line() {
    let (after, out) = run(
        FILE,
        serde_json::json!([{"at": at(FILE, 1, 9), "after": "use a;", "new": "use b;\n"}]),
    );
    assert!(after.starts_with("use a;\nuse b;\n\nfn one"), "{after}");
    assert_eq!(said(&out), ["after 1 -> 2"]);
}

/// `old` changes a part of a line, keeps the rest, and keeps a file with no line end at its end so.
#[test]
fn old_changes_the_part_and_nothing_else() {
    let file = "let a = one();\nlet b = two();";
    let (after, out) = run(
        file,
        serde_json::json!([{"at": at(file, 1, 2), "old": "two()", "new": "three(1)"}]),
    );
    assert_eq!(after, "let a = one();\nlet b = three(1);");
    assert_eq!(said(&out), ["2 -> 2"]);
}

#[test]
fn a_file_with_crlf_takes_a_place_and_keeps_its_line_ends() {
    let file = "one\r\ntwo\r\nthree\r\n";
    let (after, _) = run(
        file,
        serde_json::json!([{"at": at(file, 1, 3), "from": "two", "new": "2\n2b\n"}]),
    );
    assert_eq!(after, "one\r\n2\r\n2b\r\nthree\r\n");
    let (after, _) = run(
        file,
        serde_json::json!([{"at": at(file, 1, 3), "old": "two\nthree", "new": "2\n3"}]),
    );
    assert_eq!(after, "one\r\n2\r\n3\r\n");
}

/// Several places of one range in one call, all judged against the text before it; the second moves with the first.
#[test]
fn several_edits_under_one_at_go_in_together_or_not_at_all() {
    let edits = |last: &str| {
        serde_json::json!([{"at": at(FILE, 1, 9), "edits": [
            {"after": "use a;", "new": "use b;\n"},
            {"from": last, "new": "fn second() {\n"},
        ]}])
    };
    let (after, out) = run(FILE, edits("fn two() {"));
    assert!(
        after.contains("use b;\n") && after.contains("fn second() {"),
        "{after}"
    );
    assert_eq!(said(&out), ["after 1 -> 2", "7 -> 8"]);
    // the refused one says so, and the caller then writes nothing of the call
    let (_, out) = run(FILE, edits("fn three() {"));
    assert!(
        matches!(
            out.as_slice(),
            [Outcome::In { .. }, Outcome::Refused { .. }]
        ),
        "{out:?}"
    );
}

/// The file changed above the range after the read: a place by its text follows, a place by number is refused.
#[test]
fn lines_added_above_after_the_read_move_a_text_place_and_refuse_a_numbered_one() {
    let shown = at(FILE, 7, 9);
    let now = format!("// top\n// more\n{FILE}");
    let (after, out) = run(
        &now,
        serde_json::json!([{"at": shown, "from": "    x();", "new": "    y();\n"}]),
    );
    assert!(
        after.ends_with("fn two() {\n    y();\n}\n"),
        "{after} {out:?}"
    );
    assert!(
        said(&out)[0].contains("moved: lines 7-9 are now 9-11"),
        "{out:?}"
    );
    assert!(matches!(
        refusal(
            &now,
            serde_json::json!({"at": shown, "lines": "8-8", "new": "y\n"})
        ),
        RefuseWhy::PartMoved(9, 11)
    ));
    // the lines of the range changed: nothing is written
    assert_eq!(
        refusal(
            &FILE.replace("x();", "w();"),
            serde_json::json!({"at": shown, "from": "}", "new": "y\n"})
        ),
        RefuseWhy::HashDiffers
    );
}

#[test]
fn an_at_that_is_no_proof_or_names_two_places_is_refused_by_the_call() {
    for bad in [
        serde_json::json!({"at": "a.rs", "new": "x"}),
        serde_json::json!({"at": at(FILE, 1, 9), "from": "}", "old": "}", "new": "x"}),
        serde_json::json!({"at": at(FILE, 1, 9), "to": "}", "new": "x"}),
        serde_json::json!({"at": at(FILE, 1, 9), "edits": []}),
        serde_json::json!({"at": at(FILE, 1, 9), "path": "a.rs", "new": "x"}),
    ] {
        let e = changes_from_args(&serde_json::json!({ "changes": [bad] }));
        assert!(e.is_err(), "{e:?}");
    }
}

/// A file of short lines that repeat often, so that a place can stand more than once.
fn any_file() -> impl Strategy<Value = Vec<&'static str>> {
    proptest::collection::vec(
        prop_oneof![
            Just("a();"),
            Just("}"),
            Just("fn f() {"),
            Just("    b();"),
            Just(""),
        ],
        1..12,
    )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1_000))]

    /// A place by `from` (and `to`) or by `old` gives the wanted text or a refusal, never another text.
    #[test]
    fn a_place_by_text_is_the_wanted_one_or_nothing(
        lines in any_file(),
        from in 0usize..12,
        to in proptest::option::of(0usize..12),
    ) {
        let file: String = lines.iter().map(|l| format!("{l}\n")).collect();
        let n = lines.len();
        let from = from % n;
        let to = to.map(|t| from + t % (n - from));
        let mut change = serde_json::json!({
            "at": at(&file, 1, n as u32), "from": lines[from], "new": "NEW\n",
        });
        if let Some(to) = to {
            change["to"] = serde_json::json!(lines[to]);
        }
        if lines[from].is_empty() || to.is_some_and(|t| lines[t].is_empty()) {
            let refused = changes_from_args(&serde_json::json!({ "changes": [change] }));
            prop_assert!(refused.is_err());
            return Ok(());
        }
        let (after, out) = run(&file, serde_json::json!([change]));
        let end = to.unwrap_or(from);
        // the change goes in exactly when each text names one place: `from` in the file, `to` from there on
        let named = |line: &str, from: usize| lines[from..].iter().filter(|l| **l == line).count() == 1;
        let one = named(lines[from], 0) && to.is_none_or(|t| named(lines[t], from));
        prop_assert_eq!(matches!(out[0], Outcome::In { .. }), one, "{:?}", out);
        if one {
            let want: String = lines[..from]
                .iter()
                .copied()
                .chain(["NEW"])
                .chain(lines[end + 1..].iter().copied())
                .map(|l| format!("{l}\n"))
                .collect();
            prop_assert_eq!(after, want);
        } else {
            prop_assert_eq!(&after, &file);
        }
    }
}
