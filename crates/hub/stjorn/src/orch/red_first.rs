//! The red-first gate's inputs (`docs/develop/orchestration.md`, "Red first"): a task's commits base..tip read from
//! git; `orch::gates` adds the evidence and the job's rule pack, the decision is `vordr::redfirst`'s.

use std::path::Path;

use serde_json::{Map, Value, json};
use vordr::pack::Pack;
use vordr::redfirst::{self, Inputs};

fn git(b: &saman::Blocking, repo: &Path, args: &[&str]) -> villa::Result<String> {
    let out = crate::proc::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output(b)
        .map_err(|e| villa::Error::invalid(format!("git {}: {e}", args.join(" "))))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(villa::Error::invalid(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        )))
    }
}

fn diff(
    b: &saman::Blocking,
    repo: &Path,
    from: &str,
    to: &str,
) -> villa::Result<Vec<redfirst::FileDiff>> {
    let text = git(
        b,
        repo,
        &[
            "diff",
            "-U0",
            "--no-color",
            "--no-renames",
            "--no-ext-diff",
            from,
            to,
        ],
    )?;
    Ok(redfirst::parse_diff(&text))
}

/// The gate's inputs for the commits BASE..TIP of REPO under PACK, with the task's approved BODY (blocking: git).
pub fn inputs(
    b: &saman::Blocking,
    repo: &Path,
    base: &str,
    tip: &str,
    pack: &Pack,
    body: &str,
) -> villa::Result<Inputs> {
    let range = format!("{base}..{tip}");
    let commits: Vec<String> = git(b, repo, &["rev-list", "--reverse", &range])?
        .lines()
        .map(str::to_owned)
        .collect();
    let tree = |c: &str| {
        git(b, repo, &["rev-parse", &format!("{c}^{{tree}}")]).map(|s| s.trim().to_owned())
    };
    let mut i = Inputs {
        commits: commits.len(),
        red_none: redfirst::red_none(body),
        ..Inputs::default()
    };
    let Some(test) = commits.first() else {
        return Ok(i);
    };
    i.test_commit = test.clone();
    i.test_key = tree(test)?;
    i.tip_key = tree(tip)?;
    // the test commit's test lines, then those the tip deleted
    let mut tests: Vec<(String, String)> = Vec::new();
    for f in diff(b, repo, base, test)? {
        let text = if f.path.ends_with(".rs") && !pack.is_test_path(&f.path) {
            git(b, repo, &["show", &format!("{test}:{}", f.path)]).unwrap_or_default()
        } else {
            String::new()
        };
        for l in redfirst::test_lines(pack, &f.path, &text, &f.added) {
            tests.push((f.path.clone(), l));
        }
    }
    i.weakened = redfirst::weakened(&tests, &diff(b, repo, test, tip)?);
    // the symbols the task's non-test change adds (a Rust file's inline tests are test lines)
    for f in diff(b, repo, base, tip)? {
        if pack.is_test_path(&f.path) {
            continue;
        }
        let text = if f.path.ends_with(".rs") {
            git(b, repo, &["show", &format!("{tip}:{}", f.path)]).unwrap_or_default()
        } else {
            String::new()
        };
        let in_tests = redfirst::test_lines(pack, &f.path, &text, &f.added);
        let lines: Vec<String> = f
            .added
            .into_iter()
            .map(|(_, l)| l)
            .filter(|l| !in_tests.contains(l))
            .collect();
        for s in redfirst::added_symbols(&f.path, &lines) {
            if !i.added_symbols.contains(&s) {
                i.added_symbols.push(s);
            }
        }
    }
    Ok(i)
}

/// The commits BASE..TIP of REPO the merge gate checks, oldest first, as the Flow's detail shows them: each its `sha`,
/// `subject` and `tests` (under PACK's red first, the first is the test commit) (blocking: git).
pub fn commits(
    b: &saman::Blocking,
    repo: &Path,
    base: &str,
    tip: &str,
    pack: &Pack,
) -> villa::Result<Value> {
    let log = git(
        b,
        repo,
        &[
            "log",
            "--reverse",
            "--format=%H%x09%s",
            &format!("{base}..{tip}"),
        ],
    )?;
    let red_first = pack.on("red-first");
    Ok(Value::Array(
        log.lines()
            .enumerate()
            .map(|(i, l)| {
                let (sha, subject) = l.split_once('\t').unwrap_or((l, ""));
                json!({"sha": sha, "subject": subject, "tests": red_first && i == 0})
            })
            .collect(),
    ))
}

/// The test files changed after the red run: the diff from the red run's tree RED_TREE to HEAD in REPO, under PACK
/// (blocking: git).
pub fn test_edits_since(
    b: &saman::Blocking,
    repo: &Path,
    red_tree: &str,
    head: &str,
    pack: &Pack,
) -> villa::Result<Vec<vordr::package::TestEdit>> {
    Ok(vordr::package::test_edits(
        pack,
        &diff(b, repo, red_tree, head)?,
    ))
}

