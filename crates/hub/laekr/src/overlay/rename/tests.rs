//! `change rename`: every use that the resolver proves changes; an ambiguous one stops the call until the agent says what
//! it is.
//!
//! test-pattern: pure (P), with the real grammars.

use super::*;
use hrafn::resolve::Texts;
use serde_json::json;
use std::sync::Arc;

fn set() -> Arc<ParserSet> {
    let mut out = None;
    saman::entry(|b| out = Some(Arc::new(muninn::parse_worker::test_set(b)))).unwrap();
    out.unwrap()
}

/// The texts after ARGS over FILES, and the answer.
fn run(files: &[(&str, &str)], args: Value) -> villa::Result<(BTreeMap<String, String>, Renamed)> {
    run_at(files, args, &hefill::handle::Checkout::main())
}

/// [`run`] for a call of the checkout AT.
fn run_at(
    files: &[(&str, &str)],
    args: Value,
    at: &hefill::handle::Checkout,
) -> villa::Result<(BTreeMap<String, String>, Renamed)> {
    let mut all: BTreeMap<String, String> = files
        .iter()
        .map(|(p, t)| ((*p).to_owned(), (*t).to_owned()))
        .collect();
    let rename = from_args(&args)?;
    let set = set();
    let mut found = None;
    saman::entry(|b| found = Some(find(b, &set, &Texts(all.clone()), &rename, &[], at))).unwrap();
    let (changes, done) = plan(&all, &found.unwrap()?, &rename, at)?;
    let out = hefill::apply::apply(&mut all, &changes, &|_| None);
    assert!(
        out.iter()
            .all(|o| matches!(o, hefill::apply::Outcome::In { .. })),
        "{out:?}"
    );
    Ok((all, done))
}

const FIVE: [(&str, &str); 5] = [
    (
        "src/a.rs",
        "/// `helper` does the work; `helper()` is short. Not helpers.\npub fn helper() {}\n\npub fn two() {\n    helper();\n}\n",
    ),
    (
        "src/b.rs",
        "use crate::a::helper;\n\npub fn run() {\n    helper();\n}\n",
    ),
    ("src/c.rs", "pub fn run() {\n    crate::a::helper();\n}\n"),
    (
        "src/d.rs",
        "use crate::a::{helper, two};\n\npub fn run() {\n    two();\n    helper();\n}\n",
    ),
    (
        "src/e.rs",
        "use crate::a::helper as aid;\n\npub fn run() {\n    aid();\n}\n",
    ),
];

#[test]
fn a_rename_across_five_files_is_one_call() {
    let (got, done) = run(&FIVE, json!({"def": "src/a.rs:2", "to": "assist"})).unwrap();
    assert_eq!(
        got["src/a.rs"],
        "/// `assist` does the work; `assist()` is short. Not helpers.\npub fn assist() {}\n\npub fn two() {\n    assist();\n}\n"
    );
    assert_eq!(
        got["src/b.rs"],
        "use crate::a::assist;\n\npub fn run() {\n    assist();\n}\n"
    );
    assert_eq!(
        got["src/c.rs"],
        "pub fn run() {\n    crate::a::assist();\n}\n"
    );
    assert_eq!(
        got["src/d.rs"],
        "use crate::a::{assist, two};\n\npub fn run() {\n    two();\n    assist();\n}\n"
    );
    assert_eq!(
        got["src/e.rs"],
        "use crate::a::assist as aid;\n\npub fn run() {\n    aid();\n}\n"
    );
    let answer = done.text();
    assert!(
        answer.starts_with("renamed `helper` to `assist`: 10 changes in 5 files"),
        "{answer}"
    );
    for part in [
        "src/a.rs:2 -pub fn helper() {} +pub fn assist() {}",
        "src/b.rs:4 -helper(); +assist();",
        "tx check",
    ] {
        assert!(answer.contains(part), "no {part}: {answer}");
    }
}

