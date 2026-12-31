//! The pack job (Task 2a): fetch a grammar at a commit, check its tree hash, build it for runtime, check that it loads
//! and its ABI, hash the library, compile the pack's queries against it, and stage the result. A fixture grammar
//! (tree-sitter-json, vendored, no scanner) in a throwaway git repo stands for a pack's repository.

use std::path::{Path, PathBuf};

use skald::job::{
    JobError, Options, Query, Unit, load_for_tests, plain_build_for_tests, plain_fetch_for_tests,
    plain_launch_for_tests, run, tree_hash,
};

fn copy_dir(b: &saman::Blocking, from: &Path, to: &Path) {
    eitri::fs::create_dir_all(b, to).unwrap();
    for e in eitri::fs::read_dir(b, from).unwrap() {
        let e = e.unwrap();
        let (src, dst) = (e.path(), to.join(e.file_name()));
        if e.file_type().unwrap().is_dir() {
            copy_dir(b, &src, &dst);
        } else {
            eitri::fs::copy(b, &src, &dst).unwrap();
        }
    }
}

/// git in DIR with a fixed identity and no user or system config.
fn run_git(b: &saman::Blocking, dir: &Path, args: &[&str]) -> draugr::Output {
    let off = std::ffi::OsStr::new("/dev/null");
    let mut all: Vec<std::ffi::OsString> = [
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@t",
        "-c",
        "commit.gpgsign=false",
    ]
    .iter()
    .map(std::ffi::OsString::from)
    .collect();
    all.extend(args.iter().map(std::ffi::OsString::from));
    draugr::run(
        b,
        draugr::Spec {
            program: "git".into(),
            args: all,
            env: draugr::env::build(
                &["PATH"],
                &[],
                &[("GIT_CONFIG_GLOBAL", off), ("GIT_CONFIG_SYSTEM", off)],
            ),
            cwd: Some(dir.to_path_buf()),
            stdin_null: true,
            pass_fds: Vec::new(),
            new_session: false,
        },
        std::time::Duration::from_secs(60),
    )
    .unwrap()
}

pub(super) fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) -> String {
    let out = run_git(b, dir, args);
    assert!(out.status.success(), "git {args:?}: {}", out.stderr_text());
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// A repository holding the fixture grammar in `src/`: (its folder, its commit, its tree hash).
fn fixture_repo(b: &saman::Blocking, root: &Path) -> (PathBuf, String, String) {
    let repo = root.join("repo");
    copy_dir(
        b,
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/json-grammar"),
        &repo.join("src"),
    );
    git(b, &repo, &["init", "-q"]);
    git(b, &repo, &["add", "."]);
    git(b, &repo, &["commit", "-q", "-m", "json"]);
    let commit = git(b, &repo, &["rev-parse", "HEAD"]);
    let tree = tree_hash(b, &repo).unwrap();
    (repo, commit, tree)
}

fn unit(repo: &Path, commit: &str, tree: &str) -> Unit {
    Unit {
        name: "json".into(),
        repo: repo.display().to_string(),
        commit: commit.into(),
        tree_sha256: tree.into(),
        src: "src".into(),
        part_bytes_most: None,
    }
}

/// The options of a job whose check runs the real check in a child that is not sandboxed (the test binary's program,
/// `skald-load-check`: what `packs load-check` does).
fn opts(root: &Path, min_abi: u32) -> Options {
    Options::new(
        root.join("staging"),
        min_abi,
        plain_launch_for_tests(PathBuf::from(env!("CARGO_BIN_EXE_skald-load-check"))),
        plain_build_for_tests(PathBuf::from(env!("CARGO_BIN_EXE_skald-load-check"))),
        plain_fetch_for_tests(PathBuf::from(env!("CARGO_BIN_EXE_skald-load-check"))),
    )
}

fn tags(text: &str) -> Vec<Query> {
    vec![Query {
        grammar: "json".into(),
        file: "queries/tags.scm".into(),
        text: text.into(),
    }]
}

#[test]
fn the_tree_hash_is_over_modes_paths_and_blob_hashes() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        eitri::fs::create_dir_all(b, d.path().join("a")).unwrap();
        eitri::replace_file(b, &d.path().join("a/b.txt"), b"hi\n").unwrap();
        eitri::replace_file(b, &d.path().join("c.sh"), b"x\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        eitri::fs::set_permissions(
            b,
            d.path().join("c.sh"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        // a .git folder is not part of the tree
        eitri::fs::create_dir_all(b, d.path().join(".git")).unwrap();
        eitri::replace_file(b, &d.path().join(".git/HEAD"), b"ref").unwrap();
        assert_eq!(
            tree_hash(b, d.path()).unwrap(),
            "516c92587f97152e1089d58248b0bac1062d8b2203d1d64e2e51bb98d208facf"
        );
    })
    .unwrap();
}

