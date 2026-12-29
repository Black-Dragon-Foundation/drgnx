//! The fixer engine, apart from the real rules. test-pattern: F (fixture): a test copies a small crate from
//! `xtask/tests/fix/engine/<case>/in`, runs the engine with a test-only rule that renames `clippy::disallowed_names`
//! sites (`foo` to `renamed`), and compares the file with `lib.rs.expected` and the report with what it must say.

use std::path::{Path, PathBuf};

use super::{Diag, Edit, Outcome, Rule};

/// The engine on ROOT, from this test's thread (no runtime owns it, so it gets the blocking token).
fn run(rules: &[&dyn Rule], root: &Path, packages: &[String]) -> villa::Result<super::Report> {
    saman::entry(|b| super::run(b, rules, root, packages)).and_then(|r| r)
}

/// The file at PATH as text.
fn read(path: &Path) -> String {
    saman::entry(|b| eitri::fs::read_to_string(b, path))
        .unwrap()
        .unwrap()
}

/// A rule only for these tests: the site's `foo` becomes `renamed`.
struct Rename;

impl Rule for Rename {
    fn name(&self) -> &'static str {
        "rename"
    }

    fn lints(&self) -> &[&'static str] {
        &["clippy::disallowed_names"]
    }

    fn clippy_fix(&self) -> bool {
        false
    }

    fn edits(
        &self,
        d: &Diag,
        _all: &[Diag],
        _file: &syn::File,
        text: &str,
        _tree: &super::Tree<'_>,
    ) -> Outcome {
        if text.get(d.byte_start..d.byte_end) != Some("foo") {
            return Outcome::Skip;
        }
        Outcome::Edit(vec![Edit {
            file: d.file.clone(),
            range: d.byte_start..d.byte_end,
            text: "renamed".into(),
        }])
    }

    fn inactive_sites(&self, source: &str) -> Vec<usize> {
        source.match_indices("foo").map(|(i, _)| i).collect()
    }
}

/// [`Rename`], and a site under the comment "also renames `helper`" renames the function `helper` of its file too:
/// an edit that breaks another crate where no edit is.
struct RenameHelper;

impl Rule for RenameHelper {
    fn name(&self) -> &'static str {
        "rename"
    }

    fn lints(&self) -> &[&'static str] {
        &["clippy::disallowed_names"]
    }

    fn clippy_fix(&self) -> bool {
        false
    }

    fn edits(
        &self,
        d: &Diag,
        all: &[Diag],
        file: &syn::File,
        text: &str,
        tree: &super::Tree<'_>,
    ) -> Outcome {
        let Outcome::Edit(mut edits) = Rename.edits(d, all, file, text, tree) else {
            return Outcome::Skip;
        };
        let above = text[..d.byte_start]
            .lines()
            .rev()
            .nth(1)
            .unwrap_or_default();
        if above.contains("also renames `helper`")
            && let Some(at) = text.find("fn helper(")
        {
            let start = at + "fn ".len();
            edits.push(Edit {
                file: d.file.clone(),
                range: start..start + "helper".len(),
                text: "helper_gone".into(),
            });
        }
        Outcome::Edit(edits)
    }
}

/// [`Rename`], and a site under the comment "also leaves a blank" puts a blank at the end of the next line that ends
/// in `,` too: a form that rustfmt refuses where it cannot lay the line out again (pass 8's `put(b, ` before a long
/// argument).
struct RenameBlank;

impl Rule for RenameBlank {
    fn name(&self) -> &'static str {
        "rename"
    }

    fn lints(&self) -> &[&'static str] {
        &["clippy::disallowed_names"]
    }

    fn clippy_fix(&self) -> bool {
        false
    }

    fn edits(
        &self,
        d: &Diag,
        all: &[Diag],
        file: &syn::File,
        text: &str,
        tree: &super::Tree<'_>,
    ) -> Outcome {
        let Outcome::Edit(mut edits) = Rename.edits(d, all, file, text, tree) else {
            return Outcome::Skip;
        };
        let above = text[..d.byte_start]
            .lines()
            .rev()
            .nth(1)
            .unwrap_or_default();
        if above.contains("also leaves a blank")
            && let Some(at) = text[d.byte_end..].find(",\n")
        {
            let at = d.byte_end + at + 1;
            edits.push(Edit {
                file: d.file.clone(),
                range: at..at,
                text: " ".into(),
            });
        }
        Outcome::Edit(edits)
    }
}

/// The folder of a case: `engine/NAME` for a bare name, else the given path under `tests/fix` (`blocking/NAME`).
fn case_dir(case: &str) -> PathBuf {
    let rel = if case.contains('/') {
        case.to_string()
    } else {
        format!("engine/{case}")
    };
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fix")
        .join(rel)
}

