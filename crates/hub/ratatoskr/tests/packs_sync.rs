//! `ratatoskr packs sync --plan` (language packs Task 2b): the plan's grammars are fetched, hash-checked, built and
//! load-checked in a child of the same binary, and the answer is an `.eld` plist. The fixture grammar is skald's
//! vendored tree-sitter-json in a throwaway git repository.
//!
//! test-pattern: pure (D).

use std::path::{Path, PathBuf};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_ratatoskr")
}

fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) -> String {
    let out = ratatoskr::proc::Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output(b)
        .unwrap();
    assert!(out.status.success(), "git {args:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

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

/// The fixture repository: (folder, commit).
fn repo(b: &saman::Blocking, root: &Path) -> (PathBuf, String) {
    let repo = root.join("repo");
    copy_dir(
        b,
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../skald/tests/fixtures/json-grammar"),
        &repo.join("src"),
    );
    git(b, &repo, &["init", "-q"]);
    git(b, &repo, &["add", "."]);
    git(b, &repo, &["commit", "-q", "-m", "json"]);
    let commit = git(b, &repo, &["rev-parse", "HEAD"]);
    (repo, commit)
}

fn plan(
    b: &saman::Blocking,
    root: &Path,
    repo: &Path,
    commit: &str,
    tree: &str,
    query: &str,
) -> PathBuf {
    let q = root.join("tags.scm");
    eitri::fs::write(b, &q, query).unwrap();
    let p = root.join("plan.eld");
    eitri::fs::write(b,
        &p,
        format!(
            "(:version 1 :staging \"{}\" :min-abi 14\n :units ((:name \"json\" :repo \"{}\" :commit \"{commit}\" :tree-sha256 \"{tree}\"))\n :queries ((:grammar \"json\" :file \"queries/tags.scm\" :path \"{}\")))",
            root.join("staging").display(),
            repo.display(),
            q.display()
        ),
    )
    .unwrap();
    p
}

fn sync(b: &saman::Blocking, plan: &Path) -> (i32, String) {
    let out = plan.with_extension("out");
    let status = ratatoskr::proc::Command::new(bin())
        .args(["packs", "sync", "--plan"])
        .arg(plan)
        .arg("--out")
        .arg(&out)
        .status(b)
        .unwrap();
    (
        status.code().unwrap(),
        eitri::fs::read_to_string(b, out).unwrap(),
    )
}

/// The tree hash by `skald`, the way the job computes it.
fn tree(b: &saman::Blocking, repo: &Path) -> String {
    skald::job::tree_hash(b, repo).unwrap()
}

// The load check of a sync runs in the Gleipnir sandbox and nowhere else (`muninn::parse_worker::check_launch`), so the
// tests that load a library through `sync` are of the sandbox lane (a container with a working bwrap); the others stage
// with the plain launcher of skald's tests, which runs this binary's `packs load-check` as it is.

/// The library of the fixture grammar, staged in-process: the load check runs this binary's `packs load-check`, with no
/// sandbox (the test's own grammar, which it built itself).
fn staged_lib(b: &saman::Blocking, root: &Path, repo: &Path, commit: &str) -> PathBuf {
    let unit = skald::job::Unit {
        name: "json".into(),
        repo: repo.display().to_string(),
        commit: commit.into(),
        tree_sha256: tree(b, repo),
        src: "src".into(),
    };
    let opts = skald::job::Options::new(
        root.join("staging"),
        14,
        skald::job::plain_launch_for_tests(PathBuf::from(bin())),
    );
    skald::job::run(b, &[unit], &[], &opts)
        .unwrap()
        .remove(0)
        .lib
}

#[test]
#[ignore = "the sandbox lane: a real Gleipnir child"]
fn a_plan_stages_the_grammar_and_answers_in_eld() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (repo, commit) = repo(b, d.path());
        let (code, answer) = sync(
            b,
            &plan(
                b,
                d.path(),
                &repo,
                &commit,
                &tree(b, &repo),
                "(object) @definition.module",
            ),
        );
        assert_eq!(code, 0, "{answer}");
        assert!(
            answer.starts_with("(:ok t :staged ((:name \"json\""),
            "{answer}"
        );
        assert!(
            answer.contains(&format!(
                "grammars/json/{commit}/libtree-sitter-json.{}",
                skald::job::LIB_EXT
            )),
            "{answer}"
        );
        assert!(answer.contains(":abi 14"), "{answer}");
        assert!(eitri::fs::is_dir(
            b,
            d.path().join(format!("staging/grammars/json/{commit}"))
        ));
    })
    .unwrap();
}

