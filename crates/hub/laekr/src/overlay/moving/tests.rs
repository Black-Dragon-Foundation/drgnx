//! `change move` over texts that the test holds.
//!
//! test-pattern: pure (D): texts, the tests' grammars parse them, nothing waits.

use super::*;
use hrafn::resolve::Texts;
use serde_json::json;
use std::sync::Arc;

fn run(files: &[(&str, &str)], args: Value) -> villa::Result<(BTreeMap<String, String>, Done)> {
    let mut all: BTreeMap<String, String> = files
        .iter()
        .map(|(p, t)| ((*p).to_owned(), (*t).to_owned()))
        .collect();
    let moving = from_args(&args)?;
    let view = Texts(all.clone());
    let mut out = None;
    saman::entry(|b| {
        let set: Arc<ParserSet> = Arc::new(muninn::parse_worker::test_set(b));
        out = Some(plan(b, &set, &view, &moving, &[]));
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
fn a_moved_function_takes_its_imports_and_its_users_follow() {
    let a = "use std::mem::take;\nuse std::mem::swap;\n\n/// Doc.\nfn helper(x: &mut u8) -> u8 {\n    take(x)\n}\n\nfn run(x: &mut u8, y: &mut u8) {\n    swap(x, y);\n    helper(x);\n}\n";
    let b = "pub fn other() {}\n";
    let c = "use crate::a::helper;\n\nfn go(x: &mut u8) {\n    helper(x);\n    crate::a::helper(x);\n}\n";
    let (got, done) = run(
        &[("src/a.rs", a), ("src/b.rs", b), ("src/c.rs", c)],
        json!({"def": "src/a.rs:5", "to": "src/b.rs"}),
    )
    .unwrap();
    assert_eq!(
        got["src/a.rs"],
        "use std::mem::swap;\nuse crate::b::helper;\n\nfn run(x: &mut u8, y: &mut u8) {\n    swap(x, y);\n    helper(x);\n}\n"
    );
    assert_eq!(
        got["src/b.rs"],
        "use std::mem::take;\npub fn other() {}\n\n/// Doc.\npub(crate) fn helper(x: &mut u8) -> u8 {\n    take(x)\n}\n"
    );
    assert_eq!(
        got["src/c.rs"],
        "use crate::b::helper;\n\nfn go(x: &mut u8) {\n    helper(x);\n    crate::b::helper(x);\n}\n"
    );
    assert_eq!(done.files.len(), 3);
}

#[test]
fn a_move_into_a_module_that_has_the_name_is_refused() {
    let a = "pub fn helper() {}\n";
    let args = json!({"def": "src/a.rs:1", "to": "src/b.rs"});
    for b in ["fn helper() {}\n", "use other::helper;\n"] {
        let why = run(&[("src/a.rs", a), ("src/b.rs", b)], args.clone())
            .unwrap_err()
            .to_string();
        assert!(why.contains("src/b.rs has a `helper`"), "{why}");
    }
}

#[test]
fn a_move_that_would_lose_sight_of_a_private_name_is_refused() {
    let a = "fn low() {}\n\npub fn helper() {\n    low();\n}\n";
    let why = run(
        &[("src/a.rs", a), ("src/b.rs", "")],
        json!({"def": "src/a.rs:3", "to": "src/b.rs"}),
    )
    .unwrap_err()
    .to_string();
    assert!(why.contains("`low`, which is private"), "{why}");
}
