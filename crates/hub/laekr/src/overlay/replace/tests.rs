//! `change replace`: which matches of the named places change.
//!
//! test-pattern: pure (P), with the real grammars for the pattern rows.

const MAIN: hefill::handle::Checkout = hefill::handle::Checkout::main();

use super::*;
use serde_json::json;
use std::sync::Arc;

fn set() -> Arc<ParserSet> {
    let mut out = None;
    saman::entry(|b| out = Some(Arc::new(muninn::parse_worker::test_set(b)))).unwrap();
    out.unwrap()
}

/// [`plan`] with a token of this thread.
fn planned(
    texts: &BTreeMap<String, String>,
    replace: &Replace,
    set: &ParserSet,
    seen: &[Sent],
    checkout: &hefill::handle::Checkout,
) -> villa::Result<(Vec<Change>, Replaced)> {
    saman::entry(|b| plan(b, texts, replace, set, seen, checkout)).expect("a thread of a test")
}

/// The texts after ARGS over FILES, and the answer; SEEN is what the session read.
fn run_seen(
    files: &[(&str, &str)],
    args: Value,
    seen: &[Sent],
) -> villa::Result<(BTreeMap<String, String>, Replaced)> {
    let mut all: BTreeMap<String, String> = files
        .iter()
        .map(|(p, t)| ((*p).to_owned(), (*t).to_owned()))
        .collect();
    let (changes, replaced) = planned(&all, &from_args(&args)?, &set(), seen, &MAIN)?;
    let out = hefill::apply::apply(&mut all, &changes, &|_| None);
    assert!(
        out.iter()
            .all(|o| matches!(o, hefill::apply::Outcome::In { .. })),
        "{out:?}"
    );
    Ok((all, replaced))
}

fn run(files: &[(&str, &str)], args: Value) -> villa::Result<(BTreeMap<String, String>, Replaced)> {
    run_seen(files, args, &[])
}

fn refused(files: &[(&str, &str)], args: Value) -> String {
    run(files, args).unwrap_err().to_string()
}

/// The short answer counts each file and says where the word still stands; only the long one shows the lines.
#[test]
fn the_short_answer_counts_each_file_and_says_where_the_word_still_stands() {
    let files = [("a.rs", "let old = 1;\nlet bold = old;\nold();\n")];
    let args = json!({"handles": ["a.rs:1"], "old": "old", "new": "new", "word": true});
    let (_, done) = run(&files, args).unwrap();
    assert_eq!(
        done.counts_text(),
        "replaced 1 matches in 1 files (in your overlay): a.rs 1\nthe old text still stands, not changed: a.rs:2, a.rs:3\n"
    );
    assert!(done.text().contains("a.rs:1 -"), "{}", done.text());
}

/// Without `word`, a match that cuts a longer name is said with its place: the counts alone would hide it.
#[test]
fn a_match_inside_a_longer_name_is_said_with_its_line() {
    let files = [("a.rs", "let target = 1;\nlet x = get(target);\n")];
    let args = json!({"handles": ["a.rs:all"], "old": "get", "new": "fetch"});
    let (_, done) = run(&files, args).unwrap();
    let said = done.counts_text();
    assert!(
        said.contains("2 of them inside a longer name: a.rs:1, a.rs:2"),
        "{said}"
    );
}

/// A glob place is each file that it matches: a file with no match is no error, a file outside it is not touched, and a
/// file that the list also names by its path keeps that entry alone.
#[test]
fn a_glob_names_each_matching_file_and_no_other() {
    let files = [
        ("src/a.rs", "old\nold\n"),
        ("src/b.rs", "none\n"),
        ("src/c.rs", "old\nold\n"),
        ("notes.txt", "old\n"),
    ];
    let listed: Vec<String> = files.iter().map(|(p, _)| (*p).to_owned()).collect();
    let args = json!({"handles": ["src/*.rs:all", "src/c.rs:2"], "old": "old", "new": "n"});
    let replace = expand(from_args(&args).unwrap(), &listed).unwrap();
    let mut all: BTreeMap<String, String> = files
        .iter()
        .map(|(p, t)| ((*p).to_owned(), (*t).to_owned()))
        .collect();
    let (changes, done) = planned(&all, &replace, &set(), &[], &MAIN).unwrap();
    hefill::apply::apply(&mut all, &changes, &|_| None);
    assert_eq!(all["src/a.rs"], "n\nn\n");
    assert_eq!(all["src/c.rs"], "old\nn\n");
    assert_eq!(all["notes.txt"], "old\n");
    assert_eq!(done.unmatched, Vec::<String>::new());
}