/// etc/extensions-repos.sh: the histories of our repositories go on, and what it refuses (extensions-repos.sh says
/// each case).
#[test]
fn the_repositories_of_our_extensions_keep_their_history() {
    saman::entry(|b| {
        let here = Path::new(env!("CARGO_MANIFEST_DIR"));
        let out = draugr::run(
            b,
            draugr::Spec {
                program: "bash".into(),
                args: vec![
                    here.join("tests/extensions-repos.sh").into(),
                    here.join("../../..").into(),
                ],
                env: draugr::env::build(&["PATH", "TMPDIR"], &[], &[]),
                cwd: None,
                stdin_null: true,
                pass_fds: Vec::new(),
                new_session: false,
            },
            std::time::Duration::from_secs(120),
        )
        .unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "{said}\n{}", out.stderr_text());
    })
    .unwrap();
}

/// The script that makes the list names for each folder of packs/ the kinds that `card::kinds` names.
#[test]
fn the_list_names_the_kinds_that_the_card_names() {
    saman::entry(|b| {
        let tree = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let d = tempfile::tempdir().unwrap();
        let made = d.path().join("made");
        let out = draugr::run(
            b,
            draugr::Spec {
                program: "bash".into(),
                args: vec![
                    tree.join("etc/extensions-repos.sh").into(),
                    made.clone().into(),
                ],
                // a made-up author of the commits, whatever this computer's settings say
                env: draugr::env::build(
                    &["PATH", "TMPDIR"],
                    &[],
                    &[
                        ("GIT_CONFIG_COUNT", std::ffi::OsStr::new("2")),
                        ("GIT_CONFIG_KEY_0", std::ffi::OsStr::new("user.name")),
                        ("GIT_CONFIG_VALUE_0", std::ffi::OsStr::new("Made Up")),
                        ("GIT_CONFIG_KEY_1", std::ffi::OsStr::new("user.email")),
                        (
                            "GIT_CONFIG_VALUE_1",
                            std::ffi::OsStr::new("made-up@example.org"),
                        ),
                    ],
                ),
                cwd: None,
                stdin_null: true,
                pass_fds: Vec::new(),
                new_session: false,
            },
            std::time::Duration::from_secs(120),
        )
        .unwrap();
        assert!(out.status.success(), "{}", out.stderr_text());
        let text = eitri::fs::read(b, made.join("drgnx-extensions/list.toml")).unwrap();
        let list = skald::list::read(&text).unwrap();
        let manifests = skald::builtin::manifests_in(b, &tree.join("packs")).unwrap();
        assert_eq!(list.rows.len(), manifests.len());
        for m in &manifests {
            let row = list.rows.iter().find(|r| r.id == m.pack).unwrap();
            assert_eq!(row.kinds, skald::card::kinds(m), "{}", m.pack);
        }
    })
    .unwrap();
}

/// The jobs' fetch of parser sources (test/packs/extensions-fetch.sh) makes the same hash, also for an executable file
/// and a name with a space.
#[test]
fn the_fetch_script_makes_the_same_tree_hash() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        eitri::fs::create_dir_all(b, d.path().join("a")).unwrap();
        eitri::replace_file(b, &d.path().join("a/b file.txt"), b"hi\n").unwrap();
        eitri::replace_file(b, &d.path().join("c.sh"), b"x\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        eitri::fs::set_permissions(
            b,
            d.path().join("c.sh"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        let script =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../test/packs/extensions-fetch.sh");
        let out = draugr::run(
            b,
            draugr::Spec {
                program: "bash".into(),
                args: vec![script.into(), "--tree".into(), d.path().into()],
                env: draugr::env::build(&["PATH"], &[], &[]),
                cwd: None,
                stdin_null: true,
                pass_fds: Vec::new(),
                new_session: false,
            },
            std::time::Duration::from_secs(60),
        )
        .unwrap();
        assert!(out.status.success(), "{}", out.stderr_text());
        let said = String::from_utf8(out.stdout).unwrap();
        assert_eq!(said.trim(), tree_hash(b, d.path()).unwrap());
    })
    .unwrap();
}