/// A file that uses the definition and has the new name already would not compile, or would call the other one.
#[test]
fn a_file_with_a_use_that_has_the_new_name_is_refused() {
    let a = "pub fn helper() {}\n";
    for b in [
        "use crate::a::helper;\n\nfn assist() {}\n\npub fn run() {\n    helper();\n}\n",
        "use crate::a::helper;\nuse other::assist;\n\npub fn run() {\n    helper();\n}\n",
    ] {
        let why = run(
            &[("src/a.rs", a), ("src/b.rs", b)],
            json!({"def": "src/a.rs:1", "to": "assist"}),
        )
        .map(|(all, _)| all)
        .unwrap_err()
        .to_string();
        assert!(why.contains("src/b.rs has a `assist`"), "{why}");
    }
}

/// Calls in the body of a macro are not proven: nothing changes until the agent says what each is. A string that holds
/// the name is no use.
const MACRO: [(&str, &str); 2] = [
    ("src/a.rs", "pub fn helper() {}\n"),
    (
        "src/b.rs",
        "use crate::a::helper;\n\npub fn run() {\n    assert!(helper() == (), \"helper\");\n    debug!(helper);\n}\n",
    ),
];

const LINE_4: &str = "    assert!(helper() == (), \"helper\");";
const LINE_5: &str = "    debug!(helper);";

/// The place of LINE, the text of line N of PATH, as the answer of a search or of a refusal gives it.
fn at(path: &str, n: u32, line: &str) -> String {
    format!("{path}:{n}@{}", hefill::handle::line_hash(line))
}

fn refusal(args: Value) -> String {
    run(&MACRO, args).unwrap_err().to_string()
}

#[test]
fn an_ambiguous_site_stops_the_rename_and_lists_it() {
    let why = refusal(json!({"def": "src/a.rs:1", "to": "assist"}));
    let (four, five) = (at("src/b.rs", 4, LINE_4), at("src/b.rs", 5, LINE_5));
    for part in [
        "2 uses of `helper` are not proven (1 are)",
        &format!("{four}."),
        ": assert!(helper() == (), \"helper\");",
        &format!("{five}."),
        ": debug!(helper);",
        "macro",
        "include",
        "skip",
        "Nothing is changed",
    ] {
        assert!(why.contains(part), "no {part}: {why}");
    }
}

#[test]
fn include_takes_the_named_ambiguous_sites_and_skip_leaves_them() {
    let (got, _) = run(
        &MACRO,
        json!({
            "def": "src/a.rs:1", "to": "assist",
            "include": [at("src/b.rs", 4, LINE_4)], "skip": [at("src/b.rs", 5, LINE_5)],
        }),
    )
    .unwrap();
    assert_eq!(
        got["src/b.rs"],
        "use crate::a::assist;\n\npub fn run() {\n    assert!(assist() == (), \"helper\");\n    debug!(helper);\n}\n"
    );
}

/// Each unproven use is in `include` or `skip`, by a place with the hash of its line: one that is in neither is named,
/// a place with no hash is refused, and a line that changed since is refused.
#[test]
fn a_use_that_the_agent_did_not_answer_refuses_the_call() {
    let one = refusal(json!({
        "def": "src/a.rs:1", "to": "assist", "include": [at("src/b.rs", 4, LINE_4)],
    }));
    assert!(one.contains(&at("src/b.rs", 5, LINE_5)), "{one}");
    assert!(!one.contains(&at("src/b.rs", 4, LINE_4)), "{one}");
    let bare = refusal(json!({
        "def": "src/a.rs:1", "to": "assist", "include": ["src/b.rs:4", "src/b.rs:5"],
    }));
    assert!(bare.contains("path:line@hash"), "{bare}");
    let stale = refusal(json!({
        "def": "src/a.rs:1", "to": "assist", "include": [at("src/b.rs", 4, "    old();"), at("src/b.rs", 5, LINE_5)],
    }));
    assert!(stale.contains("not the line"), "{stale}");
}

/// A method on a value is not proven, so its first call changes nothing.
#[test]
fn a_method_called_on_a_value_is_listed() {
    let files = [
        (
            "src/a.rs",
            "pub struct A;\nimpl A {\n    pub fn len(&self) -> usize {\n        0\n    }\n}\n",
        ),
        (
            "src/b.rs",
            "pub fn run(v: Vec<u8>) -> usize {\n    v.len()\n}\n",
        ),
    ];
    let why = run(&files, json!({"def": "src/a.rs:3", "to": "count"}))
        .unwrap_err()
        .to_string();
    assert!(why.contains(&at("src/b.rs", 2, "    v.len()")), "{why}");
}