#[test]
fn a_glob_with_no_file_too_many_files_or_lines_is_refused() {
    let args = |place: &str| json!({"handles": [place], "old": "a", "new": "b"});
    let why = |place: &str, files: &[String]| {
        expand(from_args(&args(place)).unwrap(), files)
            .unwrap_err()
            .to_string()
    };
    assert!(why("*.go:all", &["a.rs".to_owned()]).contains("no file matches"));
    let many: Vec<String> = (0..=GLOB_FILES).map(|i| format!("f{i}.rs")).collect();
    assert!(why("*.rs:all", &many).contains("make them narrower"));
    let lines = from_args(&args("*.rs:3")).unwrap_err().to_string();
    assert!(lines.contains("a glob names whole files"), "{lines}");
}

#[test]
fn a_literal_replace_changes_the_named_places_and_no_other() {
    let a = "old_name();\nkeep old_name\nold_name_2(old_name, old_name);\n";
    let (got, r) = run(
        &[("a.rs", a), ("b.rs", "old_name\n")],
        json!({"handles": ["a.rs:1", "a.rs:3", "a.rs:3"], "old": "old_name", "new": "n", "word": true}),
    )
    .unwrap();
    assert_eq!(got["a.rs"], "n();\nkeep old_name\nold_name_2(n, n);\n");
    assert_eq!(got["b.rs"], "old_name\n");
    assert_eq!(r.files, BTreeMap::from([("a.rs".to_owned(), 3)]));
}

/// Each place is resolved on the text before the call: a change that adds lines does not move the next place.
#[test]
fn a_change_that_adds_lines_does_not_move_the_next_place() {
    let (got, r) = run(
        &[("a.rs", "one(x);\nkeep\none(y);\n")],
        json!({"handles": ["a.rs:1", "a.rs:3"], "old": "one(", "new": "// two\ntwo("}),
    )
    .unwrap();
    assert_eq!(got["a.rs"], "// two\ntwo(x);\nkeep\n// two\ntwo(y);\n");
    assert_eq!(r.files["a.rs"], 2);
}

#[test]
fn places_that_share_a_line_are_refused() {
    let e = refused(
        &[("a.rs", "x\nx\nx\n")],
        json!({"handles": ["a.rs:1-2", "a.rs:2-3"], "old": "x", "new": "y"}),
    );
    assert!(e.contains("a.rs:1-2") && e.contains("a.rs:2-3"), "{e}");
}

#[test]
fn a_long_place_is_refused_and_the_whole_file_needs_its_word() {
    let e = refused(
        &[("a.rs", "x\n")],
        json!({"handles": ["a.rs:1-51"], "old": "x", "new": "y"}),
    );
    assert!(e.contains("a.rs:all"), "{e}");
    let (got, r) = run(
        &[("a.rs", "x\nz\nx\n")],
        json!({"handles": ["a.rs:all"], "old": "x", "new": "y"}),
    )
    .unwrap();
    assert_eq!(got["a.rs"], "y\nz\ny\n");
    assert_eq!(r.files["a.rs"], 2);
}

