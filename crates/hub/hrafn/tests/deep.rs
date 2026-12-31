//! A file that nests deeply ends no process: every walk over its tree is a loop, or has a bound where the code is not
//! ours. Each test runs on a thread with the stack of a thread of the hub (2 MiB); a walk that calls itself once per
//! level overflows it and ends the test's own process, so nextest shows it as the red of that test alone.
//!
//! test-pattern: pure (D). Texts in, an answer out; the tests' grammars parse, nothing waits.

use hrafn::Lang;
use hrafn::chunk::{BUDGET, chunk_file_refs};
use hrafn::resolve::{DefRef, Texts, add_use, move_item, remove_use};
use hrafn::structural::Pattern;
use std::collections::BTreeMap;

/// Deeper than any of the walks here reached on a 2 MiB stack.
pub(crate) const DEEP: usize = 30_000;

/// F on a thread with the stack of a thread of the hub.
pub(crate) fn hub_sized<T: Send + 'static>(
    f: impl FnOnce(&saman::Blocking) -> T + Send + 'static,
) -> T {
    let thread = saman::spawn_thread_with_stack("hub-sized", Some(2 << 20), f).unwrap();
    saman::entry(|b| saman::join(b, thread).unwrap()).unwrap()
}

/// N parentheses around `x`.
pub(crate) fn parens(n: usize) -> String {
    format!("{}x{}", "(".repeat(n), ")".repeat(n))
}

/// A `use` of `b`, N groups deep.
pub(crate) fn deep_use(n: usize) -> String {
    format!("use {}b{};\n", "a::{".repeat(n), "}".repeat(n))
}

/// The chunker's cuts inside a form over the budget, on one line: the index of a project and the outline run it.
pub(crate) fn chunks(path: &'static str, lang: Lang, text: String) -> usize {
    hub_sized(move |b| {
        chunk_file_refs(b, crate::set(b), path, lang, false, &text, BUDGET)
            .0
            .len()
    })
}

pub(crate) fn chunk_rust(n: usize) -> usize {
    chunks(
        "src/a.rs",
        Lang::RUST,
        format!("fn f(x: u8) {{ let _ = {}; }}\n", parens(n)),
    )
}

pub(crate) fn add_to_use(n: usize) -> bool {
    let text = deep_use(n);
    hub_sized(move |b| {
        add_use(b, crate::set(b), "src/a.rs", &text, "c::d")
            .unwrap()
            .is_some()
    })
}

pub(crate) fn remove_from_use(n: usize) -> Option<String> {
    let text = deep_use(n);
    hub_sized(move |b| remove_use(b, crate::set(b), "src/a.rs", &text, "b").unwrap())
}

/// A move into a file whose test module has a deep condition; the text of that file after the move.
pub(crate) fn move_before_deep_cfg(n: usize) -> bool {
    let cfg = format!(
        "#[cfg({}test{})]\nmod tests {{}}\n",
        "any(".repeat(n),
        ")".repeat(n)
    );
    let view = Texts(BTreeMap::from([
        ("src/lib.rs".to_owned(), "mod a;\nmod b;\n".to_owned()),
        ("src/a.rs".to_owned(), "pub fn moved() {}\n".to_owned()),
        ("src/b.rs".to_owned(), cfg),
    ]));
    hub_sized(move |b| {
        let def = DefRef {
            path: "src/a.rs".into(),
            name: "moved".into(),
            definer: None,
        };
        move_item(
            b,
            crate::set(b),
            &view,
            &def,
            1,
            "src/b.rs",
            &BTreeMap::new(),
        )
        .is_ok()
    })
}

/// What a deep PATTERN is answered with: none when it is taken.
pub(crate) fn pattern_of(n: usize) -> Option<String> {
    let pattern = parens(n);
    hub_sized(move |b| {
        Pattern::new(crate::set(b), Lang::RUST, &pattern, None)
            .err()
            .map(|e| e.to_string())
    })
}

/// The matches of `f($A, $A)`, whose two places are compared node by node, in a file with two deep arguments; none when
/// the file is skipped.
pub(crate) fn same_twice(n: usize) -> Option<usize> {
    let text = format!("fn g(x: u8) {{ f({0}, {0}); }}\n", parens(n));
    hub_sized(move |b| {
        let p = Pattern::new(crate::set(b), Lang::RUST, "f($A, $A)", None).unwrap();
        p.find(text.as_bytes()).ok().map(|m| m.len())
    })
}

