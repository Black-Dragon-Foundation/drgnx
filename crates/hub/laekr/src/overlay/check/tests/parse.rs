//! `tx check` answers honestly about parse errors: a fault anywhere in a changed file is reported, a fault that was there
//! before says so, and a file that no parser read is "not checked", never "no problems".
//!
//! test-pattern: pure (D). Texts in, a verdict out; the tests' grammars parse, nothing waits.

use super::*;

/// A valid Rust file: a brace pair at its start, in its middle, at its end and in a macro.
const RUST: &str = r#"mod first {
    pub fn a() {}
}

macro_rules! pair {
    ($($x:ident),*) => {
        $(let $x = 1;)*
    };
}

struct Middle {
    n: u32,
}

impl Middle {
    fn get(&self) -> u32 {
        self.n
    }

    fn set(&mut self, n: u32) {
        if n > 0 {
            self.n = n;
        }
    }
}

fn filler_one() {}

fn filler_two() {}

fn last() {
    pair!(a, b);
    let v = vec![a, b];
    assert_eq!(v, vec![1, 1], "{}", v.len());
}
"#;

fn says_no_problems(t: &str) -> bool {
    t.lines().any(|l| l == "no problems")
}

fn reports_a_new_parse_error(t: &str) -> bool {
    t.lines()
        .any(|l| l.contains(": parse error") && !l.ends_with("(there before this change)"))
}

/// RUST with the first line that is LINE replaced by NEW.
fn with_line(line: &str, new: &str) -> String {
    let found = format!("\n{line}\n");
    let padded = format!("\n{RUST}");
    assert!(padded.contains(&found), "no line {line:?}");
    padded.replacen(&found, &format!("\n{new}\n"), 1)[1..].to_owned()
}