#[test]
fn a_wrong_hash_answers_not_ok_and_stages_nothing() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (repo, commit) = repo(b, d.path());
        let (code, answer) = sync(b, &plan(b, d.path(), &repo, &commit, &"0".repeat(64), ""));
        assert_eq!(code, 1);
        assert!(
            answer.starts_with("(:ok nil :error \"the json tree hash"),
            "{answer}"
        );
        assert!(!eitri::fs::present(b, d.path().join("staging/grammars")));
    })
    .unwrap();
}

#[test]
#[ignore = "the sandbox lane: a real Gleipnir child"]
fn a_wrong_query_answers_not_ok_and_stages_nothing() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (repo, commit) = repo(b, d.path());
        let (code, answer) = sync(
            b,
            &plan(
                b,
                d.path(),
                &repo,
                &commit,
                &tree(b, &repo),
                "(no_such_node) @x",
            ),
        );
        assert_eq!(code, 1);
        assert!(
            answer.contains("queries/tags.scm") && answer.contains("no_such_node"),
            "{answer}"
        );
        assert!(!eitri::fs::present(b, d.path().join("staging/grammars")));
    })
    .unwrap();
}

#[test]
fn a_bad_plan_is_an_error_answer() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("plan.eld");
        eitri::fs::write(b, &p, "(:version 1 :staging \"/x\" :bogus 1)").unwrap();
        let (code, answer) = sync(b, &p);
        assert_eq!(code, 1);
        assert!(answer.contains("bogus"), "{answer}");
    })
    .unwrap();
}

#[test]
fn load_check_answers_one_line_and_a_crash_is_the_childs() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (repo, commit) = repo(b, d.path());
        let lib = staged_lib(b, d.path(), &repo, &commit);
        let out = ratatoskr::proc::Command::new(bin())
            .args(["packs", "load-check"])
            .arg(&lib)
            .args(["json", "14"])
            .output(b)
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "ok 14");
        let out = ratatoskr::proc::Command::new(bin())
            .args(["packs", "load-check"])
            .arg(&lib)
            .args(["json", "15"])
            .output(b)
            .unwrap();
        assert_eq!(out.status.code(), Some(2));
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "abi 14 15");
        // a file that is no library is a load answer, not a crash
        let junk = d.path().join("junk.so");
        eitri::fs::write(b, &junk, "not a library").unwrap();
        let out = ratatoskr::proc::Command::new(bin())
            .args(["packs", "load-check"])
            .arg(&junk)
            .args(["json", "14"])
            .output(b)
            .unwrap();
        assert_eq!(out.status.code(), Some(4));
        assert!(String::from_utf8_lossy(&out.stdout).starts_with("load "));
    })
    .unwrap();
}

#[test]
fn pin_prints_a_grammar_entry_and_refuses_a_commit_without_a_parser() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (repo, commit) = repo(b, d.path());
        let out = ratatoskr::proc::Command::new(bin())
            .args(["packs", "pin"])
            .arg(&repo)
            .arg(&commit)
            .output(b)
            .unwrap();
        let line = String::from_utf8_lossy(&out.stdout).to_string();
        assert!(out.status.success(), "{line}");
        assert!(
            line.contains(&format!(
                ":commit \"{commit}\" :tree-sha256 \"{}\"",
                tree(b, &repo)
            )),
            "{line}"
        );
        assert!(line.trim_end().ends_with("; ABI 14"), "{line}");
        let out = ratatoskr::proc::Command::new(bin())
            .args(["packs", "pin"])
            .arg(&repo)
            .arg(&commit)
            .args(["--src", "elsewhere"])
            .output(b)
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&out.stderr).contains("parser.c"));
    })
    .unwrap();
}
