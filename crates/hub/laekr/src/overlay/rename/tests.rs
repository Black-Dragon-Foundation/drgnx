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
    assert!(answer.len() <= 400, "{answer}");
    assert!(
        answer.starts_with("renamed `helper` to `assist`: 10 changes in 5 files"),
        "{answer}"
    );
}

/// A call in a macro's body is not proven: nothing changes until the agent says what it is.
const MACRO: [(&str, &str); 2] = [
    ("src/a.rs", "pub fn helper() {}\n"),
    (
        "src/b.rs",
        "use crate::a::helper;\n\npub fn run() {\n    assert!(helper() == ());\n}\n",
    ),
];

#[test]
fn an_ambiguous_site_stops_the_rename_and_lists_it() {
    let why = run(&MACRO, json!({"def": "src/a.rs:1", "to": "assist"}))
        .unwrap_err()
        .to_string();
    for part in [
        "src/b.rs:4",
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
        json!({"def": "src/a.rs:1", "to": "assist", "include": ["src/b.rs:4"]}),
    )
    .unwrap();
    assert!(
        got["src/b.rs"].contains("assert!(assist() == ());"),
        "{got:?}"
    );
    let (got, _) = run(
        &MACRO,
        json!({"def": "src/a.rs:1", "to": "assist", "skip": ["src/b.rs:4"]}),
    )
    .unwrap();
    assert_eq!(
        got["src/b.rs"],
        "use crate::a::assist;\n\npub fn run() {\n    assert!(helper() == ());\n}\n"
    );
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
            json!({"def": "src/a.rs:1", "to": "c", "include": ["src/a.rs:2"]}),
            "no ambiguous use",
        ),
    ] {
        let why = run(&files, args).unwrap_err().to_string();
        assert!(why.contains(part), "no {part}: {why}");
    }
}