/// One place without a match stops them all, unless the call says `partial`.
#[test]
fn a_place_with_no_match_changes_nothing_unless_partial() {
    let files = [("a.rs", "old\nnew\n")];
    let e = refused(
        &files,
        json!({"handles": ["a.rs:1", "a.rs:2"], "old": "old", "new": "n"}),
    );
    assert!(e.contains("no match") && e.contains("a.rs:2"), "{e}");
    let (got, r) = run(
        &files,
        json!({"handles": ["a.rs:1", "a.rs:2"], "old": "old", "new": "n", "partial": true}),
    )
    .unwrap();
    assert_eq!(got["a.rs"], "n\nnew\n");
    assert_eq!(r.unmatched, ["a.rs:2"]);
    let e = refused(
        &files,
        json!({"handles": ["a.rs:2"], "old": "old", "new": "n", "partial": true}),
    );
    assert!(e.contains("no match"), "{e}");
}

#[test]
fn a_file_with_no_newline_at_its_end_keeps_that() {
    let (got, _) = run(
        &[("a.rs", "x\nold")],
        json!({"handles": ["a.rs:2"], "old": "old", "new": "new"}),
    )
    .unwrap();
    assert_eq!(got["a.rs"], "x\nnew");
}

#[test]
fn a_handle_of_other_text_or_a_place_outside_the_file_changes_nothing() {
    let h = Handle::of("a.rs", None, "old\n", 1, 1).text(&MAIN);
    let e = refused(
        &[("a.rs", "changed old\n")],
        json!({"handles": [h], "old": "old", "new": "new"}),
    );
    assert!(e.contains("a.rs:1"), "{e}");
    let e = refused(
        &[("a.rs", "old\n")],
        json!({"handles": ["a.rs:9"], "old": "old", "new": "new"}),
    );
    assert!(e.contains("a.rs:9"), "{e}");
}

/// The session read other text at the line that a place names: the place may be an old line number. A handle of the text
/// now is still proof.
#[test]
fn a_place_that_the_session_read_with_other_text_is_refused() {
    let was = "a\nold one\nz\n";
    let seen = [Sent {
        handle: Handle::of("a.rs", None, was, 1, 3),
        call: 1,
        text: Some(was.to_owned()),
    }];
    let files = [("a.rs", "old moved\nold here\nz\n")];
    let e = run_seen(
        &files,
        json!({"handles": ["a.rs:2"], "old": "old", "new": "n"}),
        &seen,
    )
    .unwrap_err()
    .to_string();
    assert!(e.contains("a.rs:2") && e.contains("read"), "{e}");
    let h = Handle::of("a.rs", None, "old here\n", 2, 2).text(&MAIN);
    let (got, _) = run_seen(
        &files,
        json!({"handles": [h], "old": "old", "new": "n"}),
        &seen,
    )
    .unwrap();
    assert_eq!(got["a.rs"], "old moved\nn here\nz\n");
    // a line that reads as the session saw it: allowed, and the file is named as changed
    let (_, r) = run_seen(
        &[("a.rs", "a changed\nold one\nz\n")],
        json!({"handles": ["a.rs:2"], "old": "old", "new": "n"}),
        &seen,
    )
    .unwrap();
    assert!(r.changed_since_read.contains("a.rs"), "{r:?}");
}

#[test]
fn a_pattern_replace_changes_every_match_in_scope_and_none_outside() {
    let a = "fn f() {\n    log(a);\n    log(\n        b,\n    );\n    log(c);\n}\n";
    let (got, r) = run(
        &[("a.rs", a)],
        json!({"handles": ["a.rs:2", "a.rs:3"], "pattern": "log($A)", "rewrite": "trace($A)"}),
    )
    .unwrap();
    assert_eq!(
        got["a.rs"],
        "fn f() {\n    trace(a);\n    trace(b);\n    log(c);\n}\n"
    );
    assert_eq!(r.files, BTreeMap::from([("a.rs".to_owned(), 2)]));
}

#[test]
fn a_pattern_with_no_grammar_is_refused_with_the_language() {
    let e = refused(
        &[("a.txt", "log(a)\n")],
        json!({"handles": ["a.txt:1"], "pattern": "log($A)", "rewrite": "t($A)"}),
    );
    assert!(e.contains("a.txt"), "{e}");
    assert!(e.to_lowercase().contains("grammar"), "{e}");
}