/// The hash's lines must say one tree only, and the same one where names fold case: a name with a newline or a `\`, and
/// two names that differ only in case, are refused.
#[test]
fn a_name_that_the_tree_hash_cannot_say_is_refused() {
    saman::entry(|b| {
        for names in [&["a\nb"][..], &["a\\b"], &["read", "READ"]] {
            let d = tempfile::tempdir().unwrap();
            for n in names {
                eitri::replace_file(b, &d.path().join(n), b"x\n").unwrap();
            }
            let got = tree_hash(b, d.path());
            assert!(got.is_err(), "{names:?}: {got:?}");
        }
    })
    .unwrap();
}

#[test]
fn a_symlink_in_the_tree_is_refused() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        eitri::fs::symlink(b, "/etc/passwd", d.path().join("x")).unwrap();
        assert!(matches!(tree_hash(b, d.path()), Err(JobError::Tree(_))));
    })
    .unwrap();
}

#[test]
fn a_fixture_grammar_builds_loads_and_stages() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (repo, commit, tree) = fixture_repo(b, d.path());
        let staged = run(
            b,
            &[unit(&repo, &commit, &tree)],
            &tags("(object) @definition.module\n(pair key: (string) @name)"),
            &opts(d.path(), 14),
        )
        .unwrap();
        let s = &staged[0];
        assert_eq!(
            (s.name.as_str(), s.commit.as_str(), s.abi),
            ("json", commit.as_str(), 14)
        );
        assert_eq!(s.tree_sha256, tree);
        assert_eq!(
            s.lib,
            d.path().join(format!(
                "staging/grammars/json/{commit}/libtree-sitter-json.{}",
                skald::job::LIB_EXT
            ))
        );
        // the library hash is its file's
        assert_eq!(s.lib_sha256, skald::job::file_sha256(b, &s.lib).unwrap());
        // it parses
        let (_lib, language) = load_for_tests(&s.lib, "json").unwrap();
        let mut parser = tree_sitter::Parser::new();
        parser.set_language(&language).unwrap();
        let t = parser.parse("{\"a\": [1, 2]}", None).unwrap();
        assert_eq!(t.root_node().kind(), "document");
        assert!(!t.root_node().has_error());
    })
    .unwrap();
}

#[test]
fn a_wrong_tree_hash_changes_nothing() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (repo, commit, _) = fixture_repo(b, d.path());
        let e = run(
            b,
            &[unit(&repo, &commit, &"0".repeat(64))],
            &[],
            &opts(d.path(), 14),
        )
        .unwrap_err();
        assert!(matches!(e, JobError::TreeHash { .. }), "{e}");
        assert!(!eitri::fs::present(b, d.path().join("staging/grammars")));
    })
    .unwrap();
}

#[test]
fn a_commit_the_repository_lacks_is_a_fetch_failure() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (repo, _, tree) = fixture_repo(b, d.path());
        let e = run(
            b,
            &[unit(&repo, &"1".repeat(40), &tree)],
            &[],
            &opts(d.path(), 14),
        )
        .unwrap_err();
        assert!(matches!(e, JobError::Fetch(_)), "{e}");
        assert!(!eitri::fs::present(b, d.path().join("staging/grammars")));
    })
    .unwrap();
}

#[test]
fn a_query_naming_a_missing_node_fails_the_job() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (repo, commit, tree) = fixture_repo(b, d.path());
        let e = run(
            b,
            &[unit(&repo, &commit, &tree)],
            &tags("(no_such_node) @x"),
            &opts(d.path(), 14),
        )
        .unwrap_err();
        match e {
            JobError::Query { file, message } => {
                assert_eq!(file, "queries/tags.scm");
                assert!(message.contains("no_such_node"), "{message}");
            }
            other => panic!("{other}"),
        }
        assert!(
            !eitri::fs::present(b, d.path().join("staging/grammars")),
            "a failed query stages nothing"
        );
    })
    .unwrap();
}

#[test]
fn a_grammar_below_the_abi_floor_is_refused() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (repo, commit, tree) = fixture_repo(b, d.path());
        let e = run(b, &[unit(&repo, &commit, &tree)], &[], &opts(d.path(), 15)).unwrap_err();
        assert!(
            matches!(
                e,
                JobError::Abi {
                    found: 14,
                    min: 15,
                    ..
                }
            ),
            "{e}"
        );
        assert!(!eitri::fs::present(b, d.path().join("staging/grammars")));
    })
    .unwrap();
}

