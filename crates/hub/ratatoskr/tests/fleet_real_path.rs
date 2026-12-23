//! The real path end to end (`#[ignore = "fleet"]`, a row of the `fleet` binary): the real `ratatoskr` hub binary,
//! a real runner (a fake fleet's `r1`: sshd, systemd, rootless podman) and one small check submitted through the CLI
//! (`ratatoskr jobs check`). Nothing in it is a mock: no outside service is reached. It runs in a fleet's harness only,
//! through the `fleet` stage (`ratatoskr jobs check WT fleet=fleet::fleet_real_path::`; docs/develop/ci.md):
//!
//! ```text
//! cargo test -p ratatoskr --features fleet,test-hooks --test fleet --no-run   # and target/debug/ratatoskr beside it
//! # the runner bundle in the fleet's share (`fleet.sh put`): the programs of tests/support/fleet_root.rs
//! fleet.sh up --runners 1
//! DRGNX_FLEET_TEST_BIN=<the test binary> fleet.sh test --test-threads=1 --exact fleet_real_path::<row>
//! ```
//!
//! The hub binary is the build's `ratatoskr`, beside the test's `deps/` (where the stage copies it), else the one this
//! build made. A missing share, hub binary or image fails the row: never a skip.
#![cfg(target_os = "linux")]

use crate::support::{BIN, Hub, Root};
use ratatoskr::runners::job::{Kind, Phase, Site, Store};
use std::path::{Path, PathBuf};