#[test]
fn a_brace_too_many_or_too_few_is_a_parse_error_wherever_it_stands() {
    let cases = [
        ("extra at the start", format!("}}\n{RUST}")),
        (
            "extra that closes the first block early",
            with_line("mod first {", "mod first {\n}"),
        ),
        (
            "missing at the start",
            with_line("    pub fn a() {}\n}", "    pub fn a() {}\n"),
        ),
        (
            "extra in the middle",
            with_line("        self.n", "        self.n\n    }"),
        ),
        (
            "missing in the middle",
            with_line(
                "            self.n = n;\n        }",
                "            self.n = n;",
            ),
        ),
        ("extra at the end", format!("{RUST}}}\n")),
        (
            "missing at the end",
            RUST.strip_suffix("}\n").unwrap().to_owned(),
        ),
        (
            "extra in a macro",
            with_line("        $(let $x = 1;)*", "        $(let $x = 1;)*\n    }"),
        ),
        (
            "missing in a macro",
            with_line("        $(let $x = 1;)*\n    };", "        $(let $x = 1;)*"),
        ),
    ];
    let mut wrong = Vec::new();
    for (case, after) in cases {
        let t = one("src/a.rs", RUST, &after).text();
        if says_no_problems(&t) || !reports_a_new_parse_error(&t) {
            wrong.push(format!("{case}: {t}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_valid_rust_file_with_macros_cfg_and_braces_in_text_has_no_problems() {
    let valid = r##"#![cfg_attr(not(test), deny(unused))]

#[cfg(unix)]
fn os() -> &'static str {
    "}"
}

#[cfg(not(unix))]
fn os() -> &'static str {
    "{"
}

cfg_if::cfg_if! {
    if #[cfg(unix)] {
        const A: char = '{';
    } else {
        const A: char = '}';
    }
}

macro_rules! tree {
    ($name:ident { $($body:tt)* }) => {
        mod $name {
            $($body)*
        }
    };
    (@close $($t:tt)*) => {};
}

tree!(inner {
    pub fn x() {}
});

// } a brace in a comment
/* { */
fn texts(o: Option<u32>) -> String {
    let Some(n) = o else {
        return r#"}}}"#.to_owned();
    };
    let f = async move || n;
    drop(f);
    format!("{{{n}}}")
}
"##;
    let t = run(&[changed("src/a.rs", None, Some(valid))]).text();
    assert!(says_no_problems(&t), "{t}");
}

/// Each language that has a grammar: a valid file has no problems, and the same file with a bracket too few has one.
#[test]
fn each_language_with_a_grammar_reports_a_missing_bracket() {
    let cases = [
        ("a.rs", "fn f() {\n    f();\n}\n", "fn f() {\n    f();\n"),
        (
            "a.c",
            "int f(void) {\n    return 1;\n}\n",
            "int f(void) {\n    return 1;\n",
        ),
        (
            "a.cpp",
            "class A {\n    int f() { return 1; }\n};\n",
            "class A {\n    int f() { return 1; }\n",
        ),
        ("a.sh", "f() {\n    echo a\n}\n", "f() {\n    echo a\n"),
        ("a.py", "x = [\n    1,\n]\n", "x = [\n    1,\n"),
        (
            "a.js",
            "function f() {\n    return 1;\n}\n",
            "function f() {\n    return 1;\n",
        ),
        (
            "a.ts",
            "function f(): number {\n    return 1;\n}\n",
            "function f(): number {\n    return 1;\n",
        ),
        (
            "a.tsx",
            "function F() {\n    return <a>b</a>;\n}\n",
            "function F() {\n    return <a>b</a>;\n",
        ),
        (
            "a.go",
            "package a\n\nfunc f() {\n}\n",
            "package a\n\nfunc f() {\n",
        ),
        (
            "A.java",
            "class A {\n    void f() {}\n}\n",
            "class A {\n    void f() {}\n",
        ),
        (
            "A.cs",
            "class A {\n    void F() {}\n}\n",
            "class A {\n    void F() {}\n",
        ),
        ("a.el", "(defun a ()\n  (b))\n", "(defun a ()\n  (b)\n"),
    ];
    let mut wrong = Vec::new();
    for (path, good, bad) in cases {
        let t = run(&[changed(path, None, Some(good))]).text();
        if !says_no_problems(&t) {
            wrong.push(format!("valid {path}: {t}"));
        }
        let t = one(path, good, bad).text();
        if says_no_problems(&t) || !reports_a_new_parse_error(&t) {
            wrong.push(format!("broken {path}: {t}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_parse_error_that_was_there_before_says_so_also_after_its_line_moved() {
    let before = "fn a() {\n    let x = ;\n}\n\nfn b() {}\n";
    let after = "// one\n// two\nfn a() {\n    let x = ;\n}\n\nfn b() {}\n";
    let t = one("src/a.rs", before, after).text();
    assert!(
        t.contains("src/a.rs:4: parse error (there before this change)\n"),
        "{t}"
    );
    assert!(!says_no_problems(&t), "{t}");
    assert!(!reports_a_new_parse_error(&t), "{t}");
}

/// The file already misses one brace at its end; the change takes one more: that one is new.
#[test]
fn a_second_missing_brace_at_the_same_place_is_new() {
    let before = "mod m {\n    fn a() {}\n";
    let after = "mod m {\n    fn a() {\n";
    let t = one("src/a.rs", before, after).text();
    assert!(reports_a_new_parse_error(&t), "{t}");
}

/// A file that no grammar reads is not "no problems": TOML, JSON lines and an unknown ending have none.
#[test]
fn a_file_with_no_grammar_is_not_checked_and_says_why() {
    let mut wrong = Vec::new();
    for (path, text) in [
        ("a.toml", "[a\nb = 1\n"),
        ("a.unknown", "local function f(\n"),
        ("a.jsonl", "{\n"),
    ] {
        let t = run(&[changed(path, None, Some(text))]).text();
        let why = format!("not checked: {path} (drgnx has no grammar for this file type)\n");
        if says_no_problems(&t) || !t.contains(&why) || !t.ends_with("no check ran\n") {
            wrong.push(t);
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_language_whose_grammar_is_not_installed_is_not_checked() {
    let files = [changed("src/a.rs", None, Some("fn f() {\n"))];
    let t = saman::entry(|b| {
        let set = ParserSet::text_only();
        let view = Texts(Default::default());
        check(b, &set, &view, &files, &Commands::default())
            .unwrap()
            .text()
    })
    .unwrap();
    assert!(
        t.contains("not checked: src/a.rs (the rust grammar is not installed)\n"),
        "{t}"
    );
    assert!(t.ends_with("no check ran\n"), "{t}");
}

#[test]
fn a_deleted_file_is_not_checked() {
    let t = run(&[changed("src/a.rs", Some("fn f() {}\n"), None)]).text();
    assert!(
        t.contains("not checked: src/a.rs (the change deletes it)\n"),
        "{t}"
    );
    assert!(!says_no_problems(&t), "{t}");
}

/// One file read and one not: the verdict says that not every file was checked, never the bare "no problems".
#[test]
fn a_verdict_of_some_unchecked_files_is_not_the_bare_no_problems() {
    let t = run(&[
        changed("src/a.rs", None, Some("fn f() {}\n")),
        changed("a.toml", None, Some("[a]\n")),
    ])
    .text();
    assert!(
        t.ends_with("no problems found, but not every file was checked\n"),
        "{t}"
    );
}

/// A command of the settings reads every file, so a file with no grammar was checked by it: the verdict still names it.
#[test]
fn a_command_of_the_settings_is_a_check_of_a_file_with_no_grammar() {
    let commands = Commands {
        rules: Some("true".to_owned()),
        ..Commands::default()
    };
    let t = run_with(&[changed("a.toml", None, Some("[a]\n"))], commands).text();
    assert!(t.contains("not checked: a.toml"), "{t}");
    assert!(
        t.ends_with("no problems found, but not every file was checked\n"),
        "{t}"
    );
}

/// The new faults come first, so that the cut at the verdict's size never takes them for old ones.
#[test]
fn a_new_parse_error_stands_before_an_old_one() {
    let before = "fn a() {\n    let x = ;\n}\n\nfn b() {}\n\nfn d() {}\n";
    let after = "fn a() {\n    let x = ;\n}\n\nfn b() {}\n\nfn d( {}\n";
    let t = one("src/a.rs", before, after).text();
    let new = t.find("src/a.rs:7: parse error").expect(&t);
    let old = t.find("src/a.rs:2: parse error (there before").expect(&t);
    assert!(new < old, "{t}");
}

/// The parser puts a missing brace at the end of the file: that place moves with the lines above it, and is named.
#[test]
fn an_old_missing_brace_at_the_end_keeps_its_mark() {
    let before = "mod m {\n    fn a() {}\n";
    let after = "// one\nmod m {\n    fn a() {}\n";
    let t = one("src/a.rs", before, after).text();
    assert!(
        t.contains("src/a.rs:3: parse error: missing `}` (there before this change)\n"),
        "{t}"
    );
    assert!(!reports_a_new_parse_error(&t), "{t}");
}

#[test]
fn a_new_missing_brace_is_named() {
    let before = "mod m {\n    fn a() {}\n}\n";
    let t = one("src/a.rs", before, "mod m {\n    fn a() {}\n").text();
    assert!(t.contains(": parse error: missing `}`\n"), "{t}");
}

/// A brace that the file misses at its end moves behind what the change adds there: it is still the old fault.
#[test]
fn an_old_missing_brace_stays_old_when_lines_are_added_at_the_end() {
    let before = "mod m {\n    fn a() {}\n";
    let after = "mod m {\n    fn a() {}\n    fn b() {}\n";
    let t = one("src/a.rs", before, after).text();
    assert!(
        t.contains("src/a.rs:3: parse error: missing `}` (there before this change)\n"),
        "{t}"
    );
    assert!(!reports_a_new_parse_error(&t), "{t}");
}

/// Valid Rust that the tree-sitter grammar reads wrongly (`&raw.field` as a raw borrow, `unsafe extern`): the
/// language's own parser reads it, so there is no parse error. A brace too few in the same file is still one.
#[test]
fn valid_rust_that_the_grammar_does_not_know_is_no_parse_error() {
    let valid = "unsafe extern \"C\" {\n    fn os() -> u8;\n}\n\nstruct Raw {\n    writers: Vec<u8>,\n}\n\nfn last(raw: &Raw) -> usize {\n    let mut n = 0;\n    for _ in &raw.writers {\n        n += 1;\n    }\n    n\n}\n";
    let t = run(&[changed("src/a.rs", None, Some(valid))]).text();
    assert!(says_no_problems(&t), "{t}");
    let broken = valid.strip_suffix("}\n").unwrap();
    let t = one("src/a.rs", valid, broken).text();
    assert!(reports_a_new_parse_error(&t), "{t}");
}

#[test]
fn one_old_fault_stands_for_one_fault_only() {
    let fault = || ParseFault {
        line: 3,
        missing: Some("}".to_owned()),
    };
    let old: Vec<bool> = paired(vec![fault(), fault()], vec![fault()])
        .into_iter()
        .map(|(_, old)| old)
        .collect();
    assert_eq!(old, [true, false]);
}

/// The verdict of a new file of BODY, checked on a thread with the stack of a thread of the hub (2 MiB). The first line
/// of the file is one that the grammar does not know, so that the Rust parser is asked about the whole file. A test that
/// ends its process here is a red of its own: nextest gives each test a process.
fn deep(body: String) -> String {
    let text = format!("fn gap(raw: &S) {{ let _ = &raw.field; }}\n{body}\n");
    let files = [changed("src/a.rs", None, Some(&text))];
    let thread = saman::spawn_thread_with_stack("hub-sized", Some(2 << 20), move |b| {
        let set = muninn::parse_worker::test_set(b);
        let view = Texts(Default::default());
        check(b, &set, &view, &files, &Commands::default())
            .unwrap()
            .text()
    })
    .unwrap();
    saman::entry(|b| saman::join(b, thread).unwrap()).unwrap()
}

/// A file that nests too deeply for the Rust parser gives an answer: tree-sitter's own, which says that it stands alone.
fn assert_too_deep(body: String) {
    let t = deep(body);
    assert!(
        t.contains(
            "not confirmed by the Rust parser: src/a.rs (too deep or too broken to confirm)\n"
        ),
        "{t}"
    );
    assert!(t.contains("src/a.rs:1: parse error"), "{t}");
}

fn nested(before: &str, open: &str, mid: &str, close: &str, after: &str, n: usize) -> String {
    format!("{before}{}{mid}{}{after}", open.repeat(n), close.repeat(n))
}

#[test]
fn very_deep_brackets_give_an_answer() {
    assert_too_deep(nested("fn f() { let _ = ", "(", "1", ")", "; }", 100_000));
}

#[test]
fn very_deep_blocks_give_an_answer() {
    assert_too_deep(nested("fn f() ", "{", "", "}", "", 100_000));
}

#[test]
fn a_very_long_chain_of_operators_gives_an_answer() {
    assert_too_deep(nested("fn f() { let _ = 1", " + 1", "", "", "; }", 100_000));
}

#[test]
fn a_very_long_chain_of_else_if_gives_an_answer() {
    let chain = " else if a {}";
    assert_too_deep(nested(
        "fn f(a: bool) { if a {}",
        chain,
        "",
        "",
        " }",
        100_000,
    ));
}

/// The walk over the imports of a file does not call itself once per brace of a `use`.
#[test]
fn a_very_deep_use_gives_an_answer() {
    assert_too_deep(nested("use ", "a::{", "b", "}", ";", 100_000));
}

/// Just below the limit the Rust parser is asked, on the kinds of nesting that take the most of its stack: it reads them,
/// so there is no parse error, and the process does not end.
#[test]
fn nesting_just_below_the_limit_is_read_by_the_rust_parser() {
    let cases = [
        ("struct S(", "fn() -> ", "u8", "", ");", 750),
        ("struct S(", "*const ", "u8", "", ");", 750),
        ("struct S(", "&'static ", "u8", "", ");", 750),
        ("struct S(", "(", "u8", ",)", ");", 750),
        ("struct S(", "Vec<", "u8", ">", ");", 370),
        ("fn f() ", "{", "", "}", "", 370),
        ("", "mod a { ", "", "}", "", 370),
        ("fn f() { let _ = ", "(", "1", ")", "; }", 750),
    ];
    let mut wrong = Vec::new();
    for (before, open, mid, close, after, n) in cases {
        let t = deep(nested(before, open, mid, close, after, n));
        if !says_no_problems(&t) {
            wrong.push(format!("{open:?} {n}: {t}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A note never takes the place of a problem: a long list of unsaved files is cut before a problem line is.
#[test]
fn a_note_never_takes_the_place_of_a_problem() {
    let folder = "a_folder_with_a_rather_long_name/and_one_more";
    let mut files = vec![changed("src/broken.rs", None, Some("fn f( {}\n"))];
    for i in 0..15 {
        let path = format!("{folder}/file_{i:02}.toml");
        files.push(changed(&path, None, Some("[a]\n")));
    }
    files.push(changed("gone.rs", Some("fn g() {}\n"), None));
    let mut verdict = run(&files);
    verdict.unsaved = (0..40).map(|i| format!("{folder}/n_{i:02}")).collect();
    let t = verdict.text();
    assert!(t.contains("src/broken.rs:1: parse error"), "{t}");
    assert!(t.len() <= VERDICT_MAX, "{}: {t}", t.len());
    // the honesty of the notes stays: what was not checked, and that a commit writes nothing
    assert!(
        t.contains("not checked") && t.contains("unsaved in the editor"),
        "{t}"
    );
}

/// One wrong bracket in a large file makes the grammar give up over much of it: the error is still a plain one, and no
/// word says that the file nests too deeply.
#[test]
fn a_wrong_bracket_in_a_large_file_is_confirmed() {
    let fns: String = (0..200)
        .map(|i| format!("fn f{i}() {{\n    let _ = ({i}, [1]);\n}}\n"))
        .collect();
    let cases = [
        ("a `(` at the start", format!("fn a() {{ (\n{fns}")),
        (
            "a `[` at the start",
            format!("static A: [u8; 1] = [\n{fns}"),
        ),
        ("a `{` at the start", format!("mod m {{\n{fns}")),
        ("a `}` at the start", format!("}}\n{fns}")),
        ("a `)` at the end", format!("{fns})\n")),
    ];
    let mut wrong = Vec::new();
    for (case, after) in cases {
        let t = one("src/a.rs", &fns, &after).text();
        if t.contains("not confirmed") || !reports_a_new_parse_error(&t) {
            wrong.push(format!("{case}: {t}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The text had an error already, and the grammar shows nothing more below it: a bracket too few or too many there is
/// still named as new.
#[test]
fn a_new_wrong_bracket_below_an_old_error_is_named() {
    let olds = [
        "fn a() {\n    let = = ;\n    let x = 1;\n}\n",
        "fn a() {\n    @ @\n    let x = 1;\n}\n",
        "@@@ fn a() {\n    let x = 1;\n}\n",
        "struct S {\n    a: u8 b c d\n    let x = 1;\n}\n",
    ];
    let mut wrong = Vec::new();
    for before in olds {
        for extra in ["{", "}", "(", "]"] {
            let new = format!("    let x = 1; {extra}");
            let after = before.replacen("    let x = 1;", &new, 1);
            let t = one("src/a.rs", before, &after).text();
            if !reports_a_new_parse_error(&t) {
                wrong.push(format!("{before:?} + {extra}: {t}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A file with a place that the grammar does not know gets one brace too many: the gaps were there before.
#[test]
fn a_grammar_gap_stays_old_when_the_file_gets_a_wrong_brace() {
    let before = "unsafe extern \"C\" {\n    fn os() -> u8;\n}\n\nfn last(raw: &Raw) -> usize {\n    for _ in &raw.writers {}\n    0\n}\n";
    let after = format!("{before}}}\n");
    let t = one("src/a.rs", before, &after).text();
    let parse: Vec<&str> = t.lines().filter(|l| l.contains(": parse error")).collect();
    let new = parse
        .iter()
        .filter(|l| !l.ends_with("(there before this change)"))
        .count();
    assert_eq!(new, 1, "{t}");
    assert!(parse.len() > 1, "the gaps are listed as old: {t}");
}

/// A fetched pack's file: drgnx has a grammar for it, and this check does not use it.
#[test]
fn a_fetched_packs_file_is_not_said_to_have_no_grammar() {
    use hrafn::chunk::worker::{Fetched, Init, Launch, Started, WorkerSpec};
    struct NoWorker;
    impl Launch for NoWorker {
        fn start(&self, _b: &saman::Blocking, _: &WorkerSpec) -> Result<Started, String> {
            Err("no worker in this test".into())
        }
    }
    let files = [changed("A.xcs", None, Some("class A {}\n"))];
    let t = saman::entry(|b| {
        let pack = Fetched {
            spec: WorkerSpec {
                pack: "csharpx".into(),
                lib: "/nowhere".into(),
                grammar: "c-sharp".into(),
                sha256: String::new(),
            },
            init: Init::default(),
            extensions: vec!["xcs".into()],
        };
        let set = ParserSet::build(
            Default::default(),
            vec![pack],
            std::sync::Arc::new(NoWorker),
        );
        let view = Texts(Default::default());
        check(b, &set, &view, &files, &Commands::default())
            .unwrap()
            .text()
    })
    .unwrap();
    assert!(!t.contains("has no grammar for this file type"), "{t}");
    assert!(
        t.contains("not checked: A.xcs (") && t.contains("csharpx"),
        "{t}"
    );
}