/// The answer shows the changed lines before and after, and no other line of the file.
#[test]
fn the_answer_shows_each_changed_line_and_no_other() {
    let (_, r) = run(
        &[("a.rs", "secret_value = 1;\n    let v = old;\n")],
        json!({"handles": ["a.rs:2"], "old": "old", "new": "new"}),
    )
    .unwrap();
    let text = r.text();
    assert!(text.contains("replaced 1 matches in 1 files"), "{text}");
    assert!(
        text.contains("a.rs:2 -let v = old; +let v = new;"),
        "{text}"
    );
    assert!(!text.contains("secret_value"), "{text}");
}

/// `PATH:LINE@HASH` is what a search shows: the hash of the line without its line end. When the line still has it, the
/// place is taken, whatever the session read before (the search is newer).
#[test]
fn a_place_with_the_hash_of_the_shown_line_is_taken() {
    let was = "x\nsomething else\n";
    let seen = [Sent {
        handle: Handle::of("a.rs", None, was, 1, 2),
        call: 1,
        text: Some(was.to_owned()),
    }];
    let (got, _) = run_seen(
        &[
            ("a.rs", "x\nold_name();\n"),
            ("p@1/b.rs", "old_name();\r\n"),
        ],
        json!({"handles": ["a.rs:2@356d22", "p@1/b.rs:1@356d22"], "old": "old_name", "new": "n"}),
        &seen,
    )
    .unwrap();
    assert_eq!(got["a.rs"], "x\nn();\n");
    assert_eq!(got["p@1/b.rs"], "n();\r\n");
}

/// A handle whose place is in doubt is answered with the handle of the other place and with its lines.
#[test]
fn a_place_that_is_not_certain_is_named_with_its_lines() {
    let was = "a\nb\nc\nX\nd\ne\nf\n";
    let now = format!("top\n{was}X\n");
    let h = Handle::in_file("a.rs", None, was, 4, 4);
    let e = refused(
        &[("a.rs", now.as_str())],
        json!({"handles": [h.text(&MAIN)], "old": "X", "new": "n"}),
    );
    assert!(e.contains("H:a.rs:5-5@"), "{e}");
    assert!(
        e.lines().any(|l| l.ends_with('X') && l.contains('5')),
        "{e}"
    );
}

/// The lines moved after the search and the same word stands at the named line: the hash does not agree.
#[test]
fn a_place_whose_line_moved_is_refused_and_says_search_again() {
    let files = [("a.rs", "    old_name();\nold_name();\n")];
    let e = refused(
        &files,
        json!({"handles": ["a.rs:1@356d22"], "old": "old_name", "new": "n"}),
    );
    assert!(e.contains("a.rs:1") && e.contains("search again"), "{e}");
    let e = refused(
        &files,
        json!({"handles": ["a.rs:2@35"], "old": "old_name", "new": "n"}),
    );
    assert!(e.contains("not a handle or a place"), "{e}");
}

/// The handle that a refusal of a linked worktree gives to copy ends in its tag.
#[test]
fn the_handle_of_the_other_place_in_a_worktree_ends_in_its_tag() {
    let linked = hefill::handle::Checkout::linked("0123456789ab".to_owned());
    let was = "a\nb\nc\nX\nd\ne\nf\n";
    let now = format!("top\n{was}X\n");
    let h = Handle::in_file("a.rs", None, was, 4, 4);
    let args = json!({"handles": [h.text(&MAIN)], "old": "X", "new": "n"});
    let all = BTreeMap::from([("a.rs".to_owned(), now)]);
    let why = planned(&all, &from_args(&args).unwrap(), &set(), &[], &linked)
        .map(|(changes, _)| changes)
        .unwrap_err()
        .to_string();
    let given = why.split("H:a.rs:5-5@").nth(1).unwrap_or_default();
    let given = given.split(". ").next().unwrap_or_default();
    assert!(given.ends_with("~0123456789ab"), "{why}");
}
