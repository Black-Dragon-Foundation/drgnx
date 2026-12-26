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

use crate::support::{BIN, Hub, Root, ask};
use holl::runners::job::{Kind, Phase, Site, Store};
use serde_json::json;
use std::path::{Path, PathBuf};

/// `ssh -F <harness config> r1 SCRIPT`'s stdout; panics when it fails.
pub(crate) fn on_r1(b: &saman::Blocking, script: &str) -> String {
    let config = format!("{}/.ssh/config", stig::var(stig::HOME_VAR).unwrap());
    let out = holl::proc::Command::new("ssh")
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
pub(crate) fn cli(
    b: &saman::Blocking,
    root: &Root,
    bin: &Path,
    dir: &Path,
    args: &[&str],
) -> (i32, String) {
    let out = holl::proc::Command::new(bin)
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
pub(crate) fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) {
    let mut all = vec![
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@example.invalid",
        "-c",
        "commit.gpgsign=false",
    ];
    all.extend_from_slice(args);
    let out = holl::proc::Command::new("git")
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
pub(crate) fn hub_log(b: &saman::Blocking, root: &Root) -> String {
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

/// The real hub with `r1` added to it as the runner `rone`.
pub(crate) struct OnR1 {
    pub(crate) root: Root,
    pub(crate) bin: PathBuf,
    hub: Hub,
    /// The runner's base image by digest, and that digest.
    image: String,
    digest: String,
    /// The runner's folder on r1.
    pub(crate) runner_root: String,
}

/// What `serve` of the runner folder ROOT on r1 said last, for a failure's words: a remote runner's log is only there.
pub(crate) fn serve_log(b: &saman::Blocking, root: &str) -> String {
    let said = on_r1(
        b,
        &format!("tail -n 60 {root}/log/serve-*.jsonl 2>&1 || true"),
    );
    format!("serve's log on r1:\n{said}")
}

/// Starts the hub on a root of its own and adds `r1` through the CLI.
fn on_a_runner(b: &saman::Blocking) -> OnR1 {
    on_a_runner_in(b, Root::new(b))
}

/// [`on_a_runner`] on ROOT.
pub(crate) fn on_a_runner_in(b: &saman::Blocking, mut root: Root) -> OnR1 {
    let share = crate::fleet_root::share(b);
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
    let digest = on_r1(
        b,
        "podman image inspect registry.fedoraproject.org/fedora:45 --format '{{.Digest}}'",
    );
    let image = format!("registry.fedoraproject.org/fedora@{digest}");
    let mut hub = Hub::start_from(b, &bin, &root, 1, &[]);
    hub.wait_ready(b, &root.socket(b));
    let top = root.dir.path();
    ok(
        b,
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
    let (rc, text) = cli(
        b,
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
        "runner add: {text}\n{}\n{}\n{}",
        hub.stderr_text(b),
        hub_log(b, &root),
        serve_log(b, &runner_root)
    );
    OnR1 {
        root,
        bin,
        hub,
        image,
        digest,
        runner_root,
    }
}

impl OnR1 {
    /// A git project NAME of FILES (path, text), linted, added to the hub and with the base image allowed; its folder.
    fn project(&self, b: &saman::Blocking, name: &str, files: &[(&str, &str)]) -> PathBuf {
        let wt = self.root.dir.path().join(name);
        for (path, text) in files {
            let path = wt.join(path);
            eitri::fs::create_dir_all(b, path.parent().unwrap()).unwrap();
            eitri::fs::write(b, path, text).unwrap();
        }
        git(b, &wt, &["init", "-q", "-b", "main"]);
        git(b, &wt, &["add", "-A"]);
        git(b, &wt, &["commit", "-q", "-m", name]);
        self.register(b, &wt, name, &self.digest);
        wt
    }

    /// The git project at WT, linted, added to the hub as NAME and with the image of DIGEST allowed.
    pub(crate) fn register(&self, b: &saman::Blocking, wt: &Path, name: &str, digest: &str) {
        let run = |args: &[&str]| ok(b, &self.root, &self.bin, wt, args);
        run(&["jobs", "pack", "lint", ".drgnx/jobs.toml"]);
        let w = wt.to_str().unwrap();
        run(&["jobs", "project", "add", w, "--name", name]);
        // `ID  NAME  (no origin)`
        let listed = run(&["jobs", "project", "list"]);
        let id = listed
            .lines()
            .find(|l| l.contains(&format!("  {name}  ")))
            .and_then(|l| l.split_whitespace().next())
            .unwrap_or_else(|| panic!("{name} is not listed:\n{listed}"))
            .to_string();
        run(&["jobs", "allow", &id, "image", digest]);
    }

    /// `jobs check` of WT with STAGES under TAG, which must pass: the folder of its logs and its summary's lines of results
    /// (they come first, then the lines of the phases' times).
    fn check(
        &self,
        b: &saman::Blocking,
        wt: &Path,
        tag: &str,
        stages: &[&str],
    ) -> (PathBuf, Vec<String>) {
        let (out, rc, text) = self.try_check(b, wt, tag, stages);
        let summary = eitri::fs::read_to_string(b, out.join("summary.txt")).unwrap_or_default();
        assert_eq!(
            rc,
            0,
            "jobs check {tag}: {text}\n{summary}\n{}\n{}",
            self.hub.stderr_text(b),
            hub_log(b, &self.root)
        );
        let results = summary
            .lines()
            .filter(|l| !l.starts_with("phase "))
            .map(String::from)
            .collect();
        (out, results)
    }

    /// [`OnR1::check`] whatever its end: the folder of its logs, its exit status and its output.
    pub(crate) fn try_check(
        &self,
        b: &saman::Blocking,
        wt: &Path,
        tag: &str,
        stages: &[&str],
    ) -> (PathBuf, i32, String) {
        let out = self.root.dir.path().join(format!("out-{tag}"));
        let tag = format!("tag={tag}");
        let mut args = vec!["jobs", "check", wt.to_str().unwrap(), &tag];
        args.extend_from_slice(stages);
        args.extend_from_slice(&["--wait", "--out", out.to_str().unwrap()]);
        let (rc, text) = cli(b, &self.root, &self.bin, wt, &args);
        (out, rc, text)
    }

    /// Ends the hub and reads its job store, once its one writer has gone: the store, and the ids of the stage jobs that ran
    /// on the runner, in the order of their making (the canary of the runner's health check is a job of the store too).
    pub(crate) fn end(self, b: &saman::Blocking) -> (Root, Store, Vec<String>) {
        self.hub.end(b);
        let store = Store::open(b, &self.root.dir.path().join("s/drgnx/hub/jobs.db")).unwrap();
        let mut ran: Vec<String> = store
            .jobs()
            .into_iter()
            .filter(|j| j.kind == Kind::Stage)
            .filter(|j| {
                store.events(&j.id).iter().any(|e| {
                    matches!(e.phase, Phase::Running { .. })
                        && e.phase.site() == Some(Site::Runner("rone".into()))
                })
            })
            .map(|j| j.id)
            .collect();
        ran.sort();
        (self.root, store, ran)
    }
}

/// J7 item 7: the jobs service is killed two times, and then ends as the kernel ends a process when memory runs out,
/// which takes the service and nothing of a job; the check of a project goes through all three and ends green, its job
/// run one time on its runner.
#[test]
#[ignore = "fleet"]
fn a_check_ends_green_over_three_ends_of_the_jobs_service() {
    // what the stage's command prints at its start; its source holds no such text
    const SAID: &str = "row-command-42";
    // each step says when it is done: a run that the test hub's own limit ends names no wait of its own
    let step = |done: &str| annall::err_line(&format!("row step done: {done}"));
    saman::entry(|b| {
        let mut root = Root::new(b);
        // a runner is added, and a check of a slow stage goes through three ends of the service
        root.hung_after = std::time::Duration::from_secs(900);
        let on = on_a_runner_in(b, root);
        step("the runner is added");
        let pack = format!(
            "jobs = 1\nproject = \"kills\"\ndefault-pipeline = \"all\"\n\n[toolchains.base]\nimage = \"{}\"\n\n\
             [[stage]]\nname = \"ok\"\ntoolchain = \"base\"\nrun = [\"sh\", \"-c\", \"echo row-command-$((6*7)); sleep 90\"]\ninputs = [\"README\"]\n\n\
             [pipelines]\nall = [\"ok\"]\n",
            on.image
        );
        let files = [("README", "kills\n"), (".drgnx/jobs.toml", pack.as_str())];
        let wt = on.project(b, "kills", &files);
        let socket = on.root.socket(b);
        let w = wt.to_str().unwrap();
        // the CLI follows a check to its end unless it is told to start it and return
        let words = ["jobs", "check", w, "tag=kills", "--detach"];
        let (rc, text) = cli(b, &on.root, &on.bin, &wt, &words);
        assert_eq!(rc, 0, "{text}");
        step("the check is started");
        let runs = |b: &saman::Blocking| {
            let listed = ask(b, &socket, "exec/list", json!({}))?;
            let all = listed["result"]["jobs"].as_array()?;
            all.iter()
                .find(|j| j["tag"] == "kills" && j["status"] == "running")
                .map(|j| (j["id"].clone(), j["attempt"].to_string()))
        };
        // "running" is every phase past the queue: the first end comes only once the command has said its line, so each
        // end finds a command that runs. An end before that is a launch's, which has rows of its own
        let (id, attempt) = skuld::wait_until("the check's job runs", 300, || runs(b));
        step(&format!("the check's job runs, attempt {attempt}"));
        skuld::wait_until("the check's command says its line", 120, || {
            let said = ask(b, &socket, "exec/log", json!({"id": id, "tail": 4096}))?;
            said.to_string().contains(SAID).then_some(())
        });
        step("the check's command runs");
        let mut pid = crate::fleet_hub::jobs_service(b, &socket, 0);
        for end in 1..=3 {
            // the service is the one to go when memory runs out: it has the service's value, or the hub's when that is higher
            // already (a container can start its processes high)
            let score = |pid: u64| {
                let pid = i32::try_from(pid).expect("a pid");
                let text = crate::fleet_hub::read_of(b, pid, "oom_score_adj");
                text.trim().parse::<i32>().expect("a value")
            };
            let hub = score(u64::from(on.hub.pid()));
            assert_eq!(score(pid), hub.max(500), "end {end}: the hub has {hub}");
            let gone = i32::try_from(pid).expect("a pid");
            // SAFETY: a signal to the process that the hub names as its jobs service; no memory is touched
            assert_eq!(unsafe { libc::kill(gone, libc::SIGKILL) }, 0);
            pid = crate::fleet_hub::jobs_service(b, &socket, pid);
            let (_, attempt) = skuld::wait_until("the job runs on", 120, || runs(b));
            step(&format!("the job runs on after end {end}, attempt {attempt}"));
        }
        let (out, results) = on.check(b, &wt, "kills", &[]);
        assert_eq!(results, ["ok rc=0"]);
        step("the check is green");
        let log = eitri::fs::read_to_string(b, out.join("ok.log")).unwrap_or_default();
        assert_eq!(log.matches(SAID).count(), 1, "the command's starts: {log:?}");
        let (_root, store, ran) = on.end(b);
        assert_eq!(ran.len(), 1, "one job ran on rone: {:?}", store.jobs());
        let job = store.jobs().into_iter().find(|j| j.id == ran[0]).unwrap();
        assert_eq!(job.attempt, 1, "{:#?}", store.events(&job.id));
    })
    .unwrap();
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
        let on = on_a_runner(b);
        // one stage that needs no tool, in the runner's base image
        let pack = format!(
            "jobs = 1\nproject = \"real-path\"\ndefault-pipeline = \"all\"\n\n[toolchains.base]\nimage = \"{}\"\n\n\
             [[stage]]\nname = \"ok\"\ntoolchain = \"base\"\nrun = [\"echo\", \"{RAN}\"]\ninputs = [\"README\"]\n\n\
             [pipelines]\nall = [\"ok\"]\n",
            on.image
        );
        let wt = on.project(
            b,
            "real-path",
            &[("README", "real path\n"), (".drgnx/jobs.toml", &pack)],
        );
        let (out, results) = on.check(b, &wt, "rp", &[]);
        assert_eq!(results, ["ok rc=0"]);
        // the line the stage printed on r1 came back in its log
        let log = eitri::fs::read_to_string(b, out.join("ok.log")).unwrap_or_default();
        assert!(
            log.contains(RAN),
            "the stage's log in {}: {log:?}",
            out.display()
        );
        // the stage's job ended as a pass, and it ran on the runner
        let (_root, store, ran) = on.end(b);
        assert_eq!(ran.len(), 1, "one job ran on rone: {:?}", store.jobs());
        let job = store.jobs().into_iter().find(|j| j.id == ran[0]).unwrap();
        let end = job.phase.ended().expect("the job ended");
        assert_eq!(end.verdict, forseti::Verdict::Pass, "{:?}", job.phase);
    })
    .unwrap();
}

/// [C] What a preset gives a stage, on a real runner: the same stage twice, on two presets that differ in one program. With
/// the programs that the image has, the look passes and the command runs with the preset's cache mounted where its variable
/// says; with one more, the job ends before the command, and its log names the program, the image and the line to write.
#[test]
#[ignore = "fleet"]
fn a_presets_tools_and_cache_reach_a_stage_on_a_real_runner() {
    saman::entry(|b| {
        let on = on_a_runner(b);
        let preset = |tools: &str| {
            format!(
                "tools = [{tools}]\n\n[caches.things]\nkind = \"other\"\nenv = {{ THINGS = \"{{cache:things}}\" }}\n"
            )
        };
        let stage = |name: &str| {
            format!(
                "[[stage]]\nname = \"{name}\"\ntoolchain = \"base\"\npreset = \"{name}\"\ncaches = [\"things\"]\n\
                 run = [\"sh\", \"look.sh\"]\ninputs = [\"look.sh\"]\n\n"
            )
        };
        let pack = format!(
            "jobs = 1\nproject = \"preset-fields\"\n\n[toolchains.base]\nimage = \"{}\"\n\n{}{}",
            on.image,
            stage("has"),
            stage("lacks")
        );
        // field 5 of a line of mountinfo is the place of the mount
        let look = "set -eu\necho 'the command ran'\nwhile read -r _ _ _ _ at _; do\n\
                    [ \"$at\" != \"$THINGS\" ] || echo 'the cache is mounted'\ndone < /proc/self/mountinfo\n\
                    echo one > \"$THINGS/one\"\n";
        let wt = on.project(
            b,
            "preset-fields",
            &[
                (".drgnx/jobs.toml", &pack),
                (".drgnx/presets/has.toml", &preset("\"sh\"")),
                (
                    ".drgnx/presets/lacks.toml",
                    &preset("\"sh\", \"no-such-tool\""),
                ),
                ("look.sh", look),
            ],
        );
        let run = |stage: &str| {
            let (out, rc, text) = on.try_check(b, &wt, stage, &[stage]);
            let log = eitri::fs::read_to_string(b, out.join(format!("{stage}.log")))
                .unwrap_or_else(|e| format!("no log: {e}"));
            (rc, format!("{text}\n{stage}.log:\n{log}"))
        };
        let (has, passed) = run("has");
        let (lacks, ended) = run("lacks");
        let all = format!("{passed}\n{ended}\n{}", hub_log(b, &on.root));
        // its hex digits: the runner writes the algorithm with another sign after it
        let digest = on.digest.rsplit(':').next().unwrap().to_string();
        on.end(b);
        assert_eq!(has, 0, "{all}");
        assert!(passed.contains("the cache is mounted"), "{all}");
        assert_ne!(lacks, 0, "{all}");
        for words in [
            "toolcheck: the image has no no-such-tool",
            "tools = [...]",
            &digest,
        ] {
            assert!(ended.contains(words), "no {words:?}: {all}");
        }
        assert!(!ended.contains("the command ran"), "{all}");
    })
    .unwrap();
}

/// The time for the runner's last job (its health check) to end before a `remove`, in seconds.
const LAST_JOB_S: u64 = 120;

/// [C] A link's close on a real sshd that takes no more sessions than one link has (`MaxSessions 3`): `runner bench`
/// (which closes the link, runs its own command on the sessions and links again) and `runner remove` (which closes it for
/// good, once the runner has no job) each find the sessions free, the folder has one `serve` at a time, and no close
/// reached its bound. A close that returned before the sessions ended gets "no more sessions" from this sshd.
/// `runner check` closes no live link, so it is not here.
#[test]
#[ignore = "fleet"]
fn a_step_after_a_closed_link_finds_the_sessions_free() {
    saman::entry(|b| {
        // the file that `fleet.sh` gives sshd, where `runner` can read it
        let limit = on_r1(b, "cat /fleet/sshd.conf");
        assert!(
            limit.contains("MaxSessions 3\n"),
            "this row needs `fleet.sh up --max-sessions 3`: {limit}"
        );
        let on = on_a_runner(b);
        let top = on.root.dir.path();
        // the processes named `sleipnir` alone: the shell that asks has the folder's name in its words too
        let serves = |b: &saman::Blocking| -> Vec<String> {
            on_r1(b, "pgrep -a -x sleipnir || true")
                .lines()
                .filter(|l| l.contains(" serve ") && l.contains(&on.runner_root))
                .map(String::from)
                .collect()
        };
        let first = serves(b);
        assert_eq!(first.len(), 1, "one serve after the add: {first:?}");
        let (rc, text) = cli(b, &on.root, &on.bin, top, &["runner", "bench", "rone"]);
        assert_eq!(rc, 0, "runner bench: {text}\n{}", hub_log(b, &on.root));
        let second = serves(b);
        assert_eq!(second.len(), 1, "one serve after the bench: {second:?}");
        assert_ne!(
            first, second,
            "the bench closed the link and made a new one"
        );

        // the health check that the new link makes due is a job there, and a runner with a job is not removed
        skuld::wait_until("the runner removed", LAST_JOB_S, || {
            let (rc, text) = cli(
                b,
                &on.root,
                &on.bin,
                top,
                &["runner", "remove", "rone", "--yes"],
            );
            assert!(
                rc == 0 || text.contains("job(s) are on rone"),
                "runner remove: {text}\n{}",
                hub_log(b, &on.root)
            );
            (rc == 0).then_some(())
        });
        assert_eq!(serves(b), Vec::<String>::new(), "no serve after the remove");
        let left = format!("test ! -e {} && echo gone", on.runner_root);
        assert_eq!(on_r1(b, &left), "gone");
        // a close at its bound is a warning, and the hub's stderr has each one
        let warned = on.hub.stderr_text(b);
        assert!(!warned.contains("did not end within"), "{warned}");
        on.end(b);
    })
    .unwrap();
}

/// The preset of the output-keyed row: its test programs are copies of `sh`, and its lists are one file.
const SHELL_TESTS: &str = r#"
[outputs.out]
path = "out"
point = { env = "OUT_DIR" }
mtime = true
reuse = "always"

[units]
command = ["printf", 'a a\nb b\n']
reader = "lines"
dialect = "args:{name}"

[results]
parser = "junit"
report = "out/junit.xml"

[unit-keys]
lists = "{out:out}/lists"
executables = ["sh", "-c", '''
set -eu
mkdir -p "$OUT_DIR/lists"
for u in a b; do printf '%s\ttest\t%s\n' "$u" "$OUT_DIR/$u-test"; done | tee "$OUT_DIR/lists/programs"
''']
view-hook = { env = { x86_64 = "TEST_RUNNER", aarch64 = "TEST_RUNNER" } }
"#;

/// The build step: says whether its folder is warm and whether lists of an earlier job are in it, then makes the programs.
const BUILD: &str = r#"set -eu
[ ! -e "$OUT_DIR/a-test" ] || echo "the folder is warm"
[ ! -e "$OUT_DIR/lists" ] || echo "the lists of an earlier job are here"
for u in a b; do cp "$(readlink -f /bin/sh)" "$OUT_DIR/$u-test"; done
echo "the build ran"
"#;

/// The run step: starts each listed program (of the units or rows named, else all) as the preset's hook says, and writes the
/// report. A unit's one test reads its own folder and finds the other unit's away.
const RUN: &str = r#"set -eu
cases=
bad=0
while IFS="$(printf '\t')" read -r u kind exe; do
  named=$([ $# = 0 ] && echo yes || echo no)
  for want in "$@"; do case $want in "$u" | "$u::reads") named=yes ;; esac; done
  [ $named = yes ] || continue
  other=$([ $u = a ] && echo b || echo a)
  if $TEST_RUNNER "$exe" -c "read -r x < $u/data && [ ! -e $other/data ] && echo \"\$x\""; then
    echo "PASS $u::reads"
    cases="$cases<testcase classname=\"$u\" name=\"reads\" time=\"0.01\"/>"
  else
    echo "FAIL $u::reads"
    bad=1
    cases="$cases<testcase classname=\"$u\" name=\"reads\" time=\"0.01\"><failure message=\"view\"/></testcase>"
  fi
done < "$OUT_DIR/lists/programs"
echo "<testsuites><testsuite name=\"units\">$cases</testsuite></testsuites>" > "$OUT_DIR/junit.xml"
exit $bad
"#;

/// [C] Output keys on a real runner (docs/guide/job-packs.md, "Output keys"): a run of the whole stage records both units;
/// after a change in `b` a filtered run builds, runs exactly the test it names, in its view, and records nothing, with the
/// reason in `jobs why`; the next whole run finds the record of `a` and runs `b`, which the filtered run did not record.
/// The build of each later run finds the folder warm and no lists of the job before it. The stage's units and parser are its
/// preset's. A last run, whose filter names no test, does not pass and says that it ran no row.
///
/// It covers the runner's own path only. Not in it: the `prepare` of a stage with `deps`, cargo's listing of programs, and
/// nextest's run from the lists and its use of the runner variable. The `cargo` preset has those.
#[test]
#[ignore = "fleet"]
fn a_filtered_run_of_an_output_keyed_stage_records_nothing() {
    saman::entry(|b| {
        let on = on_a_runner(b);
        let pack = format!(
            "jobs = 1\nproject = \"output-keys\"\ndefault-pipeline = \"all\"\n\n[toolchains.base]\nimage = \"{}\"\n\n\
             [[stage]]\nname = \"u\"\ntoolchain = \"base\"\npreset = \"shell-tests\"\nsplit = \"units\"\nkeys = \"output\"\n\
             build = [\"sh\", \"build.sh\"]\nrun = [\"sh\", \"run.sh\", \"{{rows}}\"]\nselect = \"args:{{name}}\"\n\n\
             [pipelines]\nall = [\"u\"]\n",
            on.image
        );
        let wt = on.project(
            b,
            "output-keys",
            &[
                (".drgnx/jobs.toml", &pack),
                (".drgnx/presets/shell-tests.toml", SHELL_TESTS),
                ("build.sh", BUILD),
                ("run.sh", RUN),
                ("a/data", "a one\n"),
                ("b/data", "b one\n"),
            ],
        );
        // each check goes on whatever the one before it did: a failure below prints what all of them left
        let run = |tag: &str, stages: &[&str]| -> Ran {
            let (out, rc, text) = on.try_check(b, &wt, tag, stages);
            Ran::read(b, tag, &out, rc, text)
        };
        let whole = run("whole", &[]);
        eitri::fs::write(b, wt.join("b/data"), "b two\n").unwrap();
        let filtered = run("filtered", &["u=b::reads"]);
        let again = run("again", &[]);
        let nothing = run("nothing", &["u=no::such"]);
        let warned = on.hub.stderr_text(b);
        let (root, store, ran) = on.end(b);
        let why: Vec<Vec<String>> = ran.iter().map(|j| store.output_why(j)).collect();

        let plans: Vec<String> = ran
            .iter()
            .map(|j| match store.plan_of(j) {
                Some(p) => format!(
                    "{j}: {} units listed, {} to record, {} with a pass at their output key, off: {:?}",
                    p.units.len(),
                    p.record.len(),
                    p.tree_only.len(),
                    p.off
                ),
                None => format!("{j}: no plan kept"),
            })
            .collect();
        let left: Vec<String> = [&whole, &filtered, &again, &nothing]
            .map(Ran::text)
            .to_vec();
        let all = format!(
            "{}\nplans: {plans:#?}\nwhy: {why:#?}\nthe hub's stderr: {warned}\n{}",
            left.join("\n"),
            hub_log(b, &root)
        );
        for (r, want) in [
            (&whole, &["a::reads", "b::reads"][..]),
            (&filtered, &["b::reads"]),
            // `a` has its record of the first run, `b` has none of the filtered one
            (&again, &["b::reads"]),
        ] {
            assert_eq!(r.rc, 0, "{}: {all}", r.tag);
            let log = r.log.as_deref().unwrap_or_else(|e| panic!("{}: {e}\n{all}", r.tag));
            assert_eq!(rows(log), want, "{}: {all}", r.tag);
            assert!(log.contains("the build ran"), "{}: {all}", r.tag);
            if r.tag != "whole" {
                assert!(log.contains("the folder is warm"), "{}: {all}", r.tag);
                assert!(
                    !log.contains("the lists of an earlier job are here"),
                    "{}: {all}",
                    r.tag
                );
            }
        }
        assert!(filtered.log.as_ref().unwrap().contains("b two"), "{all}");
        assert_ne!(nothing.rc, 0, "a filter that names no test passed: {all}");
        assert!(
            nothing.text().contains("ran 0 rows"),
            "a filter that names no test says so: {all}"
        );
        assert_eq!(ran.len(), 4, "{all}");
        assert!(
            !why[0].iter().any(|l| l.contains("no pass record")),
            "the whole run records: {all}"
        );
        for filter in [&why[1], &why[3]] {
            assert_eq!(
                *filter,
                ["no pass record for this run: a filtered run records nothing"],
                "{all}"
            );
        }
    })
    .unwrap();
}

/// The run step of the declared-key row: says which units it was given (none: all), and passes the one test of each.
const RUN_UNITS: &str = r#"set -eu
echo "the command ran for: ${*:-all}"
[ $# != 0 ] || set -- a b c
for u in "$@"; do read -r _ < "$u/data"; echo "PASS $u::reads"; done
"#;

/// [C] A stage that lists its units, on a real runner with the declared keys (docs/guide/job-packs.md, "Pass records"). The
/// listing is a script that the stage's `inputs` do not name, so a change of it alone moves no file of a unit's key:
/// - a listing of three units runs them all, and the same tree again is answered by their records with no job;
/// - a tree that differs only in the script's comment lists again and runs nothing: the records stand;
/// - a change in `b` runs `b` alone;
/// - a listing that fails is red with its words, and the command does not run, although each unit has a record;
/// - a listing that loses `b` runs whole, and the check says why nothing is recorded (two units stay in the list: a
///   project of one unit owns every row of its report).
///
/// Not in it: cargo's own listing, and a listing on the machine of a host stage.
#[test]
#[ignore = "fleet"]
fn a_stage_lists_its_units_on_a_real_runner() {
    saman::entry(|b| {
        let on = on_a_runner(b);
        let pack = format!(
            "jobs = 1\nproject = \"unit-listing\"\ndefault-pipeline = \"all\"\n\n[toolchains.base]\nimage = \"{}\"\n\n\
             [[stage]]\nname = \"u\"\ntoolchain = \"base\"\nsplit = \"units\"\n\
             units = {{ command = [\"sh\", \"list.sh\"], reader = \"lines\", dialect = \"args:{{name}}\" }}\n\
             run = [\"sh\", \"run.sh\", \"{{rows}}\"]\nselect = \"args:{{name}}\"\n\
             parser = 'regex:^(?P<verdict>PASS|FAIL|SKIP) (?P<name>\\S+)'\n\
             inputs = [\"a/**\", \"b/**\", \"c/**\", \"run.sh\"]\n\n\
             [pipelines]\nall = [\"u\"]\n",
            on.image
        );
        let units = "echo 'a a'\necho 'b b'\necho 'c c'\n";
        let wt = on.project(
            b,
            "unit-listing",
            &[
                (".drgnx/jobs.toml", &pack),
                ("list.sh", units),
                ("run.sh", RUN_UNITS),
                ("a/data", "a one\n"),
                ("b/data", "b one\n"),
                ("c/data", "c one\n"),
            ],
        );
        // each check goes on whatever the one before it did: a failure below prints what all of them left
        let run = |tag: &str, change: Option<(&str, &str)>| -> Ran {
            if let Some((path, text)) = change {
                eitri::fs::write(b, wt.join(path), text).unwrap();
            }
            let (out, rc, text) = on.try_check(b, &wt, tag, &[]);
            Ran::read(b, tag, &out, rc, text)
        };
        let whole = run("whole", None);
        let same = run("same", None);
        let commented = format!("# the units\n{units}");
        let listed = run("listed", Some(("list.sh", &commented)));
        let part = run("part", Some(("b/data", "b two\n")));
        let broken = "echo 'no such project' >&2\nexit 3\n";
        let failed = run("failed", Some(("list.sh", broken)));
        let short = run("short", Some(("list.sh", "echo 'a a'\necho 'c c'\n")));
        let (root, _store, ran) = on.end(b);

        let left: Vec<String> = [&whole, &same, &listed, &part, &failed, &short]
            .map(Ran::text)
            .to_vec();
        let all = format!(
            "{}\nthe jobs that ran on the runner: {ran:?}\n{}",
            left.join("\n"),
            hub_log(b, &root)
        );
        const COMMAND: &str = "the command ran for:";
        const REUSED: &str = "reused pass from job";
        const EACH: &[&str] = &["a::reads", "b::reads", "c::reads"];
        for (r, command, want) in [
            (&whole, "all", EACH),
            (&part, "b", &["b::reads"]),
            (&short, "all", EACH),
        ] {
            assert_eq!(r.rc, 0, "{}: {all}", r.tag);
            let log = r.log.as_deref().unwrap_or_else(|e| panic!("{}: {e}\n{all}", r.tag));
            assert!(
                log.contains(&format!("{COMMAND} {command}\n")),
                "{}: {all}",
                r.tag
            );
            assert_eq!(rows(log), want, "{}: {all}", r.tag);
        }
        // the records of all the units answer the same tree, and the check says so
        // (its folder has the log of the job that made them); three jobs ran a command: `whole`, `part` and `short`
        assert_eq!(same.rc, 0, "{all}");
        assert_eq!(ran.len(), 3, "{all}");
        assert!(
            same.text.contains(&format!("{REUSED} {}", ran[0])),
            "{all}"
        );
        // another tree has a job of its own, which lists the units and finds their records
        assert_eq!(listed.rc, 0, "{all}");
        assert!(!listed.text.contains(REUSED), "{all}");
        assert!(!listed.text().contains(COMMAND), "{all}");
        // a failed listing is a red of the stage (1), not a fault of the runner (75)
        assert_eq!(failed.rc, 1, "{all}");
        for words in ["u: listing failed: exit 3", "no such project"] {
            assert!(failed.summary.contains(words), "no {words:?}: {all}");
        }
        assert!(!failed.text().contains(COMMAND), "{all}");
        assert!(
            short
                .summary
                .contains("the report has tests of b, which the listing does not name"),
            "{all}"
        );
        for r in [&whole, &listed, &part] {
            assert!(!r.summary.contains("warning:"), "{}: {all}", r.tag);
        }
    })
    .unwrap();
}

/// The rows that a run of [`RUN`] or [`RUN_UNITS`] says passed.
fn rows(log: &str) -> Vec<String> {
    log.lines()
        .filter_map(|l| l.split_once("PASS ").map(|(_, row)| row.trim().to_string()))
        .collect()
}

/// What one `jobs check` of a row whose stage is `u` left in its folder.
struct Ran {
    tag: String,
    rc: i32,
    text: String,
    /// The stage's log, or why there is none: the folder's files.
    log: Result<String, String>,
    summary: String,
}

impl Ran {
    fn read(b: &saman::Blocking, tag: &str, out: &Path, rc: i32, text: String) -> Ran {
        let read = |name: &str| {
            eitri::fs::read_to_string(b, out.join(name)).map_err(|e| {
                let files: Vec<PathBuf> = eitri::fs::read_dir(b, out)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|f| f.path())
                    .collect();
                format!("no {name} ({e}); the files of {}: {files:?}", out.display())
            })
        };
        Ran {
            tag: tag.into(),
            rc,
            text,
            log: read("u.log"),
            summary: read("summary.txt").unwrap_or_else(|e| e),
        }
    }

    fn text(&self) -> String {
        let log = match &self.log {
            Ok(l) => l,
            Err(e) => e,
        };
        format!(
            "== {}: rc {}\n{}\nsummary.txt:\n{}\nu.log:\n{log}",
            self.tag, self.rc, self.text, self.summary
        )
    }
}
