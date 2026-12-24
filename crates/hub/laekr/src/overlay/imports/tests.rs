//! `change imports` over texts that the test holds.
//!
//! test-pattern: pure (D): texts, the tests' grammars parse them, nothing waits.

use super::*;
use hrafn::resolve::Texts;
use serde_json::json;
use std::sync::Arc;

/// The texts after ARGS over FILES, with the answer; PRUNED are the files that the overlay has changed.
fn run(
    files: &[(&str, &str)],
    args: Value,
    pruned: &[&str],
) -> villa::Result<(BTreeMap<String, String>, Imported)> {
    let mut all: BTreeMap<String, String> = files
        .iter()
        .map(|(p, t)| ((*p).to_owned(), (*t).to_owned()))
        .collect();
    let imports = from_args(&args)?;
    let pruned = pruned.iter().map(|p| (*p).to_owned()).collect();
    let view = Texts(all.clone());
    let mut out = None;
    saman::entry(|b| {
        let set: Arc<ParserSet> = Arc::new(muninn::parse_worker::test_set(b));
        out = Some(plan(b, &set, &view, &imports, &pruned));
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
fn prune_removes_only_unused_imports_in_changed_files() {
    let a = "use std::fmt::Write;\nuse std::mem::{swap, take};\n\nfn f(x: &mut u8) {\n    take(x);\n}\n";
    let b = "use std::mem::swap;\n";
    let (got, done) = run(
        &[("a.rs", a), ("b.rs", b)],
        json!({"prune": true}),
        &["a.rs"],
    )
    .unwrap();
    assert_eq!(
        got["a.rs"],
        "use std::fmt::Write;\nuse std::mem::take;\n\nfn f(x: &mut u8) {\n    take(x);\n}\n"
    );
    assert_eq!(got["b.rs"], b);
    assert_eq!(done.kept, ["a.rs:1 `Write`"]);
    assert!(
        done.text()
            .contains("a.rs: removed std::mem::swap (unused)")
    );
}

#[test]
fn removes_and_adds_go_in_as_one_edit_or_not_at_all() {
    let a = "use a::X;\nfn f() {}";
    let args = json!({
        "remove": [{"path": "a.rs", "item": "a::X"}],
        "add": [{"path": "a.rs", "item": "b::Y"}],
    });
    let (got, done) = run(&[("a.rs", a)], args, &[]).unwrap();
    assert_eq!(got["a.rs"], "use b::Y;\nfn f() {}");
    assert_eq!(done.files["a.rs"], ["removed a::X", "added b::Y"]);

    let missing = json!({
        "add": [{"path": "a.rs", "item": "b::Y"}],
        "remove": [{"path": "a.rs", "item": "a::Z"}],
    });
    let why = run(&[("a.rs", a)], missing, &[]).unwrap_err().to_string();
    assert!(why.contains("no `use` brings `a::Z`"), "{why}");
    let why = run(&[("a.rs", a)], json!({}), &[]).unwrap_err().to_string();
    assert!(why.contains("give `add`"), "{why}");
}
