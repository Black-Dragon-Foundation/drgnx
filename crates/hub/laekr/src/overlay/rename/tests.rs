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
    let mut all: BTreeMap<String, String> = files
        .iter()
        .map(|(p, t)| ((*p).to_owned(), (*t).to_owned()))
        .collect();
    let rename = from_args(&args)?;
    let set = set();
    let mut found = None;
    saman::entry(|b| found = Some(find(b, &set, &Texts(all.clone()), &rename, &[]))).unwrap();
    let (changes, done) = plan(&all, &found.unwrap()?, &rename)?;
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
        &format!("{four}: assert!(helper() == (), \"helper\");"),
        &format!("{five}: debug!(helper);"),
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