#[test]
fn a_source_folder_without_a_parser_is_refused() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (repo, commit, tree) = fixture_repo(b, d.path());
        let mut u = unit(&repo, &commit, &tree);
        u.src = "nowhere".into();
        let e = run(b, &[u], &[], &opts(d.path(), 14)).unwrap_err();
        assert!(matches!(e, JobError::Build(_)), "{e}");
    })
    .unwrap();
}

/// A checker program that is a script: `PROG packs load-check …` runs BODY.
fn checker(b: &saman::Blocking, root: &Path, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let p = root.join("checker.sh");
    eitri::replace_file(b, &p, format!("#!/bin/sh\n{body}\n").as_bytes()).unwrap();
    eitri::fs::set_permissions(b, &p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

/// A crash by signal 11 fails the job at once. The checker first sets its core limit to 1: with a piped `core_pattern`
/// (systemd-coredump, abrt) the kernel ignores a limit of 0 and keeps the dying child in `do_coredump` until the handler
/// is done, seconds on a loaded host (`kernel/coredump.c`: for a pipe the limit is "irrelevant" except the value 1,
/// which is the "do not run the handler" mark the kernel itself uses for its own helper). `ulimit -c 0` is the fallback
/// where `prlimit` is missing. Without it the job waited its whole `check_timeout`.
#[test]
fn a_checker_that_crashes_fails_the_job_and_not_the_caller() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (repo, commit, tree) = fixture_repo(b, d.path());
        let mut o = opts(d.path(), 14);
        o.check_launch = plain_launch_for_tests(checker(
            b,
            d.path(),
            "prlimit --core=1 --pid $$ 2>/dev/null || ulimit -c 0; kill -SEGV $$",
        ));
        let e = run(b, &[unit(&repo, &commit, &tree)], &[], &o).unwrap_err();
        match e {
            JobError::Load(m) => assert!(m.contains("crashed") && m.contains("11"), "{m}"),
            other => panic!("{other}"),
        }
        assert!(!eitri::fs::present(b, d.path().join("staging/grammars")));
    })
    .unwrap();
}

/// A launcher that refuses (no sandbox here) fails the job with its reason: the library is not loaded in the caller's
/// own process as a fallback, and nothing is staged.
#[test]
fn a_launcher_that_refuses_fails_the_job_and_loads_nothing() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (repo, commit, tree) = fixture_repo(b, d.path());
        let mut o = opts(d.path(), 14);
        o.check_launch =
            std::sync::Arc::new(|_, _| Err("the sandbox is on its reduced tier".to_owned()));
        let e = run(b, &[unit(&repo, &commit, &tree)], &[], &o).unwrap_err();
        match e {
            JobError::Load(m) => assert!(m.contains("the sandbox is on its reduced tier"), "{m}"),
            other => panic!("{other}"),
        }
        assert!(!eitri::fs::present(b, d.path().join("staging/grammars")));
    })
    .unwrap();
}

// Proves: the parser test runs its rows with a real grammar, a child each, and the grammar that passes them is staged.
#[test]
fn a_grammar_parses_every_row_of_the_parser_test() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (repo, commit, tree) = fixture_repo(b, d.path());
        let mut o = opts(d.path(), 14);
        o.stress = true;
        let staged = run(b, &[unit(&repo, &commit, &tree)], &[], &o).unwrap();
        assert_eq!(staged.len(), 1);
    })
    .unwrap();
}

// Proves: a grammar that dies on one text fails the job with the name of that row, and nothing is staged.
#[test]
fn a_grammar_that_crashes_in_the_parser_test_is_named_with_its_row() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (repo, commit, tree) = fixture_repo(b, d.path());
        let mut o = opts(d.path(), 14);
        o.stress = true;
        o.check_launch = plain_launch_for_tests(checker(
            b,
            d.path(),
            "case \"$*\" in *stress=cut*) prlimit --core=1 --pid $$ 2>/dev/null || ulimit -c 0; kill -SEGV $$;; esac; echo ok 14",
        ));
        let e = run(b, &[unit(&repo, &commit, &tree)], &[], &o).unwrap_err();
        assert!(
            matches!(&e, JobError::Load(m) if m.contains("row cut") && m.contains("crashed")),
            "{e}"
        );
        assert!(!eitri::fs::present(b, d.path().join("staging/grammars")));
    })
    .unwrap();
}

