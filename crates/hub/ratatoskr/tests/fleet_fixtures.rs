//! Task 37, the generic proof: the runners on five projects that are not drgnx (`test/fixtures/projects/*`), through
//! the CLI against a hub that has a runner for each fixture's image (the org hub, Task 23). They run only there
//! (`#[ignore = "fleet"]`): the `fleet` test binary (`--features fleet`) with `--ignored --test-threads=1 --exact
//! fleet_fixtures::…`, as the user whose hub it is, from the tree's root, with `DRGNX_FIXTURE_RATATOSKR` naming that
//! hub's own `ratatoskr` and the hub's environment set. Each fixture's toolchain is an `image` artifact
//! (`.drgnx/Containerfile`, FROM a pinned public image plus the tools its stages call): the runner builds it with
//! `build-net`, which the user allows for each fixture's project (`fleet_fixture_projects_registered` registers them
//! first), from a base the runner already has (it never pulls one). Each fixture's repository is made by one owner,
//! `raun::fixture` (stable, under the data folder, registered as `fixture-NAME`); each row edits a clone of it.
//!
//! `FIXTURE_RED=1` reaches a job through its project file (a stage's `env`), so its row edits the copy's file.
//! Not covered here: the reused-output-folder check (rust `target`, node `node_modules`, ...), which is the fake fleet's
//! `fleet_sync::pool_rows` over a real folder.

use std::path::{Path, PathBuf};

/// The CLI the rows drive: `DRGNX_FIXTURE_RATATOSKR` when set (the org hub's own, so the rows run against its hub and
/// runners), else the one this build made.
fn ratatoskr() -> String {
    std::env::var("DRGNX_FIXTURE_RATATOSKR")
        .unwrap_or_else(|_| env!("CARGO_BIN_EXE_ratatoskr").to_string())
}

/// Fixture NAME in the tree: where the build left the tree, else under the current folder. A binary built in a
/// container (at `/work`) runs where that path isn't; the fleet's harness and the checks start in the tree's root.
fn fixture(b: &saman::Blocking, name: &str) -> PathBuf {
    const IN_TREE: &str = "test/fixtures/projects";
    let built = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .join(IN_TREE);
    let base = if eitri::fs::is_dir(b, &built) {
        built
    } else {
        std::env::current_dir().unwrap().join(IN_TREE)
    };
    base.join(name)
}

fn run(b: &saman::Blocking, dir: &Path, program: &str, args: &[&str]) -> (i32, String) {
    let out = ratatoskr::proc::Command::new(program)
        .current_dir(dir)
        .args(args)
        .output(b)
        .unwrap_or_else(|e| panic!("{program}: {e}"));
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.code().unwrap_or(-1), text)
}

