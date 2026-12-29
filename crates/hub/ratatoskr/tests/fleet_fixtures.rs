//! Task 37, the generic proof (`#[ignore = "fleet"]`, rows of the `fleet` binary): the runners on six projects that are not
//! drgnx (`test/fixtures/projects/*`), one for each language, on the real path of `fleet_real_path` (the real hub, `r1`
//! of the fake fleet, the CLI). They run in the `fleet-fixtures` stage (test/runners/README.md).
//!
//! A fixture's own toolchain is an `image` artifact (`.drgnx/Containerfile`) that its runner builds. The fleet has no
//! network, so a row uses one image for all of them, `localhost/fixture-tools`, which the stage loads into `r1`: the row
//! writes its digest where the project file names the artifact, and nothing else changes. So the build of another
//! project's image by a runner is not proved here (README.md, "The fixture projects", has the way by hand).
//!
//! Each fixture's repository is made by one owner, `raun::fixture` (stable, under the data folder); each row edits a clone
//! of it. `FIXTURE_RED=1` reaches a job through its project file (a stage's `env`), so its row edits the clone's file.
//! Not covered here: the reused-output-folder check (rust `target`, node `node_modules`, ...), which is the fake fleet's
//! `fleet_sync::pool_rows` over a real folder.

use crate::fleet_real_path::{OnR1, cli, git, hub_log, on_a_runner_in, on_r1};
use crate::support::Root;
use sleipnir::sync::outputs::LEND_FILE;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// A row builds and tests a real project twice, so it holds its hub longer than another test: just less than the stage's
/// time for one row (`ROW_LIMIT` of `test/runners/fleet-stage.sh`, 300 s), so a hung row still shows its evidence.
const HUNG_AFTER: Duration = Duration::from_secs(280);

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

