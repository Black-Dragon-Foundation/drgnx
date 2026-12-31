//! `change signature` over texts that the test holds.
//!
//! test-pattern: pure (D): texts, the tests' grammars parse them, nothing waits.

use super::*;
use hrafn::resolve::Texts;
use serde_json::json;
use std::sync::Arc;

fn run(files: &[(&str, &str)], args: Value) -> villa::Result<(BTreeMap<String, String>, Signed)> {
    run_at(files, args, &hefill::handle::Checkout::main())
}

/// [`run`] for a call of the checkout AT.
fn run_at(
    files: &[(&str, &str)],
    args: Value,
    at: &hefill::handle::Checkout,
) -> villa::Result<(BTreeMap<String, String>, Signed)> {
    let mut all: BTreeMap<String, String> = files
        .iter()
        .map(|(p, t)| ((*p).to_owned(), (*t).to_owned()))
        .collect();
    let signature = from_args(&args)?;
    let view = Texts(all.clone());
    let mut out = None;
    saman::entry(|b| {
        let set: Arc<ParserSet> = Arc::new(muninn::parse_worker::test_set(b));
        out = Some(plan(b, &set, &view, &signature, &[], at, None));
    })
    .unwrap();
    let (changes, done) = out.unwrap()?;
    let applied = hefill::apply::apply(&mut all, &changes, &|_| None);
    assert!(
        applied
            .iter()
            .all(|o| matches!(o, hefill::apply::Outcome::In { .. })),
        "{applied:?}"
    );
    Ok((all, done))
}

#[test]
fn an_added_parameter_reaches_every_caller_with_the_given_value() {
    let a = "pub fn helper(x: u8) -> u8 {\n    x\n}\n";
    let b = "use crate::a::helper;\n\npub fn run() {\n    helper(helper(1));\n    crate::a::helper(\n        2,\n    );\n}\n";
    let args = json!({
        "def": "src/a.rs:1",
        "edits": [{"add": {"at": 0, "decl": "loud: bool", "value": "false"}}],
    });
    let (got, done) = run(&[("src/a.rs", a), ("src/b.rs", b)], args).unwrap();
    assert_eq!(
        got["src/a.rs"],
        "pub fn helper(loud: bool, x: u8) -> u8 {\n    x\n}\n"
    );
    assert_eq!(
        got["src/b.rs"],
        "use crate::a::helper;\n\npub fn run() {\n    helper(false, helper(false, 1));\n    crate::a::helper(false, 2);\n}\n"
    );
    assert_eq!(done.calls, 3);
}

/// `self` is no position, and a call by path gives it first.
#[test]
fn a_method_moves_its_parameters_after_self() {
    let a = "pub struct S;\nimpl S {\n    pub fn put(&self, a: u8, b: u8) {}\n\n    fn run(&self) {\n        self.put(1, 2);\n        Self::put(self, 3, 4);\n    }\n}\n";
    let args = json!({"def": "src/a.rs:3", "edits": [{"move": {"from": 1, "to": 0}}]});
    let (got, _) = run(&[("src/a.rs", a)], args).unwrap();
    assert!(
        got["src/a.rs"].contains("put(&self, b: u8, a: u8)"),
        "{}",
        got["src/a.rs"]
    );
    assert!(got["src/a.rs"].contains("self.put(2, 1);"));
    assert!(got["src/a.rs"].contains("Self::put(self, 4, 3);"));
}