#[test]
fn a_name_that_is_taken_or_a_place_that_is_no_site_is_refused() {
    let files = [("src/a.rs", "pub fn helper() {}\npub fn assist() {}\n")];
    for (args, part) in [
        (
            json!({"def": "src/a.rs:1", "to": "assist"}),
            "has a definition",
        ),
        (json!({"def": "src/a.rs:1", "to": "a b"}), "not a name"),
        (json!({"def": "src/a.rs:9", "to": "c"}), "lines"),
        (
            json!({"def": "src/a.rs:1", "to": "c", "include": [at("src/a.rs", 2, "pub fn assist() {}")]}),
            "no ambiguous use",
        ),
    ] {
        let why = run(&files, args).unwrap_err().to_string();
        assert!(why.contains(part), "no {part}: {why}");
    }
}

/// A file that is not Rust has no use that the call changes: the answer and the refusal say how many hold the name and
/// name at most five, and no line of them is asked for.
#[test]
fn files_that_are_not_rust_are_counted_and_not_listed() {
    let notes: Vec<String> = (1..=7).map(|i| format!("docs/n{i}.md")).collect();
    let mut files = vec![("src/a.rs", "pub fn helper() {}\n")];
    files.extend(notes.iter().map(|p| (p.as_str(), "call helper here\n")));
    let (got, done) = run(&files, json!({"def": "src/a.rs:1", "to": "assist"})).unwrap();
    assert_eq!(got["docs/n1.md"], "call helper here\n");
    let answer = done.text();
    let note = "`helper` is also in 7 files that are not Rust (not changed): docs/n1.md, docs/n2.md, docs/n3.md, docs/n4.md, docs/n5.md and 2 more";
    assert!(answer.contains(note), "{answer}");
    let mut files = MACRO.to_vec();
    files.push(("notes.md", "call helper here\n"));
    let why = run(&files, json!({"def": "src/a.rs:1", "to": "assist"}))
        .unwrap_err()
        .to_string();
    assert!(why.contains("2 uses of `helper`"), "{why}");
    assert!(why.contains("1 file that is not Rust"), "{why}");
    assert!(!why.contains("notes.md:1"), "{why}");
}

/// A refusal lists at most 40 uses: it counts them by their reason, and says how to go on.
#[test]
fn a_refusal_lists_at_most_forty_uses() {
    let uses: String = (0..45).map(|i| format!("    v{i}.go();\n")).collect();
    let body = format!("pub fn run() {{\n{uses}}}\n");
    let files = [
        (
            "src/a.rs",
            "pub struct A;\nimpl A {\n    pub fn go(&self) {}\n}\n",
        ),
        ("src/b.rs", body.as_str()),
    ];
    let why = run(&files, json!({"def": "src/a.rs:3", "to": "walk"}))
        .unwrap_err()
        .to_string();
    let listed = why.lines().filter(|l| l.starts_with("src/b.rs:")).count();
    assert_eq!(listed, 40, "{why}");
    for part in [
        "45 uses of `go` are not proven (0 are)",
        "45 a method on a value",
        "5 more",
        "call again",
        "replace",
    ] {
        assert!(why.contains(part), "no {part}: {why}");
    }
    // the answered ones leave the list: the next call shows the rest
    let skip: Vec<String> = (0..40)
        .map(|i| at("src/b.rs", i + 2, &format!("    v{i}.go();")))
        .collect();
    let next = run(
        &files,
        json!({"def": "src/a.rs:3", "to": "walk", "skip": skip}),
    )
    .unwrap_err()
    .to_string();
    assert!(next.contains("5 uses of `go`"), "{next}");
    assert!(
        next.contains(&at("src/b.rs", 46, "    v44.go();")),
        "{next}"
    );
}