/// A text without its blanks: the rule's edits are laid out by `cargo fmt`, and these tests check the words.
fn squash(text: &str) -> String {
    text.split_whitespace().collect()
}

/// A temp copy of the case's `in` crate.
fn copy_case(b2: &saman::Blocking, case: &str) -> tempfile::TempDir {
    fn copy(b: &saman::Blocking, from: &Path, to: &Path) {
        eitri::fs::create_dir_all(b, to).unwrap();
        for e in eitri::fs::read_dir(b, from).unwrap().flatten() {
            let (src, dst) = (e.path(), to.join(e.file_name()));
            if eitri::fs::is_dir(b, &src) {
                copy(b, &src, &dst);
            } else {
                eitri::fs::copy(b, &src, &dst).unwrap();
            }
        }
    }
    let dir = tempfile::tempdir().unwrap();
    copy(b2, &case_dir(case).join("in"), dir.path());
    dir
}

fn lib_of(dir: &Path) -> String {
    read(&dir.join("src/lib.rs"))
}

fn expected(case: &str) -> String {
    read(&case_dir(case).join("lib.rs.expected"))
}

/// The bundle script builds and lints exactly what [`super::SHIPPED`] names, one cargo call for each entry.
#[test]
fn the_shipped_list_is_the_bundle_scripts_calls() {
    let script = include_str!("../../runner-bundle.sh").replace("\\\n", " ");
    let want: Vec<String> = super::SHIPPED
        .iter()
        .map(|(names, bin)| {
            let names: Vec<String> = names.iter().map(|n| format!("-p {n}")).collect();
            let bin = bin.map_or("--bins".to_string(), |b| format!("--bin {b}"));
            format!("{} {bin}", names.join(" "))
        })
        .collect();
    for call in ["cargo build --release ", "cargo clippy "] {
        let got: Vec<String> = script
            .lines()
            .filter(|l| !l.trim_start().starts_with('#'))
            .filter_map(|l| l.split_once(call))
            .map(|(_, args)| {
                let from = args.find("-p ").unwrap();
                let args = args[from..].split(" -- ").next().unwrap();
                args.split_whitespace().collect::<Vec<_>>().join(" ")
            })
            .collect();
        assert_eq!(got, want, "{call}");
    }
    // a program that is built is also put into the build to install (the bundle's own list is leidangr's test)
    for (_, bin) in super::SHIPPED {
        let Some(bin) = bin else { continue };
        let (from, to) = (format!("release/{bin}\""), format!("/bin/{bin}\""));
        let put = |l: &str| {
            let l = l.trim_start();
            (l.starts_with("cp ") || l.contains(" --stamp "))
                && l.contains(&from)
                && l.contains(&to)
        };
        assert!(script.lines().any(put), "{bin} is built and not installed");
    }
}

/// What the release build builds has its own feature set: the case's site is in `cfg(not(feature = "test-hooks"))`
/// code, which the workspace's check with every feature never compiles. The shipped check (`--ship`) sees it and the
/// workspace one does not, and the run stays complete (the shipped binary was compiled).
#[test]
fn the_shipped_check_compiles_what_the_all_features_check_never_does() {
    saman::entry(|b2| {
        let main_of = |dir: &Path| read(&dir.join("src/main.rs"));
        let dir = copy_case(b2, "ship_only");
        let before = main_of(dir.path());
        run(&[&Rename], dir.path(), &[]).unwrap();
        assert_eq!(
            main_of(dir.path()),
            before,
            "the workspace check sees no site"
        );

        let report = saman::entry(|b| super::run_with(b, &[&Rename], dir.path(), &[], false, true))
            .unwrap()
            .unwrap();
        let text = main_of(dir.path());
        assert_eq!(
            squash(&text),
            squash(&read(&case_dir("ship_only").join("main.rs.expected"))),
            "{text}"
        );
        assert_eq!(report.applied.len(), 1, "{report:?}");
        assert!(report.errors.is_empty(), "{report:?}");
        assert!(report.not_checked.is_empty(), "{report:?}");
    })
    .unwrap();
}

#[test]
fn the_engine_rewrites_each_reported_span() {
    saman::entry(|b| {
        let dir = copy_case(b, "basic");
        let report = run(&[&Rename], dir.path(), &[]).unwrap();
        assert_eq!(lib_of(dir.path()), expected("basic"));
        assert_eq!(report.applied.len(), 3, "{report:?}");
        assert!(report.left.is_empty(), "{report:?}");
    })
    .unwrap();
}