/// The names of the inline values of a stop in a deep function.
pub(crate) fn inline_names(n: usize) -> usize {
    let text = format!("fn f(x: u8) {{\n    let _ = {};\n}}\n", parens(n));
    hub_sized(move |b| {
        let language = hrafn::structural::language(crate::set(b), Lang::RUST).unwrap();
        let mut parser = tree_sitter::Parser::new();
        parser.set_language(&language).unwrap();
        let tree = parser.parse(&text, None).unwrap();
        let lists = hrafn::inline_scan::Lists {
            functions: vec!["function_item".into()],
            loops: vec!["for_expression".into()],
            names: vec!["identifier".into()],
        };
        hrafn::inline_scan::scan(&tree, &text, 1, &lists).len()
    })
}

#[test]
fn a_deep_rust_file_is_chunked() {
    assert!(chunk_rust(DEEP) > 0);
}

#[test]
fn a_deep_lisp_file_is_chunked() {
    // fewer levels than DEEP: a Lisp form takes time with the square of its depth (230 s at 30,000 in a debug build)
    let n = DEEP / 3;
    let text = format!("(defun a () {}{})\n", "(f ".repeat(n), ")".repeat(n));
    assert!(chunks("a.el", Lang::parse("elisp"), text) > 0);
}

#[test]
fn an_import_is_added_to_a_file_with_a_deep_use() {
    assert!(add_to_use(DEEP));
}

#[test]
fn an_import_is_removed_from_a_deep_use() {
    // the one name of every group: the whole declaration goes
    assert_eq!(remove_from_use(DEEP).as_deref(), Some(""));
}

#[test]
fn an_item_moves_into_a_file_with_a_deep_cfg() {
    assert!(move_before_deep_cfg(DEEP));
}

#[test]
fn a_deep_pattern_is_refused_and_says_why() {
    let said = pattern_of(DEEP).expect("a refusal");
    assert!(said.contains("too deeply"), "{said}");
}

#[test]
fn a_pattern_that_compares_two_places_skips_a_deep_file() {
    assert_eq!(same_twice(DEEP), None);
    assert_eq!(same_twice(3), Some(1));
}

#[test]
fn a_plain_pattern_searches_a_deep_file() {
    let text = format!("fn g(x: u8) {{ h(1); let _ = {}; }}\n", parens(DEEP));
    let found = hub_sized(move |b| {
        let p = Pattern::new(crate::set(b), Lang::RUST, "h($A)", None).unwrap();
        p.find(text.as_bytes()).unwrap().len()
    });
    assert_eq!(found, 1);
}

/// The inputs that took the chunk query tens of seconds and more (task bl-rymk9): the file is read as text. Without the
/// bound on a tree's shape one of these takes longer than the test run gives.
#[test]
fn a_file_that_is_not_shaped_like_code_is_chunked_at_once() {
    for (path, lang, unit) in [
        ("a.c", "c", "("),
        ("a.c", "c", "(\n"),
        ("a.java", "java", "{"),
        ("a.sh", "shell", "("),
        ("a.py", "python", "- "),
        ("a.rs", "rust", "- "),
        ("a.ts", "typescript", "<a>"),
        ("a.el", "elisp", "("),
        ("a.rs", "rust", "a="),
    ] {
        let text = unit.repeat(40_000 / unit.len());
        assert!(chunks(path, Lang::parse(lang), text) > 0, "{path} {unit:?}");
    }
}

#[test]
fn inline_values_are_found_in_a_deep_function() {
    assert!(inline_names(DEEP) > 0);
}

/// The hub runs no grammar of these files, but the Markdown outline and the TOML tables read them.
#[test]
fn hostile_document_and_config_files_are_chunked() {
    let files = [
        ("a.md", Lang::MARKDOWN),
        ("Dockerfile", Lang::TEXT),
        ("a.json", Lang::TEXT),
        ("a.jsonl", Lang::TEXT),
        ("a.toml", Lang::TEXT),
        ("a.yaml", Lang::TEXT),
    ];
    for (path, lang) in files {
        for unit in ["[", "{", "- ", "? ", "\"", "*a "] {
            chunks(path, lang, unit.repeat(200_000 / unit.len()));
            chunks(path, lang, format!("{}\n", unit.trim_end()).repeat(100_000));
        }
    }
}
