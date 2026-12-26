//! `tx check`: the problems of the changed lines only, the unresolved names, the file with no grammar, the token and the
//! size of the verdict.
//!
//! test-pattern: pure (D). Texts in, a verdict out; the tests' grammars parse, nothing waits.

use super::*;
use hrafn::resolve::Texts;

const ONE: &str = "fn a() {}\n";
const TWO: &str = "fn a() {}\nfn b() {}\n";
const THREE: &str = "fn a() {}\nfn c() {}\n";

fn changed(path: &str, before: Option<&str>, after: Option<&str>) -> Changed {
    Changed {
        path: path.to_owned(),
        before: before.map(str::to_owned),
        after: after.map(str::to_owned),
    }
}

fn run(files: &[Changed]) -> Verdict {
    run_with(files, Commands::default())
}

fn run_with(files: &[Changed], commands: Commands) -> Verdict {
    saman::entry(|b| {
        let set = muninn::parse_worker::test_set(b);
        let view = Texts(
            files
                .iter()
                .filter_map(|c| Some((c.path.clone(), c.after.clone()?)))
                .collect(),
        );
        check(b, &set, &view, files, &commands).unwrap()
    })
    .unwrap()
}

/// The verdict of a change of the one file PATH from BEFORE to AFTER.
fn one(path: &str, before: &str, after: &str) -> Verdict {
    run(&[changed(path, Some(before), Some(after))])
}

/// A file with a fault on line 2 that was there before the change, and one on line 9 that the change made: only the
/// second is in the verdict.
#[test]
fn check_reports_a_parse_error_on_a_changed_line_only() {
    let before = "fn a() {\n    let x = ;\n}\n\nfn b() {}\n\nfn c() {}\n\nfn d() {}\n";
    let after = "fn a() {\n    let x = ;\n}\n\nfn b() {}\n\nfn c() {}\n\nfn d( {}\n";
    let v = one("src/a.rs", before, after);
    let want = Problem::Parse {
        path: "src/a.rs".into(),
        line: 9,
    };
    assert_eq!(v.problems, [want], "{v:?}");
}

#[test]
fn check_reports_a_name_that_does_not_resolve() {
    let before = "fn run() {\n    helper();\n}\n\nfn helper() {}\n";
    let after = "fn run() {\n    helper();\n    missing_fn();\n}\n\nfn helper() {}\n";
    let v = one("src/a.rs", before, after);
    let want = Problem::Unresolved {
        path: "src/a.rs".into(),
        line: 3,
        name: "missing_fn".into(),
    };
    assert_eq!(v.problems, [want], "{v:?}");
}

/// A `.jsonl` file has no grammar: it is named in the verdict, it has no problem by parse, and its text is in the token.
#[test]
fn a_file_with_no_grammar_is_checked_by_lines_and_named_in_the_verdict() {
    let v = one("data.jsonl", "{\"a\":1}\n", "{\"a\":2}\n{\"b\":3}\n");
    assert_eq!(v.no_parser, ["data.jsonl"], "{v:?}");
    assert!(v.problems.is_empty(), "{v:?}");
    assert!(!v.token.is_empty(), "{v:?}");
    let t = v.text();
    assert!(t.contains("no parser: data.jsonl"), "{t}");
}

/// Too many names to list are a count, and the verdict says which op names them.
#[test]
fn a_long_list_of_files_is_a_count_and_says_where_the_names_are() {
    let files: Vec<Changed> = (0..60)
        .map(|i| {
            let path = format!("data/a_rather_long_file_name_{i}.jsonl");
            changed(&path, Some("{}\n"), Some("{\"a\":1}\n"))
        })
        .collect();
    let t = run(&files).text();
    assert!(
        t.contains("checked: 60 files (`tx status` names them)"),
        "{t}"
    );
}

/// The token is the overlay's hash of the texts that the check saw, a deleted file as no text.
#[test]
fn the_token_is_the_overlay_hash() {
    let files = [
        changed("src/a.rs", Some(ONE), Some(TWO)),
        changed("src/gone.rs", Some("fn g() {}\n"), None),
    ];
    let v = run(&files);
    let want = BTreeMap::from([
        ("src/a.rs".to_owned(), Some(TWO.to_owned())),
        ("src/gone.rs".to_owned(), None),
    ]);
    assert_eq!(v.token, spor::overlay::overlay_hash(&want));
    assert_eq!(v.token, spor::overlay::overlay_hash(&texts_of(&files)));
    // another text is another token
    let other = one("src/a.rs", ONE, THREE);
    assert_ne!(other.token, v.token);
}