/// `ssh -F <harness config> r1 SCRIPT`'s stdout; panics when it fails.
fn on_r1(b: &saman::Blocking, script: &str) -> String {
    let config = format!("{}/.ssh/config", stig::var(stig::HOME_VAR).unwrap());
    let out = ratatoskr::proc::Command::new("ssh")
        .args(["-F", &config, "-o", "BatchMode=yes", "r1"])
        .arg(script)
        .output(b)
        .expect("ssh");
    assert!(
        out.status.success(),
        "r1: {script}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// The hub binary: the stage's copy beside `deps/`, else this build's.
fn hub_binary(b: &saman::Blocking) -> PathBuf {
    let beside = std::env::current_exe()
        .ok()
        .and_then(|e| Some(e.parent()?.parent()?.join("ratatoskr")));
    match beside {
        Some(p) if eitri::fs::is_file(b, &p) => p,
        _ => PathBuf::from(BIN),
    }
}

/// `ratatoskr ARGS` against ROOT's hub, in DIR: its exit status and its output.
fn cli(b: &saman::Blocking, root: &Root, bin: &Path, dir: &Path, args: &[&str]) -> (i32, String) {
    let out = ratatoskr::proc::Command::new(bin)
        .args(args)
        .env_clear()
        .envs(root.vars())
        .current_dir(dir)
        .output(b)
        .unwrap_or_else(|e| panic!("ratatoskr {args:?}: {e}"));
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.code().unwrap_or(-1), text)
}

/// `ratatoskr ARGS` that must succeed: its output.
fn ok(b: &saman::Blocking, root: &Root, bin: &Path, dir: &Path, args: &[&str]) -> String {
    let (rc, text) = cli(b, root, bin, dir, args);
    assert_eq!(rc, 0, "ratatoskr {args:?}: {text}");
    text
}

/// Git ARGS in DIR.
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
    let out = ratatoskr::proc::Command::new("git")
        .current_dir(dir)
        .args(&all)
        .output(b)
        .expect("git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The end of the log of ROOT's hub (`hub-DAY.jsonl`), for a failure's words: its stderr has only the warnings.
fn hub_log(b: &saman::Blocking, root: &Root) -> String {
    let dir = root.dir.path().join("s/drgnx/hub/log");
    let mut lines: Vec<String> = eitri::fs::read_dir(b, &dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
        .filter_map(|p| eitri::fs::read_to_string(b, p).ok())
        .flat_map(|t| t.lines().map(String::from).collect::<Vec<_>>())
        .collect();
    let shown = lines.split_off(lines.len().saturating_sub(120));
    format!("the hub's log in {}:\n{}", dir.display(), shown.join("\n"))
}

/// What the row's stage prints on the runner.
const RAN: &str = "the real path ran on r1";

/// [C] A check of one stage (`echo` in the runner's base image, by digest) through the CLI: the hub adds `r1` as a
/// runner, proves it with its health check, places the stage there (the fleet's hub has no podman: placement keeps the
/// container stage off it), and the check
/// exits 0 with `ok rc=0` in its summary and the stage's log beside it. The job store has the job ended as a pass,
/// with a running event on the runner.
#[test]
#[ignore = "fleet"]
fn a_check_runs_on_a_real_runner_through_the_cli() {
    saman::entry(|b| {
    let share = crate::fleet_root::share(b);
    let mut root = Root::new(b);
    // the fleet's hub and r1 are containers on one kernel (one boot id): the hub stands for another machine, or it
    // refuses r1 as its own
    root.extra
        .push(("DRGNX_TEST_HUB_BOOT_ID".into(), "the-real-path-hub".into()));
    // the hub reaches r1 over the harness's ssh: its key and config (absolute paths) under the hub's HOME
    let harness_ssh = PathBuf::from(stig::var(stig::HOME_VAR).unwrap()).join(".ssh");
    let ssh = root.dir.path().join("h/.ssh");
    eitri::fs::create_dir_all(b, &ssh).unwrap();
    for f in ["config", "id_ed25519", "id_ed25519-cert.pub", "known_hosts"] {
        eitri::fs::copy(b, harness_ssh.join(f), ssh.join(f)).unwrap_or_else(|e| panic!("{f}: {e}"));
    }
    // the hub binary in a folder of its own, with the runner bundle where the hub looks for it (`bundle/` beside its
    // build folder): the shared test-hooks build, whole
    let hub_dir = root.dir.path().join("b");
    let bin = hub_dir.join("debug/ratatoskr");
    let bundle = hub_dir.join("bundle").join(std::env::consts::ARCH);
    eitri::fs::create_dir_all(b, bin.parent().unwrap()).unwrap();
    eitri::fs::create_dir_all(b, &bundle).unwrap();
    eitri::fs::copy(b, hub_binary(b), &bin).expect("the hub binary beside the test's deps/");
    for p in crate::fleet_root::programs() {
        eitri::fs::copy(b, share.join(&p), bundle.join(&p)).unwrap_or_else(|e| panic!("{p}: {e}"));
    }
    let digest =
        on_r1(b, "podman image inspect registry.fedoraproject.org/fedora:45 --format '{{.Digest}}'");
    let image = format!("registry.fedoraproject.org/fedora@{digest}");
    let mut hub = Hub::start_from(b, &bin, &root, 1, &[]);
    hub.wait_ready(b, &root.socket(b));
    let top = root.dir.path();
    ok(b,
        &root,
        &bin,
        top,
        &[
            "settings",
            "set",
            "runners.image",
            &image,
            "--level",
            "user",
        ],
    );
    // a folder of this run's own: a run after another on the same fleet copies its bundle again
    let runner_root = format!(
        "{}/real-path-{}",
        on_r1(b, crate::fleet_root::BASE),
        std::process::id()
    );
    let (rc, text) = cli(b,
        &root,
        &bin,
        top,
        &[
            "runner",
            "add",
            "r1",
            "--trust",
            "mine",
            "--name",
            "rone",
            "--root",
            &runner_root,
        ],
    );
    assert_eq!(
        rc,
        0,
        "runner add: {text}\n{}\n{}",
        hub.stderr_text(b),
        hub_log(b, &root)
    );
    // the project: one stage that needs no tool, in the runner's base image
    let wt = top.join("p");
    eitri::fs::create_dir_all(b, wt.join(".drgnx")).unwrap();
    eitri::fs::write(b, wt.join("README"), "real path\n").unwrap();
    eitri::fs::write(b,
        wt.join(".drgnx/jobs.toml"),
        format!(
            "jobs = 1\nproject = \"real-path\"\ndefault-pipeline = \"all\"\n\n[toolchains.base]\nimage = \"{image}\"\n\n\
             [[stage]]\nname = \"ok\"\ntoolchain = \"base\"\nrun = [\"echo\", \"{RAN}\"]\ninputs = [\"README\"]\n\n\
             [pipelines]\nall = [\"ok\"]\n"
        ),
    )
    .unwrap();
    git(b, &wt, &["init", "-q", "-b", "main"]);
    git(b, &wt, &["add", "-A"]);
    git(b, &wt, &["commit", "-q", "-m", "real path"]);
    let w = wt.to_str().unwrap();
    ok(b,
        &root,
        &bin,
        &wt,
        &["jobs", "pack", "lint", ".drgnx/jobs.toml"],
    );
    ok(b,
        &root,
        &bin,
        &wt,
        &["jobs", "project", "add", w, "--name", "real-path"],
    );
    // `ID  real-path  (no origin)`
    let listed = ok(b, &root, &bin, &wt, &["jobs", "project", "list"]);
    let id = listed
        .lines()
        .find(|l| l.contains("  real-path  "))
        .and_then(|l| l.split_whitespace().next())
        .unwrap_or_else(|| panic!("real-path is not listed:\n{listed}"))
        .to_string();
    ok(b, &root, &bin, &wt, &["jobs", "allow", &id, "image", &digest]);
    let out = top.join("out");
    let (rc, text) = cli(b,
        &root,
        &bin,
        &wt,
        &[
            "jobs",
            "check",
            w,
            "tag=rp",
            "--wait",
            "--out",
            out.to_str().unwrap(),
        ],
    );
    let summary = eitri::fs::read_to_string(b, out.join("summary.txt")).unwrap_or_default();
    assert_eq!(
        rc,
        0,
        "jobs check: {text}\n{summary}\n{}",
        hub.stderr_text(b)
    );
    // the stages' results come first, then the lines of their phases' times
    let results: Vec<&str> = summary.lines().filter(|l| !l.starts_with("phase ")).collect();
    assert_eq!(results, ["ok rc=0"], "{text}");
    // the line the stage printed on r1 came back in its log
    let log = eitri::fs::read_to_string(b, out.join("ok.log")).unwrap_or_default();
    assert!(
        log.contains(RAN),
        "the stage's log in {}: {log:?}\n{text}",
        out.display()
    );
    // the store, once its one writer has gone: the stage's job ended as a pass, and it ran on the runner (the canary of
    // the runner's health check is a job of the store too, and ran there before it)
    hub.end(b);
    let store = Store::open(b, &root.dir.path().join("s/drgnx/hub/jobs.db")).unwrap();
    let ran: Vec<_> = store
        .jobs()
        .into_iter()
        .filter(|j| j.kind == Kind::Stage)
        .filter(|j| {
            store.events(&j.id).iter().any(|e| {
                matches!(e.phase, Phase::Running { .. })
                    && e.phase.site() == Some(Site::Runner("rone".into()))
            })
        })
        .collect();
    assert_eq!(ran.len(), 1, "one job ran on rone: {:?}", store.jobs());
    let end = ran[0].phase.ended().expect("the job ended");
    assert_eq!(end.verdict, forseti::Verdict::Pass, "{:?}", ran[0].phase);
}).unwrap();
}