// Proves: a row that our time limit ends passes when its short run ends, and fails with the row's name when the short
// run does not end either.
#[test]
fn a_row_over_the_time_limit_passes_only_when_its_short_run_ends() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (repo, commit, tree) = fixture_repo(b, d.path());
        let mut o = opts(d.path(), 14);
        o.stress = true;
        o.check_timeout = std::time::Duration::from_secs(5);
        let slow = |b: &saman::Blocking, rows: &str| {
            let body = format!("case \"$*\" in {rows}) exec sleep 60;; esac; echo ok 14");
            plain_launch_for_tests(checker(b, d.path(), &body))
        };
        o.check_launch = slow(b, "*stress=open-square*");
        let staged = run(b, &[unit(&repo, &commit, &tree)], &[], &o).unwrap();
        assert_eq!(staged.len(), 1);

        o.check_launch = slow(b, "*open-square*");
        let e = run(b, &[unit(&repo, &commit, &tree)], &[], &o).unwrap_err();
        assert!(
            matches!(&e, JobError::Load(m) if m.contains("row open-square") && m.contains("did not finish")),
            "{e}"
        );
    })
    .unwrap();
}

#[test]
fn a_checker_that_never_returns_is_killed_at_the_deadline() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (repo, commit, tree) = fixture_repo(b, d.path());
        let mut o = opts(d.path(), 14);
        o.check_launch = plain_launch_for_tests(checker(b, d.path(), "sleep 60"));
        o.check_timeout = std::time::Duration::from_millis(300);
        let e = run(b, &[unit(&repo, &commit, &tree)], &[], &o).unwrap_err();
        // the deadline says only that we stopped waiting: the library is neither loaded nor refused as unloadable
        assert!(
            matches!(&e, JobError::Late(m) if m.contains("did not finish") && m.contains("was killed")),
            "{e}"
        );
        assert!(!eitri::fs::present(b, d.path().join("staging/grammars")));
    })
    .unwrap();
}

#[test]
fn a_checker_that_reports_an_abi_is_believed_only_in_its_protocol() {
    saman::entry(|b| {
    let d = tempfile::tempdir().unwrap();
    let (repo, commit, tree) = fixture_repo(b, d.path());
    let mut o = opts(d.path(), 14);
    o.check_launch = plain_launch_for_tests(checker(b, d.path(), "echo ok 14"));
    let staged = run(b, &[unit(&repo, &commit, &tree)], &[], &o).unwrap();
    assert_eq!(staged[0].abi, 14);
    let d = tempfile::tempdir().unwrap();
    let (repo, commit, tree) = fixture_repo(b, d.path());
    let mut o = opts(d.path(), 15);
    o.check_launch = plain_launch_for_tests(checker(b, d.path(), "echo ok 14"));
    assert!(matches!(
        run(b, &[unit(&repo, &commit, &tree)], &[], &o),
        Err(JobError::Abi { .. })
    ));
    let d = tempfile::tempdir().unwrap();
    let (repo, commit, tree) = fixture_repo(b, d.path());
    let mut o = opts(d.path(), 14);
    o.check_launch = plain_launch_for_tests(checker(b,
        d.path(),
        "echo query queries/tags.scm Invalid node type x; exit 3",
    ));
    let e = run(b, &[unit(&repo, &commit, &tree)], &tags("(object) @x"), &o).unwrap_err();
    assert!(
        matches!(&e, JobError::Query { file, message } if file == "queries/tags.scm" && message.contains("Invalid node type")),
        "{e}"
    );
}).unwrap();
}

#[test]
fn the_child_check_function_gives_the_same_answers_in_process() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (repo, commit, tree) = fixture_repo(b, d.path());
        let staged = run(b, &[unit(&repo, &commit, &tree)], &[], &opts(d.path(), 14)).unwrap();
        let q = vec![("queries/tags.scm".to_string(), "(object) @x".to_string())];
        assert_eq!(
            skald::job::check_library(&staged[0].lib, "json", 14, &q).unwrap(),
            14
        );
        let bad = vec![("queries/tags.scm".to_string(), "(nope) @x".to_string())];
        assert!(matches!(
            skald::job::check_library(&staged[0].lib, "json", 14, &bad),
            Err(JobError::Query { .. })
        ));
    })
    .unwrap();
}

/// A sources folder holding the fixture grammar's checkout as `SOURCES/json/COMMIT/` (no `.git`, as a fetch step keeps
/// it); the unit names a repository that does not exist, so a job that tried to fetch would fail.
fn sources_for(b: &saman::Blocking, root: &Path, repo: &Path, commit: &str) -> PathBuf {
    let sources = root.join("sources");
    let at = sources.join("json").join(commit);
    copy_dir(b, &repo.join("src"), &at.join("src"));
    sources
}