/// FILE of the clone WT with FROM replaced by TO (FROM must be there), committed.
pub(crate) fn edit(b: &saman::Blocking, wt: &Path, file: &str, from: &str, to: &str) {
    let p = wt.join(file);
    let s = eitri::fs::read_to_string(b, &p).unwrap();
    assert!(s.contains(from), "{file} has {from:?}");
    eitri::fs::write(b, &p, s.replacen(from, to, 1)).unwrap();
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

/// A fixture as a project of the hub that has `r1`.
pub(crate) struct Project {
    pub(crate) on: OnR1,
    name: String,
    pub(crate) wt: PathBuf,
}

/// The hub with `r1`, and a clone of fixture NAME registered with it as `fixture-NAME`, whose toolchain is the image that
/// the stage loaded into `r1`.
pub(crate) fn project(b: &saman::Blocking, name: &str) -> Project {
    let mut root = Root::new(b);
    root.hung_after = HUNG_AFTER;
    let on = on_a_runner_in(b, root);
    // the pressure files of `r1` are the host's: a quiet machine with room, whatever else runs there
    on_r1(
        b,
        &format!(
            r#"printf %s '{{"disk_free_gb": 500, "disk_total_gb": 1000}}' > {}/test-machine.json"#,
            on.runner_root
        ),
    );
    let stable = raun::fixture::stable(b, name, &fixture(b, name))
        .unwrap_or_else(|e| panic!("{name}: its stable repository: {e}"));
    let wt = on.root.dir.path().join(format!("fixture-{name}"));
    raun::fixture::clone_to(b, &stable, &wt)
        .unwrap_or_else(|e| panic!("{name}: its clone in {}: {e}", wt.display()));
    let digest = on_r1(
        b,
        "podman image inspect localhost/fixture-tools:1 --format '{{.Digest}}'",
    );
    assert!(digest.starts_with("sha256:"), "{digest}");
    let pack = eitri::fs::read_to_string(b, wt.join(".drgnx/jobs.toml")).unwrap();
    let image = pack
        .lines()
        .find(|l| l.starts_with("image = { artifact = "))
        .unwrap_or_else(|| panic!("{name}: its toolchain is no image artifact:\n{pack}"));
    let ours = format!("image = \"localhost/fixture-tools@{digest}\"");
    edit(b, &wt, ".drgnx/jobs.toml", image, &ours);
    let project = format!("fixture-{name}");
    on.register(b, &wt, &project, &digest);
    Project {
        on,
        name: project,
        wt,
    }
}

impl Project {
    pub(crate) fn cli(&self, b: &saman::Blocking, args: &[&str]) -> (i32, String) {
        cli(b, &self.on.root, &self.on.bin, &self.wt, args)
    }

    /// What the output folder of JOB's last attempt started from, by the attempt's own record on `r1`: the build, how many
    /// files differ, and the count of its parts.
    pub(crate) fn start_of(
        &self,
        b: &saman::Blocking,
        job: &str,
    ) -> (Option<String>, Option<u64>, u64) {
        let at = format!("{}/jobs/{job}.*/{LEND_FILE}", self.on.runner_root);
        let text = on_r1(b, &format!("cat $(ls -d {at} | sort -V | tail -1)"));
        let lend: serde_json::Value = serde_json::from_str(&text).unwrap();
        let start = &lend["outputs"][0];
        (
            start["from"]["job"].as_str().map(String::from),
            start["distance"].as_u64(),
            start["parts"]
                .as_u64()
                .unwrap_or_else(|| panic!("{job} has no start: {text}")),
        )
    }

    /// `jobs check WT` with no words (the default pipeline) to its end: its exit status, the lines of the results in
    /// `summary.txt`, and all that the check left, for a failure's words.
    pub(crate) fn check(&self, b: &saman::Blocking, tag: &str) -> (i32, Vec<String>, String) {
        let (out, rc, mut all) = self.on.try_check(b, &self.wt, tag, &["--role", "gate"]);
        for file in walk(b, &out) {
            let text = eitri::fs::read_to_string(b, &file).unwrap_or_default();
            all.push_str(&format!("\n== {}\n{text}", file.display()));
        }
        let summary = eitri::fs::read_to_string(b, out.join("summary.txt")).unwrap_or_default();
        let results = summary
            .lines()
            .filter(|l| !l.starts_with("phase "))
            .map(String::from)
            .collect();
        all.push_str(&format!("\n{}", hub_log(b, &self.on.root)));
        (rc, results, format!("{}: {all}", self.name))
    }

    /// `jobs green WT --role gate`: its exit status and output (the gate units, which the check above passed or not).
    fn green(&self, b: &saman::Blocking) -> (i32, String) {
        self.cli(
            b,
            &["jobs", "green", self.wt.to_str().unwrap(), "--role", "gate"],
        )
    }

    /// `jobs check WT --json` (no words): each stage of the check it started, with the job that answers it. A stage whose
    /// tree has a pass is answered by that pass's job, so a check whose every job is an earlier check's runs nothing.
    pub(crate) fn started(&self, b: &saman::Blocking, tag: &str) -> Vec<(String, String)> {
        self.started_at(b, &self.wt, tag)
    }

    /// [`Project::started`] on WT, a worktree of the same repository.
    pub(crate) fn started_at(
        &self,
        b: &saman::Blocking,
        wt: &Path,
        tag: &str,
    ) -> Vec<(String, String)> {
        let wt = wt.to_str().unwrap();
        let tag = format!("tag={tag}");
        let (rc, text) = self.cli(b, &["jobs", "check", wt, &tag, "--role", "gate", "--json"]);
        assert_eq!(rc, 0, "{}: {text}", self.name);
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
}

/// One fixture end to end: the default pipeline passes every stage; a second check of the same tree runs nothing;
/// `jobs green` is 0 after the check and 1 after a comment (PREFIX the language's) is added to FILE, naming what is missing.
fn end_to_end(name: &str, file: &str, prefix: &str) {
    saman::entry(|b| {
        let p = project(b, name);
        // the check's jobs, then the check followed to its end (it joins them)
        let first = p.started(b, "fx0");
        let (rc, results, all) = p.check(b, "fx1");
        assert_eq!(rc, 0, "{all}");
        for stage in ["build", "test", "lint"] {
            assert!(
                results.iter().any(|l| l.starts_with(stage)),
                "no {stage} in {results:?}\n{all}"
            );
        }
        assert!(
            results.iter().all(|l| l.ends_with("rc=0")),
            "every stage ends rc=0: {results:?}\n{all}"
        );
        // the next check runs nothing: every stage is answered by the first check's job
        assert_eq!(first.len(), 3, "{name}: {first:?}");
        assert!(
            first.iter().all(|(_, job)| !job.is_empty()),
            "{name}: {first:?}"
        );
        assert_eq!(
            p.started(b, "fx2"),
            first,
            "{name}: the second check's stages are the first's jobs"
        );
        let (rc, text) = p.green(b);
        assert_eq!(rc, 0, "{name}: green after the check: {text}");
        let path = p.wt.join(file);
        let mut text = eitri::fs::read_to_string(b, &path).unwrap();
        text.push_str(&format!("\n{prefix} changed\n"));
        eitri::fs::write(b, &path, text).unwrap();
        git(b, &p.wt, &["commit", "-q", "-am", "edit"]);
        let (rc, text) = p.green(b);
        assert_eq!(rc, 1, "{name}: green after an edit: {text}");
        assert!(text.contains("MISSING"), "{name}: {text}");
        p.on.end(b);
    })
    .unwrap();
}

#[test]
#[ignore = "fleet"]
fn fleet_fixture_project_end_to_end_rust() {
    end_to_end("rust", "crates/a/src/lib.rs", "//");
}

#[test]
#[ignore = "fleet"]
fn fleet_fixture_project_end_to_end_node() {
    end_to_end("node", "packages/util/index.js", "//");
}

#[test]
#[ignore = "fleet"]
fn fleet_fixture_project_end_to_end_go() {
    end_to_end("go", "util/util.go", "//");
}

#[test]
#[ignore = "fleet"]
fn fleet_fixture_project_end_to_end_python() {
    end_to_end("python", "fixture/__init__.py", "#");
}

#[test]
#[ignore = "fleet"]
fn fleet_fixture_project_end_to_end_cmake() {
    end_to_end("cmake", "src/one.c", "//");
}

#[test]
#[ignore = "fleet"]
fn fleet_fixture_project_end_to_end_zig() {
    end_to_end("zig", "src/main.zig", "//");
}

/// [D] (the desktop, 2026-12-24: test stages compiled the workspace again, beside their build) A test stage starts from the
/// result of its own build and compiles nothing: with the real hub, a real `serve`, podman's mounts and cargo. The second
/// check has one changed crate, so its build is a second part over the first, and the tests run over both.
#[test]
#[ignore = "fleet"]
fn fleet_fixture_a_test_stage_starts_from_its_build_and_compiles_nothing() {
    saman::entry(|b| {
        let p = project(b, "rust");
        let (mut builds, mut all_jobs) = (vec![], vec![]);
        for (tag, parts) in [("from1", 1), ("from2", 2)] {
            let jobs = p.started(b, tag);
            let (rc, results, all) = p.check(b, &format!("{tag}-end"));
            assert_eq!(rc, 0, "{results:?}\n{all}");
            let job = |stage: &str| &jobs.iter().find(|(s, _)| s == stage).unwrap().1;
            let build = job("build").clone();
            let start = p.start_of(b, job("test"));
            assert_eq!(start, (Some(build.clone()), Some(0), parts), "{tag}: {all}");
            let (_, log) = p.cli(b, &["jobs", "log", job("test")]);
            assert!(log.contains("tests run"), "{tag}: the tests ran: {log}");
            for word in ["Compiling", "Dirty", "drgnx: not fresh"] {
                assert!(!log.contains(word), "{tag}: the test stage compiled: {log}");
            }
            builds.push(build);
            all_jobs.extend(jobs);
            edit(b, &p.wt, "crates/a/src/lib.rs", "\n", "\n// changed\n");
        }
        // the second build is warm from the first one, not from the lint that ended after it
        let first = Some(builds[0].clone());
        assert_eq!(
            p.start_of(b, &builds[1]),
            (first, Some(1), 1),
            "{all_jobs:?}"
        );
        p.on.end(b);
    })
    .unwrap();
}

/// Task 37: `FIXTURE_RED=1` in the test stage's `env` makes the fixture's own red test fail: the check exits 1 with
/// the test stage not `rc=0` while the build passes, and `jobs green` says the tree is not green.
#[test]
#[ignore = "fleet"]
fn fleet_fixture_red_on_request_fails_the_test_stage() {
    saman::entry(|b| {
        let p = project(b, "go");
        edit(
            b,
            &p.wt,
            ".drgnx/jobs.toml",
            "split = \"units\"",
            "split = \"units\"\nenv = { FIXTURE_RED = \"1\" }",
        );
        let (rc, results, all) = p.check(b, "fxred");
        assert_eq!(rc, 1, "{all}");
        assert!(
            all.contains("red on request"),
            "the red test says so: {all}"
        );
        let passed = |stage: &str| {
            results
                .iter()
                .find(|l| l.starts_with(stage))
                .unwrap_or_else(|| panic!("no {stage} line: {results:?}\n{all}"))
                .ends_with("rc=0")
        };
        assert!(passed("build"), "{all}");
        assert!(!passed("test"), "{all}");
        let (rc, text) = p.green(b);
        assert_eq!(rc, 1, "{text}");
        p.on.end(b);
    })
    .unwrap();
}