#[test]
fn an_error_that_no_edit_meets_reverts_one_group_not_the_round() {
    saman::entry(|b| {
        let dir = copy_case(b, "unplaced");
        let report = run(&[&RenameHelper], dir.path(), &[]).unwrap();
        let case = case_dir("unplaced");
        assert_eq!(
            read(&dir.path().join("fixa/src/lib.rs")),
            read(&case.join("fixa.rs.expected"))
        );
        assert_eq!(
            read(&dir.path().join("fixb/src/lib.rs")),
            read(&case.join("fixb.rs.expected"))
        );
        assert_eq!(report.applied.len(), 2, "{report:?}");
        assert_eq!(report.left.len(), 1, "{report:?}");
        let (_, file, line, why) = &report.left[0];
        assert_eq!(
            (file.as_path(), *line),
            (Path::new("fixa/src/lib.rs"), 9),
            "{report:?}"
        );
        assert!(why.contains("helper"), "{why}");
        assert!(report.errors.is_empty(), "{report:?}");
    })
    .unwrap();
}

#[test]
fn a_second_run_changes_nothing() {
    saman::entry(|b| {
        let dir = copy_case(b, "basic");
        run(&[&Rename], dir.path(), &[]).unwrap();
        let after_first = lib_of(dir.path());
        let second = run(&[&Rename], dir.path(), &[]).unwrap();
        assert!(second.applied.is_empty(), "{second:?}");
        assert_eq!(lib_of(dir.path()), after_first);
    })
    .unwrap();
}

#[test]
fn an_edit_that_breaks_the_build_is_reverted_and_reported() {
    saman::entry(|b| {
        let dir = copy_case(b, "clash");
        let report = run(&[&Rename], dir.path(), &[]).unwrap();
        assert_eq!(lib_of(dir.path()), expected("clash"));
        assert_eq!(report.applied.len(), 1, "{report:?}");
        assert_eq!(report.left.len(), 1, "{report:?}");
        let (rule, file, line, why) = &report.left[0];
        assert_eq!(rule, "rename");
        assert_eq!(file, Path::new("src/lib.rs"));
        assert_eq!(*line, 5);
        assert!(why.contains("breaks the build"), "{why}");
    })
    .unwrap();
}

/// clippy does not report its lints inside a `macro_rules!` body, so no fixture crate makes such a span: the test gives
/// the engine a diagnostic as the compiler writes one for a span in an expansion.
#[test]
fn a_span_from_a_macro_is_reported_not_rewritten() {
    let root = Path::new("/work");
    let line = r#"{"reason":"compiler-message","message":{"level":"warning","message":"use of a disallowed/placeholder name `foo`","code":{"code":"clippy::disallowed_names"},"spans":[{"file_name":"src/lib.rs","byte_start":3,"byte_end":6,"line_start":1,"is_primary":true,"expansion":{"macro_decl_name":"make!"}}]}}"#;
    let diags = super::diag::parse(line, root);
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert!(diags[0].from_macro, "{diags:?}");
    let mut left = Vec::new();
    let groups = saman::entry(|b| {
        let tree = super::Tree::new(b, Vec::new(), Vec::new());
        super::groups_of(&tree, &[&Rename], root, &diags, &mut left)
    })
    .unwrap()
    .unwrap();
    assert!(groups.is_empty());
    assert_eq!(left.len(), 1, "{left:?}");
    let (rule, file, at, why) = &left[0];
    assert_eq!(
        (rule.as_str(), file.as_path(), *at),
        ("rename", Path::new("src/lib.rs"), 1)
    );
    assert!(why.contains("macro expansion"), "{why}");
}