/// A command with no setting says so in the verdict, and the verdict is not clean by silence.
#[test]
fn a_check_with_no_format_or_rule_command_says_not_set() {
    let v = one("src/a.rs", ONE, TWO);
    assert_eq!(v.not_set, ["format-command", "file-rules-command"], "{v:?}");
    let t = v.text();
    assert!(t.contains("format-command: not set"), "{t}");
    assert!(t.contains("file-rules-command: not set"), "{t}");
}

/// A set format command runs over the changed file's text: a text it would change is a problem on the changed line, and the
/// verdict no longer says `not set` for it.
#[test]
fn a_set_format_command_runs_and_its_difference_is_a_problem() {
    let files = [changed("src/a.rs", Some(ONE), Some(TWO))];
    let v = run_with(
        &files,
        Commands {
            // the stand-in formatter: it upper-cases the text (the path comes last, as `"$@"`, and it takes none)
            format: Some("f() { tr a-z A-Z; }; f".to_owned()),
            ..Commands::default()
        },
    );
    let formatted = |p: &Problem| matches!(p, Problem::Format { path, .. } if path == "src/a.rs");
    assert!(v.problems.iter().any(formatted), "{v:?}");
    assert_eq!(v.not_set, ["file-rules-command"], "{v:?}");
    // a formatter that leaves the text as it is gives no problem
    let same = run_with(
        &files,
        Commands {
            format: Some("f() { cat; }; f".to_owned()),
            ..Commands::default()
        },
    );
    assert!(same.problems.is_empty(), "{same:?}");
}

/// The failure of the rules command is in the verdict, line by line; a command that does not end well is never a pass.
#[test]
fn a_failing_rules_command_puts_what_it_said_in_the_verdict() {
    let files = [changed("src/a.rs", Some(ONE), Some(TWO))];
    let v = run_with(
        &files,
        Commands {
            rules: Some("echo 'no fn b here' >&2; exit 1; true".to_owned()),
            ..Commands::default()
        },
    );
    let want = Problem::Rule {
        path: "src/a.rs".into(),
        line: 1,
        rule: "no fn b here".into(),
    };
    assert!(v.problems.contains(&want), "{v:?}");
    let t = v.text();
    assert!(t.contains("src/a.rs:1: rule no fn b here"), "{t}");
    // a command with no output that fails is a problem too
    let silent = run_with(
        &files,
        Commands {
            rules: Some("exit 3; true".to_owned()),
            ..Commands::default()
        },
    );
    assert_eq!(silent.problems.len(), 1, "{silent:?}");
}

/// A file with many faults gives a verdict of at most 2 KB, which ends with the count of the problems it left out.
#[test]
fn the_verdict_is_at_most_2_kb_and_ends_with_a_count() {
    let mut after = String::from("fn run() {\n");
    for i in 0..200 {
        after.push_str(&format!("    missing_{i}();\n"));
    }
    after.push_str("}\n");
    let v = one("src/a.rs", "fn run() {\n}\n", &after);
    assert_eq!(v.problems.len(), 200, "{}", v.problems.len());
    let text = v.text();
    assert!(text.len() <= VERDICT_MAX, "{}", text.len());
    let last = text.lines().last().unwrap_or_default();
    assert!(last.contains("more problems"), "{last}");
}

/// A file with unsaved text in the editor is named above the problems.
#[test]
fn the_verdict_names_the_files_with_unsaved_text() {
    let v = Verdict {
        files: vec!["a.rs".to_owned(), "b.rs".to_owned()],
        token: "t".to_owned(),
        problems: Vec::new(),
        no_parser: Vec::new(),
        not_set: Vec::new(),
        unsaved: vec!["a.rs".to_owned(), "b.rs".to_owned()],
    };
    assert_eq!(
        v.text(),
        "token: t\nchecked: a.rs, b.rs\nunsaved in the editor: a.rs, b.rs (tx commit writes nothing while it is so)\nno problems\n"
    );
}