/// The places that a rename of a linked worktree gives to copy end in its tag.
#[test]
fn the_places_of_the_unproven_uses_of_a_worktree_end_in_its_tag() {
    let linked = hefill::handle::Checkout::linked("0123456789ab".to_owned());
    let why = run_at(
        &MACRO,
        json!({"def": "src/a.rs:1", "to": "assist"}),
        &linked,
    )
    .map(|(all, _)| all)
    .unwrap_err()
    .to_string();
    for (n, line) in [(4, LINE_4), (5, LINE_5)] {
        let place = format!("{}.", at("src/b.rs", n, line));
        // the place goes on with the window around the line, and the tag is its end
        let ends = |l: &str| l.starts_with(&place) && l.contains("~0123456789ab: ");
        assert!(why.lines().any(ends), "{place}: {why}");
    }
}

/// Two definitions, the first with a doc comment: a handle of either one is more than one line.
const TWO: &str = "/// Does it.\npub fn helper() {}\n\npub fn two() {\n    helper();\n}\n";

/// The handle of the lines START to END of `src/a.rs` with the text [`TWO`], as `code` gives it.
fn handle(symbol: Option<&str>, start: u32, end: u32) -> String {
    hefill::handle::Handle::in_file("src/a.rs", symbol, TWO, start, end)
        .text(&hefill::handle::Checkout::main())
}

/// The handle of a `symbols` answer names the definition, also when it holds the doc comment above it.
#[test]
fn a_handle_of_the_definition_names_it() {
    for (def, want) in [
        (
            handle(Some("helper"), 1, 2),
            "/// Does it.\npub fn assist() {}\n\npub fn two() {\n    assist();\n}\n",
        ),
        (
            handle(Some("two"), 4, 6),
            "/// Does it.\npub fn helper() {}\n\npub fn assist() {\n    helper();\n}\n",
        ),
    ] {
        let (got, _) = run(&[("src/a.rs", TWO)], json!({"def": def, "to": "assist"})).unwrap();
        assert_eq!(got["src/a.rs"], want, "{def}");
    }
}

/// The handle of a `search` hit has as `#name` only the first symbol of its chunk: one that holds two definitions names
/// neither, and the refusal gives both.
#[test]
fn a_search_hit_over_two_definitions_is_refused_with_them() {
    let why = run(
        &[("src/a.rs", TWO)],
        json!({"def": handle(Some("helper"), 1, 6), "to": "assist"}),
    )
    .map(|(all, _)| all)
    .unwrap_err()
    .to_string();
    for place in [
        at("src/a.rs", 2, "pub fn helper() {}"),
        at("src/a.rs", 4, "pub fn two() {"),
    ] {
        assert!(why.contains(&place), "no {place}: {why}");
    }
}

/// Two methods whose lines are the same text: the place that the refusal gives for each proves which one it is.
#[test]
fn a_place_of_a_refusal_holds_when_its_line_repeats() {
    const SAME: &str = "pub struct A;\nimpl A {\n    pub fn new() -> Self {\n        A\n    }\n}\npub struct B;\n\
                        impl B {\n    pub fn new() -> Self {\n        B\n    }\n}\n";
    let def = hefill::handle::Handle::in_file("src/a.rs", None, SAME, 1, 12)
        .text(&hefill::handle::Checkout::main());
    let why = run(&[("src/a.rs", SAME)], json!({"def": def, "to": "make"}))
        .map(|(all, _)| all)
        .unwrap_err()
        .to_string();
    let place = why
        .split([' ', ','])
        .find(|w| w.starts_with("src/a.rs:9@"))
        .unwrap_or_else(|| panic!("no place of line 9: {why}"));
    let (got, _) = run(&[("src/a.rs", SAME)], json!({"def": place, "to": "make"})).unwrap();
    assert_eq!(
        got["src/a.rs"],
        SAME.replace("new() -> Self {\n        B", "make() -> Self {\n        B")
    );
}

/// Two definitions on one line.
const ONE_LINE: &str = "pub const A: u8 = 1; pub const B: u8 = 2;\n";

/// A handle of one line says by its `#name` which of the definitions on the line it is.
#[test]
fn a_handle_of_one_line_takes_the_definition_of_its_name() {
    let def = hefill::handle::Handle::in_file("src/a.rs", Some("B"), ONE_LINE, 1, 1)
        .text(&hefill::handle::Checkout::main());
    let (got, _) = run(&[("src/a.rs", ONE_LINE)], json!({"def": def, "to": "C"})).unwrap();
    assert_eq!(
        got["src/a.rs"],
        "pub const A: u8 = 1; pub const C: u8 = 2;\n"
    );
}