/// An error inside a std macro's expansion (`format!`): rustc's primary span is in the toolchain's own file.
#[test]
fn an_error_in_a_std_macro_belongs_to_the_call_in_the_tree() {
    let root = Path::new("/work");
    let line = r#"{"reason":"compiler-message","message":{"level":"error","message":"mismatched types","code":{"code":"E0308"},"spans":[{"file_name":"/rustc/0ef1/library/alloc/src/macros.rs","byte_start":10,"byte_end":20,"line_start":116,"is_primary":true,"expansion":{"macro_decl_name":"format!","span":{"file_name":"src/lib.rs","byte_start":40,"byte_end":52,"line_start":3,"is_primary":false,"expansion":null}}}]}}"#;
    let diags = super::diag::parse(line, root);
    assert_eq!(diags.len(), 1, "{diags:?}");
    let d = &diags[0];
    assert_eq!(
        (d.file.as_path(), d.line, d.byte_start, d.from_macro),
        (Path::new("/work/src/lib.rs"), 3, 40, true)
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_cfg_macos_site_is_reported_not_rewritten() {
    saman::entry(|b| {
        let dir = copy_case(b, "cfg");
        let report = run(&[&Rename], dir.path(), &[]).unwrap();
        assert_eq!(lib_of(dir.path()), expected("cfg"));
        assert_eq!(report.applied.len(), 1, "{report:?}");
        assert_eq!(
            report.left,
            vec![(
                "rename".to_string(),
                PathBuf::from("src/lib.rs"),
                7,
                "not compiled on this target".to_string()
            )]
        );
    })
    .unwrap();
}

/// The `blocking` rule's sites in code this target does not compile: a call that already has the token, an async
/// form or a helper that takes no token is no site; a call that lacks it is one, by its line.
#[cfg(target_os = "linux")]
#[test]
fn an_inactive_call_that_has_its_token_is_no_site() {
    saman::entry(|b| {
        let (text, report) = run_blocking(b, "blocking/inactive");
        assert_eq!(text, expected("blocking/inactive"));
        let lines: Vec<usize> = report
            .left
            .iter()
            .map(|(rule, file, line, why)| {
                assert_eq!(
                    (rule.as_str(), file.as_path(), why.as_str()),
                    (
                        "blocking",
                        Path::new("src/lib.rs"),
                        "not compiled on this target"
                    )
                );
                *line
            })
            .collect();
        assert_eq!(lines, [35, 36, 37], "{report:?}");
    })
    .unwrap();
}

/// The `blocking` rule on a case: the file after it, and the report.
fn run_blocking(b: &saman::Blocking, case: &str) -> (String, super::Report) {
    let dir = copy_case(b, case);
    let report = run(&[&super::rules::blocking()], dir.path(), &[]).unwrap();
    (lib_of(dir.path()), report)
}

#[test]
fn the_token_goes_up_to_the_thread_root() {
    saman::entry(|b| {
        let (text, report) = run_blocking(b, "blocking/token_up");
        assert_eq!(
            squash(&text),
            squash(&expected("blocking/token_up")),
            "{text}"
        );
        assert!(report.left.is_empty(), "{report:?}");
    })
    .unwrap();
}

#[test]
fn test_code_takes_the_token_into_its_async_blocks_and_production_code_does_not() {
    saman::entry(|b| {
        let (text, report) = run_blocking(b, "blocking/test_async");
        assert_eq!(
            squash(&text),
            squash(&expected("blocking/test_async")),
            "{text}"
        );
        // `serve` (production async code) is left for a hand fix
        assert!(
            report.left.iter().any(|(_, _, line, _)| *line == 25),
            "{report:?}"
        );
    })
    .unwrap();
}

#[test]
fn an_async_caller_gets_the_async_form() {
    saman::entry(|b| {
        let (text, report) = run_blocking(b, "blocking/async_form");
        assert_eq!(
            squash(&text),
            squash(&expected("blocking/async_form")),
            "{text}"
        );
        assert!(report.left.is_empty(), "{report:?}");
    })
    .unwrap();
}

#[test]
fn a_closure_given_to_spawn_thread_takes_the_token_where_it_uses_it() {
    saman::entry(|b| {
        let (text, report) = run_blocking(b, "blocking/spawn_closure");
        assert_eq!(
            squash(&text),
            squash(&expected("blocking/spawn_closure")),
            "{text}"
        );
        assert!(report.left.is_empty(), "{report:?}");
    })
    .unwrap();
}

#[test]
fn an_error_that_comes_from_the_missing_token_goes_with_it() {
    saman::entry(|b| {
        let (text, report) = run_blocking(b, "blocking/follow_on");
        assert_eq!(
            squash(&text),
            squash(&expected("blocking/follow_on")),
            "{text}"
        );
        assert!(report.errors.is_empty(), "{report:?}");
        assert!(!report.follow_ons.is_empty(), "{report:?}");
        assert!(
            report
                .follow_ons
                .iter()
                .all(|(_, _, _, verdict)| verdict == super::RESOLVED),
            "{report:?}"
        );
    })
    .unwrap();
}

#[test]
fn an_error_of_its_own_in_a_fixed_file_is_reported_at_the_end() {
    saman::entry(|b| {
        let (text, report) = run_blocking(b, "blocking/follow_on_real");
        // the search by halves shows that no group makes the error: the token's edits stay, and the error is reported
        assert_eq!(
            squash(&text),
            squash(&expected("blocking/follow_on_real")),
            "{text}"
        );
        let own = |file: &Path, line: usize, message: &str| {
            file == Path::new("src/lib.rs")
                && (27..=32).contains(&line)
                && message.contains("mismatched types")
        };
        assert!(
            report.errors.iter().any(|(f, l, m)| own(f, *l, m)),
            "{report:?}"
        );
        assert!(
            report
                .follow_ons
                .iter()
                .any(|(f, l, m, verdict)| own(f, *l, m) && verdict == super::STILL_THERE),
            "{report:?}"
        );
    })
    .unwrap();
}

#[test]
fn a_call_in_a_closure_of_a_callee_that_gives_no_token_takes_the_outer_token() {
    saman::entry(|b| {
        let (text, report) = run_blocking(b, "blocking/watchdog");
        assert_eq!(
            squash(&text),
            squash(&expected("blocking/watchdog")),
            "{text}"
        );
        assert!(report.left.is_empty(), "{report:?}");
        assert!(report.errors.is_empty(), "{report:?}");
    })
    .unwrap();
}

/// The reverse of `blocking`: a helper gave its token up, so each call that still passes it drops the argument, and a
/// function whose token no step uses any more drops the parameter, up the call graph to a fixed point. A token that a
/// step still uses (`keeps`), and one kept on purpose (`_b`), stay.
#[test]
fn a_token_that_no_blocking_step_uses_is_taken_away_up_the_call_graph() {
    saman::entry(|b| {
        let dir = copy_case(b, "unblock/unwind");
        let report = run(&[&super::rules::unblock()], dir.path(), &[]).unwrap();
        let lib = lib_of(dir.path());
        assert_eq!(squash(&lib), squash(&expected("unblock/unwind")), "{lib}");
        assert!(report.left.is_empty(), "{report:?}");
        assert!(report.errors.is_empty(), "{report:?}");
    })
    .unwrap();
}

/// The `scopes` case under `unblock`, with SHIP or without: the token that a scope reads stays, the one that none reads
/// goes with its call, and each vetoed site is in the report.
fn unblock_scopes(b2: &saman::Blocking, ship: bool) {
    let dir = copy_case(b2, "unblock/scopes");
    let report = saman::entry(|b| {
        super::run_with(b, &[&super::rules::unblock()], dir.path(), &[], false, ship)
    })
    .unwrap()
    .unwrap();
    let text = read(&dir.path().join("src/main.rs"));
    let want = read(&case_dir("unblock/scopes").join("main.rs.expected"));
    assert_eq!(squash(&text), squash(&want), "{text}");
    assert_eq!(report.left.len(), 1, "{report:?}");
    assert!(report.left[0].3.contains("another scope"), "{report:?}");
    assert!(report.errors.is_empty(), "{report:?}");
}

/// In the shipped build `hooked`'s token is unused, and the workspace's scope (with `test-hooks`) reads it.
#[test]
fn a_token_that_the_workspace_scope_reads_stays_in_the_shipped_run() {
    saman::entry(|b| {
        unblock_scopes(b, true);
    })
    .unwrap();
}

/// In the workspace's scope `shipped_only`'s token is unused, and the shipped build reads it.
#[test]
fn a_token_that_the_shipped_scope_reads_stays_in_the_workspace_run() {
    saman::entry(|b| {
        unblock_scopes(b, false);
    })
    .unwrap();
}

#[test]
fn a_trait_method_takes_the_token_in_its_declaration_and_every_impl_at_once() {
    saman::entry(|b| {
        let dir = copy_case(b, "blocking/trait_unit");
        let report = run(&[&super::rules::blocking()], dir.path(), &[]).unwrap();
        let lib = lib_of(dir.path());
        assert_eq!(
            squash(&lib),
            squash(&expected("blocking/trait_unit")),
            "{lib}"
        );
        // the impl that does not block, in another file, changed in the same group
        let fixed = read(&dir.path().join("src/fixed.rs"));
        let want = read(&case_dir("blocking/trait_unit").join("fixed.rs.expected"));
        assert_eq!(squash(&fixed), squash(&want), "{fixed}");
        assert!(report.left.is_empty(), "{report:?}");
        assert!(report.errors.is_empty(), "{report:?}");
    })
    .unwrap();
}

#[test]
fn an_async_caller_of_our_own_function_runs_it_on_the_class_it_reaches_or_is_reported() {
    saman::entry(|b| {
        let (text, report) = run_blocking(b, "blocking/async_own");
        assert_eq!(
            squash(&text),
            squash(&expected("blocking/async_own")),
            "{text}"
        );
        // never an invented async name
        assert!(!text.contains("_async"), "{text}");
        assert_eq!(report.left.len(), 1, "{report:?}");
        assert!(
            report.left[0].3.contains("`quiet`") && report.left[0].3.contains("no helper"),
            "{report:?}"
        );
        assert_eq!(report.errors.len(), 1, "{report:?}");
    })
    .unwrap();
}

#[test]
fn a_class_call_is_written_only_where_its_error_passes_on_and_nothing_borrowed_is_captured() {
    saman::entry(|b| {
        let (text, report) = run_blocking(b, "blocking/async_guard");
        assert_eq!(
            squash(&text),
            squash(&expected("blocking/async_guard")),
            "{text}"
        );
        assert!(!text.contains("saman::blocking::FS.run"), "{text}");
        let why = |line: usize| {
            report
                .left
                .iter()
                .find(|(_, _, l, _)| *l == line)
                .map(|(_, _, _, w)| w.clone())
                .unwrap_or_default()
        };
        assert_eq!(report.left.len(), 3, "{report:?}");
        assert!(
            why(51).contains("`StoreError`") && why(51).contains("villa::Error"),
            "{report:?}"
        );
        assert!(
            why(61).contains("`ctx`") && why(61).contains("borrow"),
            "{report:?}"
        );
        assert!(why(68).contains("async block"), "{report:?}");
        assert_eq!(report.errors.len(), 3, "{report:?}");
    })
    .unwrap();
}

#[test]
fn rounds_go_on_while_a_round_applies_an_edit() {
    saman::entry(|b| {
        let (text, report) = run_blocking(b, "blocking/deep_chain");
        assert_eq!(
            squash(&text),
            squash(&expected("blocking/deep_chain")),
            "{text}"
        );
        assert!(report.rounds > 8, "{report:?}");
        assert_eq!(report.ended, super::NO_SITE_LEFT, "{report:?}");
        assert!(report.left.is_empty(), "{report:?}");
        assert!(report.errors.is_empty(), "{report:?}");
    })
    .unwrap();
}

#[test]
fn a_path_form_method_call_takes_the_token_after_its_receiver() {
    saman::entry(|b| {
        let (text, report) = run_blocking(b, "blocking/path_call");
        assert_eq!(
            squash(&text),
            squash(&expected("blocking/path_call")),
            "{text}"
        );
        assert!(report.left.is_empty(), "{report:?}");
        assert!(report.errors.is_empty(), "{report:?}");
    })
    .unwrap();
}

#[test]
fn the_token_takes_a_free_name_when_b_is_taken() {
    saman::entry(|b| {
        let (text, report) = run_blocking(b, "blocking/name_clash");
        assert_eq!(
            squash(&text),
            squash(&expected("blocking/name_clash")),
            "{text}"
        );
        assert!(report.left.is_empty(), "{report:?}");
        assert!(report.errors.is_empty(), "{report:?}");
    })
    .unwrap();
}

#[test]
fn a_closure_parameter_that_is_not_the_token_is_never_passed_as_it() {
    saman::entry(|b| {
        let (text, report) = run_blocking(b, "blocking/closure_param");
        assert_eq!(
            squash(&text),
            squash(&expected("blocking/closure_param")),
            "{text}"
        );
        assert!(report.left.is_empty(), "{report:?}");
        assert!(report.errors.is_empty(), "{report:?}");
    })
    .unwrap();
}

#[test]
fn an_edit_that_rustfmt_refuses_is_reverted_and_reported() {
    saman::entry(|b| {
        let dir = copy_case(b, "unformatted");
        let report = run(&[&RenameBlank], dir.path(), &[]);
        assert!(report.is_ok(), "{report:?}");
        let report = report.unwrap_or_default();
        let lib = lib_of(dir.path());
        assert_eq!(squash(&lib), squash(&expected("unformatted")), "{lib}");
        assert_eq!(report.applied.len(), 1, "{report:?}");
        assert_eq!(report.left.len(), 1, "{report:?}");
        let (_, file, line, why) = &report.left[0];
        assert_eq!((file.as_path(), *line), (Path::new("src/lib.rs"), 11));
        assert!(why.contains("rustfmt"), "{why}");
        assert!(report.errors.is_empty(), "{report:?}");
    })
    .unwrap();
}

#[test]
fn one_check_sees_every_crate_that_fails() {
    saman::entry(|b2| {
        let dir = copy_case(b2, "keep_going");
        let calls = [super::scope(b2, dir.path(), &[])];
        let (diags, _) = saman::entry(|b| super::check(b, dir.path(), &calls, &[]))
            .unwrap()
            .unwrap();
        let files: std::collections::BTreeSet<PathBuf> = diags
            .iter()
            .filter(|d| d.is_error())
            .map(|d| super::relative(dir.path(), &d.file))
            .collect();
        assert_eq!(
            files,
            ["fixa/src/lib.rs", "fixb/src/lib.rs"]
                .into_iter()
                .map(PathBuf::from)
                .collect(),
            "{diags:?}"
        );
    })
    .unwrap();
}

/// [`Rename`], and a type error (`E0308`) is its own too, left for a hand fix: a crate with one fails, and the run goes
/// on.
struct RenameLeaveTypes;

impl Rule for RenameLeaveTypes {
    fn name(&self) -> &'static str {
        "rename"
    }

    fn lints(&self) -> &[&'static str] {
        &["clippy::disallowed_names", "E0308"]
    }

    fn clippy_fix(&self) -> bool {
        false
    }

    fn edits(
        &self,
        d: &Diag,
        all: &[Diag],
        file: &syn::File,
        text: &str,
        tree: &super::Tree<'_>,
    ) -> Outcome {
        if d.code == "E0308" {
            return Outcome::Report("a type error: by hand".into());
        }
        Rename.edits(d, all, file, text, tree)
    }
}

/// The packages one check of the case leaves unchecked, as [`super::not_checked`] reads them: the workspace's units
/// against what the check compiled (no round, no report: these tests are of the units alone).
fn unchecked(b2: &saman::Blocking, case: &str) -> Vec<(String, String)> {
    let dir = copy_case(b2, case);
    saman::entry(|b| -> villa::Result<Vec<(String, String)>> {
        let pkgs = super::workspace_packages(b, dir.path())?;
        let (_, units) = super::check(b, dir.path(), &[super::scope(b, dir.path(), &[])], &[])?;
        Ok(super::not_checked(&pkgs, &[], &units))
    })
    .and_then(|r| r)
    .unwrap()
}

/// The `dep_failed` case run whole (B needs A, A fails, B has a site): its report.
fn dep_failed(b: &saman::Blocking) -> super::Report {
    let dir = copy_case(b, "dep_failed");
    let before = read(&dir.path().join("fixb/src/lib.rs"));
    let report = run(&[&RenameLeaveTypes], dir.path(), &[]).unwrap();
    assert_eq!(
        read(&dir.path().join("fixb/src/lib.rs")),
        before,
        "B's site is never seen"
    );
    report
}

/// B needs A and A fails: rustc never compiles B, so the report names A as failed and B as never compiled (B's build
/// script compiles, but it is not B's code).
#[test]
fn dep_failed_lists_the_dependent() {
    saman::entry(|b| {
        let report = dep_failed(b);
        assert_eq!(
            report.not_checked,
            vec![
                ("fixa".to_string(), super::FAILED.to_string()),
                ("fixb".to_string(), super::SKIPPED.to_string())
            ],
            "{report:?}"
        );
        assert!(report.text().contains("not checked fixb"), "{report:?}");
    })
    .unwrap();
}

/// The same run is incomplete, never "no site left".
#[test]
fn dep_failed_ends_incomplete() {
    saman::entry(|b| {
        let report = dep_failed(b);
        assert!(report.ended.starts_with(super::INCOMPLETE), "{report:?}");
    })
    .unwrap();
}

/// A package not checked fails the command alone, with no error left; a dry run never fails.
#[test]
fn unchecked_only_fails() {
    let report = super::Report {
        not_checked: vec![("fixb".into(), super::SKIPPED.into())],
        ..Default::default()
    };
    assert!(report.fails(false), "{report:?}");
    assert!(!report.fails(true), "a dry run never fails");
}

/// B's library compiles, but its test build needs A through a dev-dependency and A fails: the test unit is never
/// checked, so B is listed with it.
#[test]
fn a_test_build_behind_a_failed_dev_dependency_is_listed() {
    saman::entry(|b| {
        assert_eq!(
            unchecked(b, "dev_dep_failed"),
            vec![
                ("fixa".to_string(), super::FAILED.to_string()),
                (
                    "fixb".to_string(),
                    format!("{} (its units lib fixb (test))", super::SKIPPED)
                )
            ]
        );
    })
    .unwrap();
}

/// An example named as its library: the library's unit compiles, the example's does not. A target is its kind and its
/// name, so the library never stands for the example.
#[test]
fn a_target_of_one_kind_never_stands_for_one_of_another_with_its_name() {
    saman::entry(|b| {
        assert_eq!(
            unchecked(b, "same_name"),
            vec![
                ("fixa".to_string(), super::FAILED.to_string()),
                (
                    "fixb".to_string(),
                    format!("{} (its units example fixb)", super::SKIPPED)
                )
            ]
        );
    })
    .unwrap();
}

/// A test target with `test = false` has no test build (`--tests` skips it, and its `bench` is off by default): no unit
/// of it is expected.
#[test]
fn a_test_false_target_has_no_test_build() {
    saman::entry(|b| {
        assert_eq!(unchecked(b, "test_false"), vec![]);
    })
    .unwrap();
}

/// A bench target with `bench = false` has no test build (`--benches` skips it, and its `test` is off by default): no
/// unit of it is expected. Cargo's metadata does not say `bench`; the manifest does.
#[test]
fn a_bench_false_target_has_no_test_build() {
    saman::entry(|b| {
        assert_eq!(unchecked(b, "bench_false"), vec![]);
    })
    .unwrap();
}

#[test]
fn a_call_is_never_given_a_form_that_is_not_defined_beside_its_callee() {
    saman::entry(|b| {
        let (text, report) = run_blocking(b, "blocking/no_invented_form");
        assert_eq!(
            squash(&text),
            squash(&expected("blocking/no_invented_form")),
            "{text}"
        );
        assert_eq!(report.left.len(), 1, "{report:?}");
        let why = &report.left[0].3;
        assert!(why.contains("`open`") && why.contains("no helper"), "{why}");
    })
    .unwrap();
}

#[test]
fn a_pair_of_the_same_names_in_another_module_is_not_the_callees_form() {
    saman::entry(|b| {
        let (text, report) = run_blocking(b, "blocking/cross_module");
        assert_eq!(
            squash(&text),
            squash(&expected("blocking/cross_module")),
            "{text}"
        );
        assert!(!text.contains("write_async(\"p\")"), "{text}");
        assert_eq!(report.left.len(), 1, "{report:?}");
        let why = &report.left[0].3;
        assert!(
            why.contains("`write`") && why.contains("no async form"),
            "{why}"
        );
    })
    .unwrap();
}

#[test]
fn a_form_is_written_only_where_the_call_reaches_it() {
    saman::entry(|b| {
        let (text, report) = run_blocking(b, "blocking/form_in_scope");
        assert_eq!(
            squash(&text),
            squash(&expected("blocking/form_in_scope")),
            "{text}"
        );
        assert_eq!(report.left.len(), 1, "{report:?}");
        assert_eq!(report.applied.len(), 1, "{report:?}");
    })
    .unwrap();
}

#[test]
fn an_associated_function_takes_the_token_first() {
    saman::entry(|b| {
        let (text, report) = run_blocking(b, "blocking/assoc_call");
        assert_eq!(
            squash(&text),
            squash(&expected("blocking/assoc_call")),
            "{text}"
        );
        assert!(report.left.is_empty(), "{report:?}");
        assert!(report.errors.is_empty(), "{report:?}");
    })
    .unwrap();
}

#[test]
fn a_token_before_arguments_on_the_next_line_leaves_no_blank() {
    saman::entry(|b| {
        let dir = copy_case(b, "blocking/long_args");
        let report = run(&[&super::rules::blocking()], dir.path(), &[]);
        assert!(report.is_ok(), "{report:?}");
        let report = report.unwrap_or_default();
        let lib = lib_of(dir.path());
        assert_eq!(
            squash(&lib),
            squash(&expected("blocking/long_args")),
            "{lib}"
        );
        assert!(!lib.contains(", \n"), "{lib}");
        assert!(report.left.is_empty(), "{report:?}");
        assert!(report.errors.is_empty(), "{report:?}");
    })
    .unwrap();
}

#[test]
fn comments_next_to_an_edit_stay() {
    saman::entry(|b| {
        let dir = copy_case(b, "comments");
        run(&[&Rename], dir.path(), &[]).unwrap();
        assert_eq!(lib_of(dir.path()), expected("comments"));
    })
    .unwrap();
}

/// The `paths` rule alone: a banned `std` call becomes the owner's function (a path call, a call through an imported
/// module or type, a method call with its receiver first, `&` only where the form borrows), the imports the rename
/// leaves unused go (a group's leaves, then the whole `use`), and a banned function that is not called is reported.
#[test]
fn a_banned_call_becomes_the_owners_function_and_the_import_it_leaves_goes() {
    saman::entry(|b| {
        let dir = copy_case(b, "paths/rename");
        let report = run(&[&super::rules::paths()], dir.path(), &[]).unwrap();
        let lib = lib_of(dir.path());
        assert_eq!(squash(&lib), squash(&expected("paths/rename")), "{lib}");
        assert_eq!(report.left.len(), 1, "{report:?}");
        assert!(report.left[0].3.contains("std::fs::metadata"), "{report:?}");
        assert!(report.errors.is_empty(), "{report:?}");
    })
    .unwrap();
}

/// The `paths` rule with `blocking`: the renamed call lacks the token, so the token goes up the call graph to a root
/// (a function, a test), and the borrow of a receiver that is a reference already goes once the call compiles.
#[test]
fn a_renamed_call_takes_the_token_up_the_call_graph() {
    saman::entry(|b| {
        let dir = copy_case(b, "paths/with_token");
        let report = run(
            &[&super::rules::paths(), &super::rules::blocking()],
            dir.path(),
            &[],
        )
        .unwrap();
        let lib = lib_of(dir.path());
        assert_eq!(
            squash(&lib),
            squash(&expected("paths/with_token")),
            "{lib}\n{report:?}"
        );
        assert!(report.left.is_empty(), "{report:?}");
        assert!(report.errors.is_empty(), "{report:?}");
    })
    .unwrap();
}