/// Task N's body in the job's DATA (as the user approved it).
pub fn body_of(data: &Map<String, Value>, n: i64) -> String {
    data.get("tasks")
        .and_then(Value::as_array)
        .and_then(|a| {
            a.iter()
                .find(|t| t.get("n").and_then(Value::as_i64) == Some(n))
        })
        .and_then(|t| t.get("body").and_then(Value::as_str))
        .unwrap_or("")
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(b: &saman::Blocking, dir: &Path, args: &[&str]) -> String {
        let out = crate::proc::Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(dir)
            .output(b)
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn commit(b: &saman::Blocking, dir: &Path, file: &str, text: &str) -> String {
        let p = dir.join(file);
        eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
        eitri::fs::write(b, p, text).unwrap();
        sh(b, dir, &["add", "-A"]);
        sh(b, dir, &["commit", "-q", "-m", file]);
        sh(b, dir, &["rev-parse", "HEAD"])
    }

    const BASE: &str = "pub fn a() {}\n";
    const TESTS: &str = "pub fn a() {}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() {\n        assert!(super::b());\n    }\n}\n";
    const DONE: &str = "pub fn a() {}\npub fn b() -> bool {\n    true\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() {\n        assert!(super::b());\n    }\n}\n";

    fn repo(b: &saman::Blocking) -> (tempfile::TempDir, String) {
        let d = tempfile::tempdir().unwrap();
        sh(b, d.path(), &["init", "-q", "-b", "main"]);
        let base = commit(b, d.path(), "src/a.rs", BASE);
        (d, base)
    }

    /// [D] The package lists a test file's change made after the red run, read from the red run's tree: the test
    /// commit (before red) and an implementation change are not listed; a test file deleted after red is.
    #[test]
    fn the_test_edits_are_read_from_the_red_trees_diff() {
        saman::entry(|b2| {
            let (d, _base) = repo(b2);
            let pack = crate::orch::policy::default_pack();
            commit(
                b2,
                d.path(),
                "test/a.rs",
                "fn t() {\n    assert_eq!(f(), 3);\n}\n",
            );
            commit(b2, d.path(), "test/b.rs", "fn u() {}\n");
            let red = sh(b2, d.path(), &["rev-parse", "HEAD^{tree}"]);
            commit(b2, d.path(), "src/a.rs", "pub fn a() { 1 }\n");
            commit(b2, d.path(), "test/a.rs", "fn t() {\n}\n");
            sh(b2, d.path(), &["rm", "-q", "test/b.rs"]);
            sh(b2, d.path(), &["commit", "-q", "-m", "drop b"]);
            let head = sh(b2, d.path(), &["rev-parse", "HEAD"]);
            let mut got = test_edits_since(b2, d.path(), &red, &head, &pack).unwrap();
            got.sort_by(|a, b| a.path.cmp(&b.path));
            assert_eq!(
                got.iter()
                    .map(|e| (e.path.as_str(), e.deleted))
                    .collect::<Vec<_>>(),
                [("test/a.rs", false), ("test/b.rs", true)]
            );
            assert_eq!(got[0].removed, ["    assert_eq!(f(), 3);"]);
        })
        .unwrap();
    }

    #[test]
    fn an_inline_test_commit_then_the_change() {
        saman::entry(|b| {
            let (d, base) = repo(b);
            let test = commit(b, d.path(), "src/a.rs", TESTS);
            let tip = commit(b, d.path(), "src/a.rs", DONE);
            let pack = crate::orch::policy::default_pack();
            let i = inputs(b, d.path(), &base, &tip, &pack, "Body.").unwrap();
            assert_eq!(i.commits, 2);
            assert_eq!(
                i.test_key,
                sh(b, d.path(), &["rev-parse", &format!("{test}^{{tree}}")])
            );
            assert_eq!(i.tip_key, sh(b, d.path(), &["rev-parse", "HEAD^{tree}"]));
            assert_eq!(
                i.added_symbols,
                vec!["b"],
                "the inline tests' own items aren't the change's"
            );
            assert!(i.weakened.is_empty(), "{:?}", i.weakened);
            assert_eq!(i.red_none, None);
        })
        .unwrap();
    }

    /// [D] The commits the merge gate checks, oldest first, each with its sha and subject; under red first the
    /// first is the test commit.
    #[test]
    fn the_gate_lists_the_commits_it_checks() {
        saman::entry(|b| {
            let (d, base) = repo(b);
            let test = commit(b, d.path(), "src/a.rs", TESTS);
            let tip = commit(b, d.path(), "src/a.rs", DONE);
            let pack = crate::orch::policy::default_pack();
            let c = commits(b, d.path(), &base, &tip, &pack).unwrap();
            assert_eq!(
                c,
                json!([
                    {"sha": test, "subject": "src/a.rs", "tests": true},
                    {"sha": tip, "subject": "src/a.rs", "tests": false}
                ])
            );
            assert_eq!(commits(b, d.path(), &tip, &tip, &pack).unwrap(), json!([]));
        })
        .unwrap();
    }

    #[test]
    fn a_weakened_test_and_red_none() {
        saman::entry(|b| {
            let (d, base) = repo(b);
            commit(b, d.path(), "src/a.rs", TESTS);
            commit(b, d.path(), "src/a.rs", DONE);
            let tip = commit(
                b,
                d.path(),
                "src/a.rs",
                &DONE.replace("assert!(super::b())", "assert!(true)"),
            );
            let pack = crate::orch::policy::default_pack();
            let i = inputs(
                b,
                d.path(),
                &base,
                &tip,
                &pack,
                "**Red:** none (a refactor)",
            )
            .unwrap();
            assert_eq!(i.weakened, vec!["src/a.rs:         assert!(super::b());"]);
            assert_eq!(i.red_none.as_deref(), Some("a refactor"));
            // no commits
            let i = inputs(b, d.path(), &tip, &tip, &pack, "").unwrap();
            assert_eq!(i.commits, 0);
        })
        .unwrap();
    }

    #[test]
    fn the_approved_body_is_read_by_task_number() {
        let data: Map<String, Value> = serde_json::from_value(serde_json::json!({
            "tasks": [{"n": 1, "body": "a"}, {"n": 2, "body": "**Red:** none (docs)"}]
        }))
        .unwrap();
        assert_eq!(body_of(&data, 2), "**Red:** none (docs)");
        assert_eq!(body_of(&data, 3), "");
    }
}