/// A place of a line cannot say which of two definitions on it is meant: the refusal gives a handle of each.
#[test]
fn a_line_with_two_definitions_is_refused_with_their_handles() {
    let why = run(
        &[("src/a.rs", ONE_LINE)],
        json!({"def": "src/a.rs:1", "to": "C"}),
    )
    .map(|(all, _)| all)
    .unwrap_err()
    .to_string();
    for name in ["H:src/a.rs#A:1-1@", "H:src/a.rs#B:1-1@"] {
        assert!(why.contains(name), "no {name}: {why}");
    }
}

/// A trait and its method of one name, both named on line 1.
const NESTED: &str = "pub trait run { fn run(&self);\n}\n";

/// Two definitions of one name begin on one line: the handle of each takes its own.
#[test]
fn a_handle_takes_its_own_of_two_definitions_of_one_name_on_a_line() {
    for (end, want) in [
        (1, "pub trait run { fn go(&self);\n}\n"),
        (2, "pub trait go { fn run(&self);\n}\n"),
    ] {
        let def = hefill::handle::Handle::in_file("src/a.rs", Some("run"), NESTED, 1, end)
            .text(&hefill::handle::Checkout::main());
        let (got, _) = run(&[("src/a.rs", NESTED)], json!({"def": def, "to": "go"})).unwrap();
        assert_eq!(got["src/a.rs"], want, "{def}");
    }
}

/// The place of that line names neither: the refusal gives the handle of each.
#[test]
fn a_line_that_begins_two_definitions_of_one_name_is_refused_with_their_handles() {
    let why = run(
        &[("src/a.rs", NESTED)],
        json!({"def": "src/a.rs:1", "to": "go"}),
    )
    .map(|(all, _)| all)
    .unwrap_err()
    .to_string();
    for name in ["H:src/a.rs#run:1-1@", "H:src/a.rs#run:1-2@"] {
        assert!(why.contains(name), "no {name}: {why}");
    }
}

/// The lines of an `impl` block, with no name, are not the one method that it holds.
#[test]
fn the_lines_of_an_impl_block_do_not_name_the_method_in_it() {
    const BLOCK: &str =
        "pub struct A;\nimpl A {\n    pub fn new() -> Self {\n        A\n    }\n}\n";
    let def = hefill::handle::Handle::in_file("src/a.rs", None, BLOCK, 2, 6)
        .text(&hefill::handle::Checkout::main());
    let why = run(&[("src/a.rs", BLOCK)], json!({"def": def, "to": "make"}))
        .map(|(all, _)| all)
        .unwrap_err()
        .to_string();
    let place = at("src/a.rs", 3, "    pub fn new() -> Self {");
    assert!(why.contains(&place), "no {place}: {why}");
}

/// A handle of many lines of a file that is not Rust is refused for that.
#[test]
fn a_handle_of_a_file_that_is_not_rust_is_refused_for_that() {
    const PY: &str = "def f():\n    pass\n";
    let def = hefill::handle::Handle::in_file("src/a.py", Some("f"), PY, 1, 2)
        .text(&hefill::handle::Checkout::main());
    let why = run(&[("src/a.py", PY)], json!({"def": def, "to": "g"}))
        .map(|(all, _)| all)
        .unwrap_err()
        .to_string();
    assert!(
        why.contains("only a Rust definition can be resolved"),
        "{why}"
    );
}
/// A handle with no name over two definitions: the refusal gives the place of each, to pass as `def`.
#[test]
fn a_handle_over_two_definitions_is_refused_with_their_places() {
    let why = run(
        &[("src/a.rs", TWO)],
        json!({"def": handle(None, 1, 6), "to": "assist"}),
    )
    .unwrap_err()
    .to_string();
    for place in [
        at("src/a.rs", 2, "pub fn helper() {}"),
        at("src/a.rs", 4, "pub fn two() {"),
    ] {
        assert!(why.contains(&place), "no {place}: {why}");
    }
}