/// An argument that goes with its parameter can have done something: the answer names each such place.
#[test]
fn a_removed_argument_that_does_something_is_named() {
    let a = "pub fn helper(_x: u8, _y: u8) {}\n";
    let b = "use crate::a::helper;\n\npub fn run(mut n: u8) -> Option<()> {\n    helper(next(), 1);\n    helper(now!(), 1);\n    helper(give()?, 1);\n    helper({ n += 1; n }, 1);\n    helper(n, 1);\n    Some(())\n}\n";
    let args = json!({"def": "src/a.rs:1", "edits": [{"remove": {"at": 0}}]});
    let (_, done) = run(&[("src/a.rs", a), ("src/b.rs", b)], args).unwrap();
    let said = done.text();
    for place in [
        "src/b.rs:4 `next()`",
        "src/b.rs:5 `now!()`",
        "src/b.rs:6 `give()?`",
        "src/b.rs:7 `{ n += 1; n }`",
    ] {
        assert!(said.contains(place), "no {place}: {said}");
    }
    assert!(!said.contains("src/b.rs:8 `n`"), "{said}");
}

#[test]
fn a_call_through_a_function_value_is_ambiguous() {
    let a = "pub fn helper(_x: u8) {}\n\nfn run() {\n    let f = helper;\n    f(1);\n}\n";
    let args = json!({"def": "src/a.rs:1", "edits": [{"remove": {"at": 0}}]});
    let why = run(&[("src/a.rs", a)], args).unwrap_err().to_string();
    assert!(why.contains("src/a.rs:4@"), "{why}");
    assert!(why.contains("used as a function value"), "{why}");
}

#[test]
fn an_edit_that_the_tool_cannot_prove_changes_nothing() {
    let used = "pub fn helper(x: u8) -> u8 {\n    x\n}\n";
    let traits = "pub trait T {\n    fn put(&self, x: u8);\n}\n";
    let refused =
        |file: &str, args: Value| run(&[("src/a.rs", file)], args).unwrap_err().to_string();
    let remove =
        |line: u32| json!({"def": format!("src/a.rs:{line}"), "edits": [{"remove": {"at": 0}}]});
    assert!(refused(used, remove(1)).contains("the body names `x`"));
    assert!(refused(traits, remove(2)).contains("trait"));
    let past = json!({"def": "src/a.rs:1", "edits": [{"remove": {"at": 3}}]});
    assert!(refused(used, past).contains("there is no parameter 3"));
    let broken =
        json!({"def": "src/a.rs:1", "edits": [{"add": {"at": 1, "decl": "y: (", "value": "0"}}]});
    assert!(refused(used, broken).contains("does not parse"));
}

/// The place that a signature change of a linked worktree gives to copy ends in its tag.
#[test]
fn the_place_of_an_unproven_use_of_a_worktree_ends_in_its_tag() {
    let linked = hefill::handle::Checkout::linked("0123456789ab".to_owned());
    let a = "pub fn helper(_x: u8) {}\n\nfn run() {\n    let f = helper;\n    f(1);\n}\n";
    let args = json!({"def": "src/a.rs:1", "edits": [{"remove": {"at": 0}}]});
    let why = run_at(&[("src/a.rs", a)], args, &linked)
        .map(|(all, _)| all)
        .unwrap_err()
        .to_string();
    let place = format!(
        "src/a.rs:4@{}.",
        hefill::handle::line_hash("    let f = helper;")
    );
    // the place goes on with the window around the line, and the tag is its end
    let ends = |l: &str| l.starts_with(&place) && l.contains("~0123456789ab: ");
    assert!(why.lines().any(ends), "{place}: {why}");
}

/// A handle of the function, which is more than one line, names it.
#[test]
fn a_handle_of_the_function_names_it() {
    let a = "/// Does it.\npub fn helper(x: u8) -> u8 {\n    x\n}\n";
    let def = hefill::handle::Handle::in_file("src/a.rs", Some("helper"), a, 1, 4)
        .text(&hefill::handle::Checkout::main());
    let args =
        json!({"def": def, "edits": [{"add": {"at": 0, "decl": "loud: bool", "value": "false"}}]});
    let (got, _) = run(&[("src/a.rs", a)], args).unwrap();
    assert!(
        got["src/a.rs"].contains("helper(loud: bool, x: u8)"),
        "{}",
        got["src/a.rs"]
    );
}