/// [D] The pack job reads the pinned sources from a folder and needs no network: the unit's repository does not exist,
/// the checkout in the folder is the one the tree hash names, and the grammar builds, loads and stages as it does from a
/// fetch.
#[test]
fn sync_from_sources_needs_no_network() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (repo, commit, tree) = fixture_repo(b, d.path());
        let sources = sources_for(b, d.path(), &repo, &commit);
        let mut o = opts(d.path(), 14);
        o.sources = Some(sources);
        let nowhere = d.path().join("no-such-repository");
        let staged = run(b, &[unit(&nowhere, &commit, &tree)], &[], &o).unwrap();
        assert_eq!(staged[0].tree_sha256, tree);
        assert_eq!(staged[0].abi, 14);
        assert!(eitri::fs::present(b, &staged[0].lib));
    })
    .unwrap();
}

/// [D] A source whose tree is not the pinned one is refused naming the grammar, as a fetched one is; a grammar with no
/// folder in SOURCES is refused naming the folder it looked in.
#[test]
fn a_source_whose_tree_differs_is_refused() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (repo, commit, tree) = fixture_repo(b, d.path());
        let sources = sources_for(b, d.path(), &repo, &commit);
        let mut o = opts(d.path(), 14);
        o.sources = Some(sources.clone());
        let at = sources.join("json").join(&commit).join("src");
        eitri::replace_file(b, &at.join("extra.txt"), b"not in the pin\n").unwrap();
        let nowhere = d.path().join("no-such-repository");
        let e = run(b, &[unit(&nowhere, &commit, &tree)], &[], &o).unwrap_err();
        assert!(
            matches!(&e, JobError::TreeHash { name, .. } if name == "json"),
            "{e}"
        );
        let other = "f".repeat(40);
        let e = run(b, &[unit(&nowhere, &other, &tree)], &[], &o).unwrap_err();
        assert!(
            matches!(&e, JobError::Fetch(m) if m.contains("json") && m.contains(&other)),
            "{e}"
        );
    })
    .unwrap();
}

/// The launcher of a machine with no sandbox.
fn no_sandbox(root: &Path) -> Options {
    let mut o = opts(root, 14);
    o.check_launch = std::sync::Arc::new(|_, _| Err("no sandbox here".into()));
    o.build_launch = std::sync::Arc::new(|_, _| Err("no sandbox here".into()));
    o.fetch_launch = std::sync::Arc::new(|_, _| Err("no sandbox here".into()));
    o
}

/// The compiler reads any file that the source names: it runs in the caller's sandbox, and where there is none it does
/// not run. The source here cannot compile, so a compiler that ran would say so instead of the launcher. The source is
/// read from a sources folder, so no git runs.
#[test]
fn with_no_sandbox_the_compiler_never_runs() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let repo = d.path().join("repo");
        copy_dir(
            b,
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/json-grammar"),
            &repo.join("src"),
        );
        eitri::replace_file(b, &repo.join("src/parser.c"), b"#error compiled\n").unwrap();
        git(b, &repo, &["init", "-q"]);
        git(b, &repo, &["add", "."]);
        git(b, &repo, &["commit", "-q", "-m", "broken"]);
        let commit = git(b, &repo, &["rev-parse", "HEAD"]);
        let tree = tree_hash(b, &repo).unwrap();
        let at = d.path().join("sources/json").join(&commit);
        copy_dir(b, &repo.join("src"), &at.join("src"));
        let mut o = no_sandbox(d.path());
        o.sources = Some(d.path().join("sources"));
        let e = run(b, &[unit(&repo, &commit, &tree)], &[], &o).unwrap_err();
        assert!(e.to_string().contains("no sandbox here"), "{e}");
    })
    .unwrap();
}

/// git takes a repository of somebody else: it runs in the caller's sandbox, and where there is none it does not run.
/// The repository here is not there, so a git that ran would say so instead of the launcher.
#[test]
fn with_no_sandbox_git_never_runs() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let commit = "0".repeat(40);
        let e = run(
            b,
            &[unit(&d.path().join("nowhere"), &commit, "none")],
            &[],
            &no_sandbox(d.path()),
        )
        .unwrap_err();
        assert!(e.to_string().contains("no sandbox here"), "{e}");
    })
    .unwrap();
}