/// Git ARGS in DIR, its commits dated and signed alike every run.
fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) {
    let mut all = vec![
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@example.invalid",
        "-c",
        "commit.gpgsign=false",
    ];
    all.extend_from_slice(args);
    let date = "2026-01-01T00:00:00Z";
    let out = ratatoskr::proc::Command::new("git")
        .current_dir(dir)
        .args(&all)
        .env("GIT_AUTHOR_DATE", date)
        .env("GIT_COMMITTER_DATE", date)
        .output(b)
        .unwrap_or_else(|e| panic!("git: {e}"));
    assert!(
        out.status.success(),
        "git {args:?}: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A clone of fixture NAME as a git repository in TMP. The fixture's stable repository, which `raun::fixture` (the one
/// owner) keeps under the data folder and which is the project registered with the hub as `fixture-NAME` (a tree in no
/// registered project never leaves this machine), is the clone's source: it stays where it is when TMP goes. Its root
/// commit is an empty one, `fixture-NAME`, dated alike every run: the same whatever the fixture's files are, so a
/// later run is that project, and its add is refused as that project already (`is project "fixture-NAME" (…)
/// already`). A refusal for the name alone (a registration from an older root) fails here, naming it.
fn repo(b: &saman::Blocking, name: &str, tmp: &Path) -> PathBuf {
    let stable = raun::fixture::stable(b, name, &fixture(b, name))
        .unwrap_or_else(|e| panic!("{name}: its stable repository: {e}"));
    let project = format!("fixture-{name}");
    let (rc, text) = run(
        b,
        &stable,
        &ratatoskr(),
        &[
            "jobs",
            "project",
            "add",
            stable.to_str().unwrap(),
            "--name",
            &project,
        ],
    );
    assert!(
        rc == 0 || text.contains(&format!("is project \"{project}\" (")),
        "{name}: jobs project add: {text}"
    );
    let wt = tmp.join(name);
    raun::fixture::clone_to(b, &stable, &wt)
        .unwrap_or_else(|e| panic!("{name}: its clone in {}: {e}", tmp.display()));
    wt
}

/// `jobs check WT` with no words (the default pipeline): its exit status, its output and `summary.txt`.
fn check(b: &saman::Blocking, wt: &Path, tag: &str) -> (i32, String, String) {
    let out = wt.join(".claude/tmp/check").join(tag);
    let (rc, text) = run(
        b,
        wt,
        &ratatoskr(),
        &[
            "jobs",
            "check",
            wt.to_str().unwrap(),
            &format!("tag={tag}"),
            "--role",
            "gate",
            "--wait",
            "--out",
            out.to_str().unwrap(),
        ],
    );
    let summary = eitri::fs::read_to_string(b, out.join("summary.txt")).unwrap_or_default();
    (rc, text, summary)
}

/// `jobs green WT --role gate`: its exit status and output (the gate units, which the check above passed or not).
fn green_gate(b: &saman::Blocking, wt: &Path) -> (i32, String) {
    run(
        b,
        wt,
        &ratatoskr(),
        &["jobs", "green", wt.to_str().unwrap(), "--role", "gate"],
    )
}

/// `jobs check WT --json` (no words): each stage of the check it started, with the job that answers it. A stage whose
/// tree has a pass is answered by that pass's job, so a check whose every job is an earlier check's runs nothing.
fn started(b: &saman::Blocking, wt: &Path, tag: &str) -> Vec<(String, String)> {
    let (rc, text) = run(
        b,
        wt,
        &ratatoskr(),
        &[
            "jobs",
            "check",
            wt.to_str().unwrap(),
            &format!("tag={tag}"),
            "--role",
            "gate",
            "--json",
        ],
    );
    assert_eq!(rc, 0, "{text}");
    let line = text
        .lines()
        .find(|l| l.starts_with('{'))
        .unwrap_or_else(|| panic!("no answer: {text}"));
    let v: serde_json::Value = serde_json::from_str(line).unwrap();
    v["stages"]
        .as_array()
        .unwrap_or_else(|| panic!("no stages: {line}"))
        .iter()
        .map(|s| {
            (
                s["stage"].as_str().unwrap_or_default().to_string(),
                s["job"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

/// A one-line change to FILE of the fixture, as a comment (`prefix` the language's).
fn touch(b: &saman::Blocking, wt: &Path, file: &str, prefix: &str) {
    let p = wt.join(file);
    let mut s = eitri::fs::read_to_string(b, &p).unwrap();
    s.push_str(&format!("\n{prefix} changed\n"));
    eitri::fs::write(b, &p, s).unwrap();
    git(b, wt, &["commit", "-q", "-am", "edit"]);
}

/// Every file under DIR.
fn walk(b: &saman::Blocking, dir: &Path) -> Vec<PathBuf> {
    let mut out = vec![];
    for e in eitri::fs::read_dir(b, dir).into_iter().flatten().flatten() {
        let p = e.path();
        if eitri::fs::is_dir(b, &p) {
            out.extend(walk(b, &p));
        } else {
            out.push(p);
        }
    }
    out
}

/// FILE of the copy WT with FROM replaced by TO (FROM must be there), committed.
fn edit(b: &saman::Blocking, wt: &Path, file: &str, from: &str, to: &str) {
    let p = wt.join(file);
    let s = eitri::fs::read_to_string(b, &p).unwrap();
    assert!(s.contains(from), "{file} has {from:?}");
    eitri::fs::write(b, &p, s.replacen(from, to, 1)).unwrap();
    git(b, wt, &["commit", "-q", "-am", "edit"]);
}

/// One fixture end to end: the default pipeline passes every stage; a second check of the same tree runs nothing;
/// `jobs green` is 0 after the check and 1 after an edit, naming what is missing.
fn end_to_end(b: &saman::Blocking, name: &str, edit: (&str, &str)) {
    let tmp = tempfile::tempdir().unwrap();
    let wt = repo(b, name, tmp.path());
    // the check's jobs, then the check followed to its end (it joins them)
    let first = started(b, &wt, "fx0");
    let (rc, text, summary) = check(b, &wt, "fx1");
    assert_eq!(rc, 0, "{name}: {text}\n{summary}");
    assert!(
        summary.lines().count() > 0 && summary.lines().all(|l| l.ends_with("rc=0")),
        "{name}: every stage ends rc=0:\n{summary}"
    );
    // the second check runs nothing: every stage is answered by the first check's job
    assert!(!first.is_empty(), "{name}: the check has stages");
    assert_eq!(
        started(b, &wt, "fx2"),
        first,
        "{name}: the second check's stages are the first's jobs"
    );
    let (rc, text) = green_gate(b, &wt);
    assert_eq!(rc, 0, "{name}: green after the check: {text}");
    touch(b, &wt, edit.0, edit.1);
    let (rc, text) = green_gate(b, &wt);
    assert_eq!(rc, 1, "{name}: green after an edit: {text}");
    assert!(text.contains("MISSING"), "{name}: {text}");
}

/// The five fixtures registered, and nothing run: each one's toolchain is an `image` artifact the runner builds with
/// `build-net`, which the user allows per project id (`runner feature NAME build-net on --project ID`, USER-STEPS step
/// 9). `ratatoskr jobs project list` then shows their ids (`ID  fixture-NAME  (no origin)`).
#[test]
#[ignore = "fleet"]
fn fleet_fixture_projects_registered() {
    saman::entry(|b| {
        let tmp = tempfile::tempdir().unwrap();
        for name in ["rust", "node", "go", "python", "cmake"] {
            repo(b, name, tmp.path());
        }
        let (rc, text) = run(b, tmp.path(), &ratatoskr(), &["jobs", "project", "list"]);
        assert_eq!(rc, 0, "jobs project list: {text}");
        for name in ["rust", "node", "go", "python", "cmake"] {
            assert!(
                text.contains(&format!("  fixture-{name}  ")),
                "fixture-{name} is registered:\n{text}"
            );
        }
    })
    .unwrap();
}

#[test]
#[ignore = "fleet"]
fn fleet_fixture_project_end_to_end_rust() {
    saman::entry(|b| {
        end_to_end(b, "rust", ("crates/a/src/lib.rs", "//"));
    })
    .unwrap();
}

#[test]
#[ignore = "fleet"]
fn fleet_fixture_project_end_to_end_node() {
    saman::entry(|b| {
        end_to_end(b, "node", ("packages/util/index.js", "//"));
    })
    .unwrap();
}

#[test]
#[ignore = "fleet"]
fn fleet_fixture_project_end_to_end_go() {
    saman::entry(|b| {
        end_to_end(b, "go", ("util/util.go", "//"));
    })
    .unwrap();
}

#[test]
#[ignore = "fleet"]
fn fleet_fixture_project_end_to_end_python() {
    saman::entry(|b| {
        end_to_end(b, "python", ("fixture/__init__.py", "#"));
    })
    .unwrap();
}

#[test]
#[ignore = "fleet"]
fn fleet_fixture_project_end_to_end_cmake() {
    saman::entry(|b| {
        end_to_end(b, "cmake", ("src/one.c", "//"));
    })
    .unwrap();
}

/// Task 37: `FIXTURE_RED=1` in the test stage's `env` makes the fixture's own red test fail: the check exits 1 with
/// the test stage not `rc=0` while the build passes, and `jobs green` says the tree is not green.
#[test]
#[ignore = "fleet"]
fn fleet_fixture_red_on_request_fails_the_test_stage() {
    saman::entry(|b| {
        let tmp = tempfile::tempdir().unwrap();
        let wt = repo(b, "go", tmp.path());
        edit(
            b,
            &wt,
            ".drgnx/jobs.toml",
            "split = \"units\"",
            "split = \"units\"\nenv = { FIXTURE_RED = \"1\" }",
        );
        let (rc, text, summary) = check(b, &wt, "fxred");
        assert_eq!(rc, 1, "{text}\n{summary}");
        let line = |stage: &str| {
            summary
                .lines()
                .find(|l| l.starts_with(stage))
                .unwrap_or_else(|| panic!("no {stage} line:\n{summary}"))
                .to_string()
        };
        assert!(line("build").ends_with("rc=0"), "{summary}");
        assert!(!line("test").ends_with("rc=0"), "{summary}");
        let (rc, text) = green_gate(b, &wt);
        assert_eq!(rc, 1, "{text}");
    })
    .unwrap();
}

/// Task 31: the core's toolcheck fails a stage whose image lacks a tool the project file names: the go fixture on its
/// public image alone (no `gotestsum`), the file's `tools` naming it, fails before its command runs and says which.
#[test]
#[ignore = "fleet"]
fn a_missing_tool_fails_toolcheck() {
    saman::entry(|b| {
    let tmp = tempfile::tempdir().unwrap();
    let wt = repo(b, "go", tmp.path());
    edit(b,
        &wt,
        ".drgnx/Containerfile",
        "RUN GOBIN=/usr/local/bin go install gotest.tools/gotestsum@v1.13.0 && go clean -modcache -cache",
        "",
    );
    edit(b,
        &wt,
        ".drgnx/jobs.toml",
        "default-pipeline = \"all\"",
        "default-pipeline = \"all\"\ntools = [\"gotestsum\"]",
    );
    let (rc, text, summary) = check(b, &wt, "fxtools");
    assert_ne!(rc, 0, "{text}\n{summary}");
    // the job's own log, wherever the check put it under its folder
    let mut all = format!("{text}\n{summary}");
    let out = wt.join(".claude/tmp/check/fxtools");
    for e in walk(b, &out) {
        all.push_str(&eitri::fs::read_to_string(b, &e).unwrap_or_default());
    }
    assert!(
        all.contains("toolcheck: the image has no gotestsum"),
        "the missing tool is named:\n{all}"
    );
}).unwrap();
}
