//! `change move` over texts that the test holds.
//!
//! test-pattern: pure (D): texts, the tests' grammars parse them, nothing waits.

use super::*;
use hrafn::resolve::Texts;
use serde_json::json;
use std::sync::Arc;

fn run(files: &[(&str, &str)], args: Value) -> villa::Result<(BTreeMap<String, String>, Done)> {
    run_at(files, args, &hefill::handle::Checkout::main())
}

/// [`run`] for a call of the checkout AT.
fn run_at(
    files: &[(&str, &str)],
    args: Value,
    at: &hefill::handle::Checkout,
) -> villa::Result<(BTreeMap<String, String>, Done)> {
    let mut all: BTreeMap<String, String> = files
        .iter()
        .map(|(p, t)| ((*p).to_owned(), (*t).to_owned()))
        .collect();
    let moving = from_args(&args)?;
    let view = Texts(all.clone());
    let mut out = None;
    saman::entry(|b| {
        let set: Arc<ParserSet> = Arc::new(muninn::parse_worker::test_set(b));
        out = Some(plan(b, &set, &view, &moving, &[], at, None));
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

/// The tool reads no types: a private field or method that the old place allowed is named as not proven.
#[test]
fn a_private_member_that_the_move_can_hide_is_in_the_answer() {
    let a = "pub struct Held {\n    count: u8,\n}\n\nfn read(h: &Held) -> u8 {\n    h.count\n}\n";
    let (_, done) = run(
        &[("src/a.rs", a), ("src/b.rs", "")],
        json!({"def": "src/a.rs:1", "to": "src/b.rs"}),
    )
    .unwrap();
    let said = done.text();
    assert!(
        said.contains("not proven: `Held` has private fields"),
        "{said}"
    );
    assert!(
        said.contains("src/a.rs may read or build them (`count`)"),
        "{said}"
    );

    let a = "pub struct Held {\n    count: u8,\n}\n\npub fn read(h: &crate::a::Held) -> u8 {\n    h.count\n}\n";
    let (_, done) = run(
        &[("src/a.rs", a), ("src/b.rs", "")],
        json!({"def": "src/a.rs:5", "to": "src/b.rs"}),
    )
    .unwrap();
    let said = done.text();
    assert!(said.contains("private in src/a.rs (`count`)"), "{said}");
}

/// The answer that a move of the function at line 1 of A into `src/b.rs` is refused with.
fn refused_move(a: &str) -> String {
    run(
        &[("src/a.rs", a), ("src/b.rs", "")],
        json!({"def": "src/a.rs:1", "to": "src/b.rs"}),
    )
    .map(|(all, _)| all)
    .unwrap_err()
    .to_string()
}

#[test]
fn a_type_with_a_super_or_self_path_stops_a_move() {
    for path in ["super::Row", "self::Row"] {
        let why = refused_move(&format!("pub fn helper() -> {path} {{\n    todo!()\n}}\n"));
        assert!(why.contains("`self::` or `super::` path"), "{path}: {why}");
    }
}

#[test]
fn a_group_import_from_super_in_the_body_stops_a_move() {
    let why = refused_move("pub fn helper() {\n    use super::{a, b};\n}\n");
    assert!(why.contains("`self::` or `super::` path"), "{why}");
}

#[test]
fn a_super_path_in_a_macro_stops_a_move() {
    let why = refused_move("pub fn helper() -> String {\n    format!(\"{}\", super::x())\n}\n");
    assert!(why.contains("`self::` or `super::` path"), "{why}");
}

/// `pub(super)` and `pub(in …)` mean another set of modules at the new place.
#[test]
fn a_member_whose_visibility_names_a_place_is_in_the_answer() {
    for vis in ["pub(super)", "pub(in crate::a)"] {
        let a = format!(
            "pub struct Held {{\n    {vis} count: u8,\n}}\n\npub fn read(h: &crate::a::Held) -> u8 {{\n    h.count\n}}\n"
        );
        let (_, done) = run(
            &[("src/a.rs", &a), ("src/b.rs", "")],
            json!({"def": "src/a.rs:5", "to": "src/b.rs"}),
        )
        .unwrap();
        let said = done.text();
        assert!(
            said.contains("private in src/a.rs (`count`)"),
            "{vis}: {said}"
        );

        let a = format!(
            "pub struct S;\nimpl S {{\n    {vis} fn low(&self) {{}}\n}}\n\npub fn call(s: &crate::a::S) {{\n    s.low();\n}}\n"
        );
        let (_, done) = run(
            &[("src/a.rs", &a), ("src/b.rs", "")],
            json!({"def": "src/a.rs:6", "to": "src/b.rs"}),
        )
        .unwrap();
        let said = done.text();
        assert!(
            said.contains("private in src/a.rs (`low`)"),
            "{vis}: {said}"
        );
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

#[test]
fn a_use_in_another_crate_stops_a_move() {
    let why = run(
        &[
            ("a/Cargo.toml", "[package]\nname = \"one\"\n"),
            ("a/src/a.rs", "pub fn helper() {}\n"),
            ("a/src/b.rs", ""),
            (
                "b/Cargo.toml",
                "[package]\nname = \"two\"\n[dependencies]\none = { path = \"../a\" }\n",
            ),
            ("b/src/lib.rs", "fn go() {\n    one::a::helper();\n}\n"),
        ],
        json!({"def": "a/src/a.rs:1", "to": "a/src/b.rs"}),
    )
    .unwrap_err()
    .to_string();
    assert!(why.contains("b/src/lib.rs is of another crate"), "{why}");
}

#[test]
fn an_item_with_a_super_path_stays_where_it_is() {
    let a = "pub fn helper() {\n    super::other();\n}\n";
    let why = run(
        &[("src/a.rs", a), ("src/b.rs", "")],
        json!({"def": "src/a.rs:1", "to": "src/b.rs"}),
    )
    .unwrap_err()
    .to_string();
    assert!(why.contains("`self::` or `super::` path"), "{why}");
}

/// The place that a move of a linked worktree gives to copy ends in its tag.
#[test]
fn the_place_of_an_unproven_use_of_a_worktree_ends_in_its_tag() {
    let linked = hefill::handle::Checkout::linked("0123456789ab".to_owned());
    let files = [
        ("src/a.rs", "pub fn helper() {}\n"),
        ("src/b.rs", "pub fn other() {}\n"),
        (
            "src/c.rs",
            "use crate::a::helper;\n\nfn go() {\n    debug!(helper);\n}\n",
        ),
    ];
    let why = run_at(
        &files,
        json!({"def": "src/a.rs:1", "to": "src/b.rs"}),
        &linked,
    )
    .map(|(all, _)| all)
    .unwrap_err()
    .to_string();
    let place = format!(
        "src/c.rs:4@{}.",
        hefill::handle::line_hash("    debug!(helper);")
    );
    // the place goes on with the window around the line, and the tag is its end
    let ends = |l: &str| l.starts_with(&place) && l.contains("~0123456789ab: ");
    assert!(why.lines().any(ends), "{place}: {why}");
}

/// Clippy refuses an item after an inline test module (`items_after_test_module`), so the item goes before it.
#[test]
fn a_moved_item_goes_before_the_inline_test_module() {
    let tests = "/// Rows.\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn row() {}\n}\n";
    let b = format!("pub fn other() {{}}\n\n{tests}");
    let (got, _) = run(
        &[
            ("src/a.rs", "pub fn helper() {}\n"),
            ("src/b.rs", b.as_str()),
        ],
        json!({"def": "src/a.rs:1", "to": "src/b.rs"}),
    )
    .unwrap();
    assert_eq!(
        got["src/b.rs"],
        format!("pub fn other() {{}}\n\npub fn helper() {{}}\n\n{tests}")
    );
}

/// A test module under `cfg(all(test, …))` is one too.
#[test]
fn a_moved_item_goes_before_a_test_module_of_one_platform() {
    let tests = "#[cfg(all(test, unix))]\nmod tests {\n    #[test]\n    fn row() {}\n}\n";
    let b = format!("pub fn other() {{}}\n\n{tests}");
    let (got, _) = run(
        &[
            ("src/a.rs", "pub fn helper() {}\n"),
            ("src/b.rs", b.as_str()),
        ],
        json!({"def": "src/a.rs:1", "to": "src/b.rs"}),
    )
    .unwrap();
    assert_eq!(
        got["src/b.rs"],
        format!("pub fn other() {{}}\n\npub fn helper() {{}}\n\n{tests}")
    );
}

/// The condition is read from the attribute, not from its words: `test` under `all` or `any` marks a test module, under
/// `not` it does not.
#[test]
fn a_test_module_is_known_by_its_condition() {
    for (cfg, is_tests) in [
        ("all(unix, test)", true),
        ("any(test, feature = \"x\")", true),
        ("not(test)", false),
    ] {
        let module = format!("#[cfg({cfg})]\nmod m {{\n    fn f() {{}}\n}}\n");
        let b = format!("pub fn other() {{}}\n\n{module}");
        let (got, _) = run(
            &[
                ("src/a.rs", "pub fn helper() {}\n"),
                ("src/b.rs", b.as_str()),
            ],
            json!({"def": "src/a.rs:1", "to": "src/b.rs"}),
        )
        .unwrap();
        let before = got["src/b.rs"].find("fn helper") < got["src/b.rs"].find("mod m");
        assert_eq!(before, is_tests, "{cfg}: {}", got["src/b.rs"]);
    }
}

/// A handle of the item, which is more than one line, names it.
#[test]
fn a_handle_of_the_item_names_it() {
    let a = "/// Does it.\npub fn helper() {}\n";
    let def = hefill::handle::Handle::in_file("src/a.rs", Some("helper"), a, 1, 2)
        .text(&hefill::handle::Checkout::main());
    let (got, _) = run(
        &[("src/a.rs", a), ("src/b.rs", "")],
        json!({"def": def, "to": "src/b.rs"}),
    )
    .unwrap();
    assert!(got["src/b.rs"].contains("fn helper"), "{}", got["src/b.rs"]);
}
