//! A Mac runner end to end (design §10's macOS CI rows, `#[ignore = "macos-runner"]`): the hub's own registry and
//! queue add the CI host's `drgnx-runner` account over its localhost `sshd` (the own-machine refusal is the hub's boot
//! id, which these rows set apart), copy the bundle, link `serve`, run host jobs under the build profile, survive the
//! link's ssh master killed and a killed `serve`, see the watchdog kill a job past its grant with its double-forked child, and
//! `remove` the runner leaving nothing. The macOS lane makes the account, its Remote Login and a key, names the host
//! in `DRGNX_TEST_MAC_RUNNER` (an ssh alias for `drgnx-runner@localhost`) and the bundle's `sleipnir` in
//! `DRGNX_TEST_MAC_BUNDLE`, and runs `cargo nextest run -p ratatoskr --test it --run-ignored only -E 'test(mac_runner::)'`
//! (nextest runs one test at a time in a process of its own; docs/develop/ci.md, "macOS").
//!
//! Every row is [C]: a real `serve` and its jobs announce their state in frames, the queue's rows say where each job
//! is, and the row waits on that. No sleeps in the rows, no widened deadlines. The rows build on any unix (so Linux
//! type-checks them); only the macOS lane runs them.
#![cfg(all(unix, not(target_os = "android")))]

use crate::support::{self, BIN, Root};
use forseti::{Expect, JobSpec, Kind, Lane, Priority, Range, Weight};
use ratatoskr::runners::link::LinkEvent;
use ratatoskr::runners::local::{Admission, LocalRunner};
use ratatoskr::runners::queue::{Outcome, Placement, Queue, QueueCfg, SendMode, Submit};
use ratatoskr::runners::registry::{Cfg, MAC_BUNDLE, MemStore, Registry};
use ratatoskr::runners::sync::{self, Frozen, Visibility};
use ratatoskr::runners::transport::OpensshTransport;
use runstav::methods::runners::AddParams;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::mpsc::UnboundedReceiver;

/// How long a row waits on any one announced state before it fails.
const WAIT: u64 = 120;

/// How long a row's real hub may be held before the harness ends the row as hung.
const MAC_HUB_HELD: std::time::Duration = std::time::Duration::from_secs(600);
/// How long one `jobs check` of a row may take.
const MAC_CHECK_HELD: std::time::Duration = std::time::Duration::from_secs(360);

fn host() -> String {
    stig::var("DRGNX_TEST_MAC_RUNNER").expect("DRGNX_TEST_MAC_RUNNER: the macOS lane sets it")
}

/// SCRIPT's stdout as the runner account; panics when it fails.
fn sh(b: &saman::Blocking, script: &str) -> String {
    let out = ratatoskr::proc::Command::new("ssh")
        .args(["-o", "BatchMode=yes", &host(), script])
        .output(b)
        .expect("ssh");
    assert!(
        out.status.success(),
        "{script}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// SCRIPT's output as the runner account, whatever its exit (for a report written while a row fails).
fn sh_lossy(b: &saman::Blocking, script: &str) -> String {
    match ratatoskr::proc::Command::new("ssh")
        .args(["-o", "BatchMode=yes", &host(), script])
        .output(b)
    {
        Ok(out) => format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
        Err(e) => format!("ssh: {e}"),
    }
}

/// Ends what an earlier or a failed row left in the runner's account, which is the rows' own: its `serve`, its boxes
/// and its jobs' programs outlive a link and a hub by design. The brackets keep the patterns off this command's shell.
fn clean_runner(b: &saman::Blocking) {
    sh_lossy(
        b,
        "pkill -9 -f '[s]leipnir|[s]andbox-exec|q\\(a\\) x|[s]leep (6571|97)'; true",
    );
}

/// What a failing wait prints: the queue's rows and runner, what the links and the queue said, the hub's logs of the
/// jobs, and on the runner its attempt folders (their logs, results and job files), its other logs and its processes.
struct Report {
    q: Arc<Queue>,
    dir: PathBuf,
    ids: Vec<String>,
    root: Option<String>,
    said: Arc<std::sync::Mutex<Vec<String>>>,
}

impl Drop for Report {
    fn drop(&mut self) {
        // a report is for a failed wait: the unwind of the test's own thread is the one place a drop holds a token
        saman::unwinding(|b| self.print(b));
    }
}

impl Report {
    fn print(&self, b: &saman::Blocking) {
        annall::err_line("==== the report of a failed wait");
        annall::err_line(&format!(
            "-- the runner: {:?}",
            self.q.runner_on_owner("mac")
        ));
        for id in &self.ids {
            annall::err_line(&format!("-- {id}: {:?}", self.q.row_on_owner(id)));
            annall::err_line(&format!("-- {id}'s hub log: {}", log(b, &self.dir, id)));
        }
        {
            let said = saman::lock(&self.said);
            annall::err_line("-- the last of what the links and the queue said:");
            for s in said.iter().rev().take(60).rev() {
                annall::err_line(&format!("   {s}"));
            }
        }
        if let Some(root) = &self.root {
            annall::err_line(&sh_lossy(
                b,
                &format!(
                    "cd '{root}' || exit 0; echo '-- the root'; ls -la . run jobs 2>&1; \
                     for d in $(find jobs -mindepth 1 -maxdepth 1 -type d 2>/dev/null); do d=\"$d/\"; \
                       echo \"== $d\"; ls -la \"$d\"; \
                       for f in job-exec.log log result.json meta.json job.json job.sb; do \
                         if [ -f \"$d$f\" ]; then echo \"-- $f\"; tail -c 4000 \"$d$f\"; echo; fi; done; done; \
                     echo '-- other logs'; find . -maxdepth 3 -name '*.log' ! -path './jobs/*' \
                       -exec sh -c 'echo \"== $1\"; tail -c 4000 \"$1\"' _ {{}} \\; ; \
                     echo '-- processes'; ps -axo pid,ppid,pgid,etime,command | grep -E 'sleipnir|sandbox-exec' | grep -v grep"
                ),
            ));
        }
        annall::err_line("==== end of the report");
        // a failed row ends its job and its runner: the next one meets a clean Mac
        if self.root.is_some() {
            clean_runner(b);
        }
    }
}

fn now() -> u64 {
    skuld::host_now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// A temporary folder by its real path: macOS's one is reached through the link `/var`, and the stores write through no
/// link.
fn real_tempdir(b: &saman::Blocking) -> tempfile::TempDir {
    let tmp = eitri::fs::canonicalize(b, std::env::temp_dir()).unwrap();
    tempfile::Builder::new().tempdir_in(tmp).unwrap()
}

/// The bundle's `sleipnir` that the macOS lane built.
fn lane_bundle() -> PathBuf {
    stig::var("DRGNX_TEST_MAC_BUNDLE")
        .expect("DRGNX_TEST_MAC_BUNDLE: the lane sets it")
        .into()
}

/// The hub of a row: a registry and its queue on DIR, the bundle from the lane, and the queue's link events.
struct Hub {
    _owners: saman::tree::Tree,
    reg: Arc<Registry>,
    q: ratatoskr::runners::queue::TestQueue,
    events: UnboundedReceiver<LinkEvent>,
    outcomes: Vec<Outcome>,
    dir: PathBuf,
    ids: Vec<String>,
    root: Option<String>,
    said: Arc<std::sync::Mutex<Vec<String>>>,
}

impl Hub {
    async fn new(b: &saman::Blocking, dir: &Path, bundle: &Path) -> Hub {
        let bundles = dir.join("bundles");
        eitri::fs::create_dir_all(b, bundles.join(MAC_BUNDLE)).unwrap();
        eitri::fs::copy(b, bundle, bundles.join(MAC_BUNDLE).join("sleipnir")).unwrap();
        let run = dir.join("run");
        eitri::fs::create_dir_all(b, &run).unwrap();
        let (q, events) = Queue::for_test(
            b,
            QueueCfg {
                hub_id: "hub-mac-ci".into(),
                exec_root: dir.join("exec"),
                local: LocalRunner::new(b, Admission::Fixed(1), dir),
                store: dir.join("runtime.db"),
                disks: urdr::disk::Disks::default(),
            },
        );
        // as the hub's start does: a queue that has not run its restore holds every ask, and `add` then ends as "the job
        // store is too slow"
        q.restore_owned(Default::default(), Default::default())
            .await
            .unwrap();
        let owners = saman::tree::Tree::strict("mac-runner-test", saman::tree::Mode::InOrder);
        let reg = Arc::new(Registry::new(Cfg {
            transport: Arc::new(OpensshTransport::new(&run)),
            store: Arc::new(MemStore::default()),
            queue: q.clone(),
            hub_id: "hub-mac-ci".into(),
            // the CI host is the hub's own machine: a boot id of its own lets it be added as a runner
            hub_boot_id: "a-hub-elsewhere".into(),
            runtime_dir: run,
            bundles,
            bundle_foreign: None,
            images: Arc::new(Vec::new),
            toolchains: Arc::new(Vec::new),
        }));
        reg.start(&owners);
        Hub {
            _owners: owners,
            reg,
            q,
            events,
            outcomes: vec![],
            dir: dir.to_path_buf(),
            ids: vec![],
            root: None,
            said: Arc::default(),
        }
    }

    /// A guard that prints the [`Report`] if the row panics while it is held.
    fn report(&self) -> Report {
        Report {
            q: self.q.clone(),
            dir: self.dir.clone(),
            ids: self.ids.clone(),
            root: self.root.clone(),
            said: self.said.clone(),
        }
    }

    /// Submits S (its id named in a failing wait's report).
    fn submit(&mut self, s: Submit) {
        self.ids.push(s.id.clone());
        self.q.submit_on_owner(s, now());
    }

    /// The runner added as NAME with its root at ROOT (under the account's home), in rotation. The CI host is
    /// `dedicated`: no one works on it, and its 7 GB less a workstation's 4 GB user reserve and floor leaves no
    /// memory for jobs (round 17: `-256 MiB is free for jobs`, so nothing was offered).
    async fn add(&mut self, name: &str, root: &str) -> serde_json::Value {
        self.root = Some(root.to_string());
        let p: AddParams = serde_json::from_value(json!({
            "host": host(), "trust": "mine", "name": name, "role": "dedicated", "root": root,
        }))
        .unwrap();
        let view = self.reg.add(p).await.expect("the Mac is added");
        let view = serde_json::to_value(view).unwrap();
        self.drive(&format!("{name} ready"), |q, _| {
            q.runner_on_owner(name)
                .filter(|r| r.state.is_ready())
                .map(|_| ())
        })
        .await;
        view
    }

    /// Drains the link events into the queue, ticks it, and returns what CHECK makes of it, within the wait. A lost
    /// link fails the row.
    async fn drive<T>(
        &mut self,
        what: &str,
        check: impl FnMut(&Queue, &[Outcome]) -> Option<T>,
    ) -> T {
        self.drive_lost(what, false, check).await
    }

    /// [`Self::drive`]; with LOST_OK a lost link is taken into the queue too.
    async fn drive_lost<T>(
        &mut self,
        what: &str,
        lost_ok: bool,
        mut check: impl FnMut(&Queue, &[Outcome]) -> Option<T>,
    ) -> T {
        let _report = self.report();
        let (q, events, outcomes, said) = (
            &self.q,
            &mut self.events,
            &mut self.outcomes,
            self.said.clone(),
        );
        let note = |s: String| {
            saman::lock(&said).push(s.chars().take(600).collect());
        };
        skuld::wait_until_async(what, WAIT, || {
            while let Ok(ev) = events.try_recv() {
                note(format!("link: {ev:?}"));
                if let LinkEvent::Lost { why, .. } = &ev {
                    assert!(lost_ok, "the link was lost waiting for {what}: {why}");
                }
                let got = q.on_link(ev, now());
                got.iter().for_each(|o| note(format!("queue: {o:?}")));
                outcomes.extend(got);
            }
            let got = q.tick(now()).outcomes;
            got.iter().for_each(|o| note(format!("queue: {o:?}")));
            outcomes.extend(got);
            std::future::ready(check(q, outcomes))
        })
        .await
    }

    /// Job ID's result, once its runner sent it.
    async fn result(&mut self, id: &str) -> serde_json::Value {
        self.drive(&format!("{id}'s result"), |_, o| {
            o.iter().find_map(|o| match o {
                Outcome::Done { id: x, result, .. } if x == id => Some(result.clone()),
                _ => None,
            })
        })
        .await
    }

    /// Waits until job ID runs on NAME.
    async fn running(&mut self, id: &str, name: &str) {
        self.drive(&format!("{id} running on {name}"), |q, _| {
            q.row_on_owner(id)
                .filter(|r| r.machine.as_deref() == Some(name) && r.attempt.is_some())
                .map(|_| ())
        })
        .await;
    }
}

/// A private project in DIR with one committed file.
fn project(b: &saman::Blocking, dir: &Path) -> (PathBuf, PathBuf) {
    let work = dir.join("work");
    eitri::fs::create_dir_all(b, &work).unwrap();
    git(b, &work, &["init", "-q"]);
    eitri::fs::write(b, work.join("hello.txt"), "hello from the hub\n").unwrap();
    git(b, &work, &["add", "-A"]);
    git(b, &work, &["commit", "-qm", "hello"]);
    (work, dir.join("blobs"))
}

fn freeze(b: &saman::Blocking, work: &Path, blobs: &Path) -> Frozen {
    sync::freeze(b, work, &[], Visibility::Private, false, blobs).expect("the inputs freeze")
}

/// The user's git in DIR: no system or global config, a fixed identity.
fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) -> String {
    let out = ratatoskr::proc::Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .output(b)
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// Job ID: SCRIPT on a Mac, in the project's tree, with a grant of MEM_MIB.
fn job(id: &str, script: &str, frozen: Frozen, mem_mib: u64) -> Submit {
    let trust = frozen.trust(&[]);
    let spec = JobSpec {
        name: id.into(),
        kind: Kind::Test,
        weight: Weight::Light,
        suite: None,
        tree: frozen.worktree.clone(),
        cwd: PathBuf::from("."),
        command: vec!["/bin/sh".into(), "-c".into(), script.into()],
        select: None,
        needs: vec![],
        inputs_extra: vec![],
        inputs_outside: vec![],
        features: vec![],
        cores: Range { min: 1, max: 1 },
        mem_mib: Range {
            min: 64,
            max: mem_mib,
        },
        disk_gib: 0,
        timeout_s: 600,
        restartable: false,
        writes_tree: false,
        for_user: None,
        gate: None,
        expect: Expect::default(),
        outputs: vec![],
        state: vec![],
        on: None,
        lane: Lane::Work,
        fresh: false,
        stop_on_red: false,
        project: "p".into(),
        role: Default::default(),
        trust,
        keys: vec![],
        local_only: false,
        writes: vec![],
        derived: Default::default(),
        artifacts: Default::default(),
        os: forseti::Os::Macos,
    };
    Submit {
        id: id.into(),
        session: Some("s1".into()),
        own: Priority::P3,
        spec,
        place: Placement {
            send: SendMode::All,
            ..Placement::default()
        },
        pending: serde_json::Value::Null,
        inputs: Some(frozen),
    }
}

fn log(b: &saman::Blocking, dir: &Path, id: &str) -> String {
    eitri::fs::read_to_string(b, dir.join("exec").join(id).join("log")).unwrap_or_default()
}

/// The account's home, and a root of the row's own under it.
fn root(b: &saman::Blocking, name: &str) -> String {
    clean_runner(b);
    let home = sh(b, "printf %s \"$HOME\"");
    let root = format!("{home}/.drgnx-mr-{name}.noindex");
    sh(b, &format!("rm -rf '{root}'"));
    root
}

/// A Rust project of one test and no dependency: its stage runs `cargo test` with the toolchain the Mac runner was
/// told to install, and reads cargo's lines as rows.
const RUST: &[(&str, &str)] = &[
    (
        ".drgnx/jobs.toml",
        r#"jobs = 1
project = "mac-rust"

[[stage]]
name = "test"
os = "macos"
# a Mac stage writes only its temporary folder and its output folders, never its tree
run = ["sh", "-c", 'CARGO_TARGET_DIR="$TMPDIR/target" exec cargo test --offline --locked']
parser = 'regex:^test (?P<name>\S+) \.\.\. (?P<verdict>ok|FAILED|ignored)$'

[pipelines]
default = ["test"]
"#,
    ),
    (
        "Cargo.toml",
        "[package]\nname = \"mac-rust\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    ),
    (
        "Cargo.lock",
        "# This file is automatically @generated by Cargo.\n# It is not intended for manual editing.\nversion = 4\n\n[[package]]\nname = \"mac-rust\"\nversion = \"0.1.0\"\n",
    ),
    (
        "src/lib.rs",
        "#[test]\nfn adds_on_this_mac() {\n    assert_eq!(std::env::consts::OS, \"macos\");\n}\n",
    ),
];

/// The project of the real path's rows: stages for a Mac that pass (saying where they ran), fail, and stay until
/// stopped.
const SMALL: &str = r#"jobs = 1
project = "mac-small"

[[stage]]
name = "unit"
os = "macos"
run = ["sh", "-c", "uname -s && cat hello.txt"]
parser = "exit"

[[stage]]
name = "red"
os = "macos"
run = ["sh", "-c", "echo the red stage ran; exit 3"]
parser = "exit"

[[stage]]
name = "slow"
os = "macos"
run = ["sh", "-c", "sleep 6571"]
parser = "exit"

[[stage]]
name = "wait"
os = "macos"
run = ["sh", "-c", "sleep 97 && echo survived"]
parser = "exit"

[pipelines]
default = ["unit"]
"#;

/// A real hub (the test-hooks build, its boot id set apart from this machine's) on a root of its own, with this Mac's
/// runner account added through the CLI as the runner `mac`.
struct OnMac {
    root: Root,
    hub: support::Hub,
}

impl OnMac {
    fn new(b: &saman::Blocking) -> OnMac {
        let mut root = Root::new(b);
        let bundles = root.dir.path().join("bundles");
        eitri::fs::create_dir_all(b, bundles.join(MAC_BUNDLE)).unwrap();
        let bundle =
            stig::var("DRGNX_TEST_MAC_BUNDLE").expect("DRGNX_TEST_MAC_BUNDLE: the lane sets it");
        eitri::fs::copy(b, &bundle, bundles.join(MAC_BUNDLE).join("sleipnir")).unwrap();
        root.extra.extend([
            ("DRGNX_TEST_HUB_BOOT_ID".into(), "a-hub-elsewhere".into()),
            ("DRGNX_RUNNER_BUNDLES".into(), bundles.display().to_string()),
        ]);
        // the hub reaches the runner account with the lane's ssh entry (its key's path is absolute)
        let mine = PathBuf::from(stig::var(stig::HOME_VAR).expect("a home")).join(".ssh");
        let ssh = root.dir.path().join("h/.ssh");
        eitri::fs::create_dir_all(b, &ssh).unwrap();
        for f in ["config", "known_hosts"] {
            eitri::fs::copy(b, mine.join(f), ssh.join(f)).unwrap_or_else(|e| panic!("{f}: {e}"));
        }
        // a row on a real Mac adds a runner and runs real jobs on it: one of 3 cores takes longer than the hub of a
        // row on this machine is given
        root.hung_after = MAC_HUB_HELD;
        let mut hub = support::Hub::start_from(b, Path::new(BIN), &root, 1, &[]);
        hub.wait_ready(b, &root.socket(b));
        // No CLI child of a row may start a hub of its own, also when the row's hub was killed or the row failed: such a
        // hub stays linked to the Mac and fails the next row. `ensure` starts none while the update's lock cannot be
        // read, and a link is never followed to a lock.
        let data = root.dir.path().join("d");
        eitri::fs::symlink(b, data.join("no-lock"), data.join("update.lock")).unwrap();
        // a row that the harness ended as hung ran no cleanup of its own
        clean_runner(b);
        let mac = OnMac { root, hub };
        let top = mac.root.dir.path().to_path_buf();
        let runner = host();
        mac.ok(
            b,
            &top,
            &[
                "runner",
                "add",
                &runner,
                "--trust",
                "mine",
                "--name",
                "mac",
                "--role",
                "dedicated",
            ],
        );
        mac
    }

    /// `ratatoskr ARGS` in DIR against this hub: its exit code and its output.
    fn cli(&self, b: &saman::Blocking, dir: &Path, args: &[&str]) -> (i32, String) {
        let out = ratatoskr::proc::Command::new(BIN)
            .args(args)
            .env_clear()
            .envs(self.root.vars())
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

    /// [`Self::cli`] that must succeed: its output.
    fn ok(&self, b: &saman::Blocking, dir: &Path, args: &[&str]) -> String {
        let (rc, text) = self.cli(b, dir, args);
        assert_eq!(
            rc,
            0,
            "ratatoskr {args:?}: {text}\n{}",
            self.hub.stderr_text(b)
        );
        text
    }

    /// A git project of FILES, added to the hub; its folder.
    fn project(&self, b: &saman::Blocking, name: &str, files: &[(&str, &str)]) -> PathBuf {
        let wt = self.root.dir.path().join(name);
        for (path, text) in files {
            let path = wt.join(path);
            eitri::fs::create_dir_all(b, path.parent().unwrap()).unwrap();
            eitri::fs::write(b, path, text).unwrap();
        }
        git(b, &wt, &["init", "-q"]);
        git(b, &wt, &["add", "-A"]);
        git(b, &wt, &["commit", "-qm", name]);
        let w = wt.display().to_string();
        self.ok(b, &wt, &["jobs", "project", "add", &w, "--name", name]);
        wt
    }

    /// `jobs check` of WT's STAGE under TAG to its end: its exit code, and what it said with its summary and logs.
    fn check(&self, b: &saman::Blocking, wt: &Path, tag: &str, stage: &str) -> (i32, String) {
        let out = self.root.dir.path().join(format!("out-{tag}"));
        let (w, o) = (wt.display().to_string(), out.display().to_string());
        let tag = format!("tag={tag}");
        let ran = ratatoskr::proc::Command::new(BIN)
            .args(["jobs", "check", &w, &tag, stage, "--wait", "--out", &o])
            .env_clear()
            .envs(self.root.vars())
            .current_dir(wt)
            // the row's own bound, under the harness's: a check that hangs still says what the queue and the Mac see
            .deadline(MAC_CHECK_HELD)
            .output(b)
            .unwrap_or_else(|e| panic!("jobs check {stage}: {e}\n{}", self.held(b, wt)));
        let rc = ran.status.code().unwrap_or(-1);
        let mut text = format!(
            "{}{}",
            String::from_utf8_lossy(&ran.stdout),
            String::from_utf8_lossy(&ran.stderr)
        );
        for entry in eitri::fs::read_dir(b, &out).into_iter().flatten().flatten() {
            text.push_str(&eitri::fs::read_to_string(b, entry.path()).unwrap_or_default());
        }
        (rc, text)
    }

    /// What a check that hangs leaves to read: the queue's jobs with why they wait, the hub's log, and on the Mac the
    /// runner account's processes with the open files and a sample of its `serve`.
    fn held(&self, b: &saman::Blocking, wt: &Path) -> String {
        let (_, jobs) = self.cli(b, wt, &["jobs", "--once"]);
        let on_mac = "ps -axo pid,ppid,etime,stat,command; for p in $(pgrep -f 'sleipnir serve'); do lsof -p $p; \
                      sample $p 3 -file /dev/stdout; done";
        let mac = ratatoskr::proc::Command::new("ssh")
            .args([host().as_str(), on_mac])
            .env_clear()
            .envs(self.root.vars())
            .deadline(std::time::Duration::from_secs(60))
            .output(b)
            .map_or_else(
                |e| format!("the Mac did not answer: {e}"),
                |o| String::from_utf8_lossy(&o.stdout).into_owned(),
            );
        format!(
            "== jobs\n{jobs}\n== hub\n{}\n== mac\n{mac}",
            self.hub.stderr_text(b)
        )
    }

    /// The project of [`SMALL`], added to the hub.
    fn small(&self, b: &saman::Blocking) -> PathBuf {
        self.project(
            b,
            "mac-small",
            &[
                (".drgnx/jobs.toml", SMALL),
                ("hello.txt", "hello from the hub\n"),
            ],
        )
    }
}

mod rows {
    use super::*;

    /// [D] The rows' own hub answers what `add` asks of its queue: a queue that has not run its restore holds every ask,
    /// and `add` then ends as "the job store is too slow" on the Mac alone. This row needs no Mac, so it runs anywhere.
    #[test]
    fn a_rows_hub_answers_what_an_add_asks_of_its_queue() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let dir = real_tempdir(b);
                let bundle = dir.path().join("sleipnir");
                eitri::fs::write(b, &bundle, "a bundle").unwrap();
                let hub = Hub::new(b, dir.path(), &bundle).await;
                hub.q.set_unproven("mac").await.unwrap();
                assert!(hub.q.session("mac").await.unwrap().is_none());
            })
        })
        .unwrap();
    }

    /// [C] `runner add` of the Mac (the contract passes, the bundle is copied into its root, `serve` linked) shows it
    /// as macOS; a private host job reads its committed file on Darwin under the build profile and passes; a job's
    /// `brew --prefix` gets the shim's answer; `remove` leaves no root and no process of the hub behind.
    #[test]
    #[ignore = "macos-runner"]
    fn add_a_host_job_and_remove() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let dir = real_tempdir(b);
                let root = root(b, "e2e");
                let mut hub = Hub::new(b, dir.path(), &lane_bundle()).await;
                let view = hub.add("mac", &root).await;
                assert!(view.to_string().contains("macos"), "{view}");
                // Homebrew's packages are offered to the runner's own account, which can't write Homebrew's folder
                assert!(view.to_string().contains("brew:mise"), "{view}");
                assert!(!sh(b, &format!("ls '{root}/bin'")).is_empty());
                let (work, blobs) = project(b, dir.path());
                hub.submit(job(
                    "xhello",
                    "uname -s; cat hello.txt; brew --prefix --installed mise",
                    freeze(b, &work, &blobs),
                    512,
                ));
                let r = hub.result("xhello").await;
                let log = log(b, dir.path(), "xhello");
                assert_eq!(r["verdict"], "Pass", "{r} {log}");
                for want in ["Darwin", "hello from the hub", "/opt/homebrew/opt/mise"] {
                    assert!(log.contains(want), "{want}: {log}");
                }
                hub.reg.remove("mac").await.expect("removed");
                assert_eq!(
                    sh(b, &format!("test -e '{root}' && echo left || echo gone")),
                    "gone"
                );
                // serve ends at its link's end, which remove closed
                skuld::wait_until_async("no serve or job-exec left", WAIT, || {
                    let left = sh(b, "pgrep -fl 'sleipnir (serve|job-exec)' || true");
                    std::future::ready(left.is_empty().then_some(()))
                })
                .await;
            })
        })
        .unwrap()
    }

    /// [C] The real path: the hub adds this Mac's runner account through the CLI, checks a small project's Mac stage
    /// on it, and answers the same check again from that pass, with no new job.
    #[test]
    #[ignore = "macos-runner"]
    fn a_real_hub_checks_a_project_on_this_mac_and_reuses_the_pass() {
        saman::entry(|b| {
            let mac = OnMac::new(b);
            let wt = mac.small(b);
            let (rc, first) = mac.check(b, &wt, "first", "unit");
            assert_eq!(rc, 0, "{first}");
            for want in ["Darwin", "hello from the hub"] {
                assert!(first.contains(want), "{want}: {first}");
            }
            let (rc, again) = mac.check(b, &wt, "again", "unit");
            assert_eq!(rc, 0, "{again}");
            assert!(again.contains("reused pass from job"), "{again}");
            mac.hub.end(b);
        })
        .unwrap();
    }

    /// [C] The real path: a red stage of a Mac ends the check with exit 1, its output in the log, and no pass answers
    /// it the next time.
    #[test]
    #[ignore = "macos-runner"]
    fn a_red_stage_on_this_mac_fails_the_check_and_is_never_reused() {
        saman::entry(|b| {
            let mac = OnMac::new(b);
            let wt = mac.small(b);
            for tag in ["red-1", "red-2"] {
                let (rc, text) = mac.check(b, &wt, tag, "red");
                assert_eq!(rc, 1, "{text}");
                assert!(text.contains("the red stage ran"), "{text}");
                assert!(!text.contains("reused pass"), "{text}");
            }
            mac.hub.end(b);
        })
        .unwrap();
    }

    /// [C] The real path: `jobs stop` of a job that runs on this Mac ends its processes there.
    #[test]
    #[ignore = "macos-runner"]
    fn stopping_a_job_on_this_mac_ends_its_processes() {
        saman::entry(|b| {
            let mac = OnMac::new(b);
            let wt = mac.small(b);
            let w = wt.display().to_string();
            let said = mac.ok(
                b,
                &wt,
                &["jobs", "check", &w, "tag=slow", "slow", "--detach"],
            );
            let id = said
                .lines()
                .find_map(|l| l.strip_prefix("slow: job "))
                .and_then(|l| l.split_whitespace().next())
                .unwrap_or_else(|| panic!("no job of `slow`: {said}"))
                .to_string();
            // each step is said: a row that the harness ends as hung says where it stood
            let at = |step: &str| annall::cli_err(&format!("row {} {step}", now())).unwrap();
            at(&format!("submitted {id}"));
            // the brackets keep the pattern off the `ssh` that asks, which runs on the same Mac: its command line matched,
            // the row stopped the job before it started and waited for its own question to end
            let running = |b: &saman::Blocking| sh(b, "pgrep -fl '[s]leep 6571' || true");
            let found = skuld::wait_until("the job runs on the Mac", WAIT, || {
                Some(running(b)).filter(|found| !found.is_empty())
            });
            at(&format!("runs: {found}"));
            let said = mac.ok(b, &wt, &["jobs", "stop", &id]);
            at(&format!("stop answered: {said}"));
            skuld::wait_until("the job's processes end", WAIT, || {
                running(b).is_empty().then_some(())
            });
            at("its processes ended");
            mac.hub.end(b);
        })
        .unwrap();
    }

    /// [C] The real path: a job that runs on this Mac outlives its hub. The hub ends and a new one starts over the same
    /// state, and the job of the first one runs to its end under the second: its log, followed there, ends with what it
    /// printed after the restart.
    #[test]
    #[ignore = "macos-runner"]
    fn a_job_on_this_mac_outlives_a_restart_of_the_hub() {
        saman::entry(|b| {
            let mac = OnMac::new(b);
            let wt = mac.small(b);
            let w = wt.display().to_string();
            let at = |step: &str| annall::cli_err(&format!("row {} {step}", now())).unwrap();
            let said = mac.ok(
                b,
                &wt,
                &["jobs", "check", &w, "tag=wait", "wait", "--detach"],
            );
            let id = said
                .lines()
                .find_map(|l| l.strip_prefix("wait: job "))
                .and_then(|l| l.split_whitespace().next())
                .unwrap_or_else(|| panic!("no job of `wait`: {said}"))
                .to_string();
            // the brackets keep the pattern off the `ssh` that asks
            let running = |b: &saman::Blocking| sh(b, "pgrep -fl '[s]leep 97' || true");
            skuld::wait_until("the job runs on the Mac", WAIT, || {
                Some(running(b)).filter(|found| !found.is_empty())
            });
            at(&format!("runs: {id}"));
            let OnMac { root, hub } = mac;
            hub.end(b);
            at("the hub ended");
            assert!(!running(b).is_empty(), "the job ended with its hub");
            let mut hub = support::Hub::start_from(b, Path::new(BIN), &root, 1, &[]);
            hub.wait_ready(b, &root.socket(b));
            at("a new hub is ready");
            let mac = OnMac { root, hub };
            let (rc, text) = mac.cli(b, &wt, &["jobs", "log", &id, "-f"]);
            at("the log ended");
            assert_eq!(rc, 0, "{text}");
            assert!(text.contains("survived"), "{text}");
            mac.hub.end(b);
        })
        .unwrap();
    }

    /// [C] The real path: a Rust project on this Mac. The user names the toolchain, `runner check` installs it in the
    /// runner's account, `cargo test` runs under it, and the same tree is answered by the pass.
    #[test]
    #[ignore = "macos-runner"]
    fn a_rust_project_is_tested_on_this_mac_with_the_toolchain_it_names() {
        a_rust_project_passes(RUST);
    }

    /// [C] The same project as the guide writes a Rust stage: `preset = "cargo"` and `cargo test`.
    #[test]
    #[ignore = "macos-runner"]
    fn a_rust_project_with_the_cargo_preset_is_tested_on_this_mac() {
        let pack = (
            ".drgnx/jobs.toml",
            "jobs = 1\nproject = \"mac-preset\"\n\n[[stage]]\nname = \"test\"\nos = \"macos\"\npreset = \"cargo\"\n\
             run = [\"cargo\", \"test\", \"--offline\"]\nparser = 'regex:^test (?P<name>\\S+) \\.\\.\\. (?P<verdict>ok|FAILED|ignored)$'\n\n\
             [pipelines]\ndefault = [\"test\"]\n",
        );
        let files: Vec<_> = std::iter::once(pack)
            .chain(RUST.iter().copied().skip(1))
            .collect();
        a_rust_project_passes(&files);
    }

    fn a_rust_project_passes(files: &[(&str, &str)]) {
        saman::entry(|b| {
            let mac = OnMac::new(b);
            let top = mac.root.dir.path().to_path_buf();
            let at = |step: &str| annall::cli_err(&format!("row {} {step}", now())).unwrap();
            mac.ok(
                b,
                &top,
                &[
                    "settings",
                    "set",
                    "runners.mac-toolchains",
                    r#"["rust@1.95"]"#,
                    "--level",
                    "user",
                ],
            );
            at("the toolchain is named");
            let checked = mac.ok(b, &top, &["runner", "check", "mac"]);
            at(&format!("checked: {checked}"));
            let wt = mac.project(b, "mac-rust", files);
            let (rc, first) = mac.check(b, &wt, "first", "test");
            at("the first check ended");
            assert_eq!(rc, 0, "{first}");
            assert!(first.contains("adds_on_this_mac ... ok"), "{first}");
            let (rc, again) = mac.check(b, &wt, "again", "test");
            assert_eq!(rc, 0, "{again}");
            assert!(again.contains("reused pass from job"), "{again}");
            mac.hub.end(b);
        })
        .unwrap();
    }

    /// [C] A job past its 512 MiB grant, with a double-forked child holding as much in a session of its own (found by
    /// the attempt's marker alone), is killed by the watchdog: the verdict is `oom` (the job's own, no strike), and
    /// neither process is left.
    #[test]
    #[ignore = "macos-runner"]
    fn the_watchdog_kills_a_job_past_its_grant_and_its_escapee() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let dir = real_tempdir(b);
                let root = root(b, "oom");
                let mut hub = Hub::new(b, dir.path(), &lane_bundle()).await;
                // a job's cap is the machine's ceiling less the runaway margin (256 MiB), never the job's own maximum: the
                // Mac's own key sets a ceiling of 2,304 MiB, so the watchdog kills past 2,048 less its headroom, 1,856
                // MiB. No re-run: the row is about the first end
                hub.q.read_sizing(Arc::new(
                    || json!({"oom-rerun": "off", "machine": {"mac": {"max-job-mib": 2304}}}),
                ));
                hub.add("mac", &root).await;
                let (work, blobs) = project(b, dir.path());
                // 1,050 MiB each, under the limit alone and over it together: the watchdog must count the one that left
                // the job's session. The count is a variable, or perl makes the text twice as it compiles
                let hog = |pre: &str| {
                    format!(
                        "/usr/bin/perl -MPOSIX -e '{pre}$n = 1050; $x = q(a) x ($n*1024*1024); sleep 300'"
                    )
                };
                let script = format!("( {} & ) ; {}", hog("POSIX::setsid(); "), hog(""));
                hub.submit(job("xhog", &script, freeze(b, &work, &blobs), 512));
                let r = hub.result("xhog").await;
                assert_eq!(r["verdict"], "Oom", "{r} {}", log(b, dir.path(), "xhog"));
                assert_eq!(r["grant"]["mem_cap_mib"], 2048, "{r}");
                // more than one hog holds alone: the one that left the job's session was counted
                assert!(r["mem_peak_mib"].as_u64() > Some(1856), "{r}");
                assert_eq!(sh(b, "pgrep -fl 'q\\(a\\) x' || true"), "");
                hub.reg.remove("mac").await.expect("removed");
            })
        })
        .unwrap()
    }

    /// [C] A running job outlives its link: the ssh master killed, then `serve` killed; each time
    /// `runner check` links it again and the job's result arrives, a pass.
    #[test]
    #[ignore = "macos-runner"]
    fn a_job_survives_the_link_stopped_and_serve_killed() {
        saman::entry(|b| saman::block_on_current(async move {
            let dir = real_tempdir(b);
            let root = root(b, "link");
            let mut hub = Hub::new(b, dir.path(), &lane_bundle()).await;
            hub.add("mac", &root).await;
            let (work, blobs) = project(b, dir.path());
            // the job runs until the row writes `go` into its TMPDIR (a job writes nothing else of its attempt folder)
            let script = "touch \"$TMPDIR/started\"; while [ ! -e \"$TMPDIR/go\" ]; do /bin/sleep 0.2; done; echo survived";
            hub.submit(job("xlink", script, freeze(b, &work, &blobs), 512));
            hub.running("xlink", "mac").await;
            // `find`, not a glob: the account's shell is zsh, where a glob that matches nothing is an error
            let started = |root: &str| {
                sh(b, &format!(
                    "find '{root}/jobs' -path '*/tmp/started' 2>/dev/null | head -n 1"
                ))
            };
            // the queue is driven meanwhile: the job's offer, admission and start go through it
            hub.drive("the job started", |_, _| {
                let s = started(&root);
                (!s.is_empty()).then_some(())
            })
            .await;

            // the ssh master killed, as a dropped connection would end it (`-O stop` keeps open sessions by design): the
            // link is lost, the job runs on
            let run = dir.path().join("run");
            let killed = ratatoskr::proc::Command::new("pkill")
                .args(["-KILL", "-f", &run.display().to_string()])
                .status_async()
                .await
                .expect("pkill");
            assert!(killed.success(), "no ssh master under {}", run.display());
            hub.drive_lost("the link lost", true, |q, _| {
                q.runner_on_owner("mac")
                    .filter(|r| !r.state.is_ready())
                    .map(|_| ())
            })
            .await;
            hub.reg.check("mac").await.expect("linked again");
            hub.running("xlink", "mac").await;

            // serve killed: the link is lost again, the job still runs
            sh(b, "pkill -f 'sleipnir serve' || true");
            hub.drive_lost("the link lost again", true, |q, _| {
                q.runner_on_owner("mac")
                    .filter(|r| !r.state.is_ready())
                    .map(|_| ())
            })
            .await;
            hub.reg.check("mac").await.expect("linked again");
            let s = started(&root);
            let tmp = Path::new(&s).parent().unwrap().display().to_string();
            sh(b, &format!("touch '{tmp}/go'"));
            let r = hub.result("xlink").await;
            let log = log(b, dir.path(), "xlink");
            assert_eq!(r["verdict"], "Pass", "{r} {log}");
            assert!(log.contains("survived"), "{log}");
            hub.reg.remove("mac").await.expect("removed");
        })).unwrap()
    }

    /// [C] A job granted a host reaches it through its proxy (the port its proxy variables name), and only it: another
    /// host is refused by the proxy, and a direct connection by the sandbox.
    #[test]
    #[ignore = "macos-runner"]
    fn a_networked_job_reaches_only_its_hosts() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let dir = real_tempdir(b);
                let root = root(b, "net");
                let mut hub = Hub::new(b, dir.path(), &lane_bundle()).await;
                hub.add("mac", &root).await;
                let (work, blobs) = project(b, dir.path());
                // a /bin/sh here-document in a job that doesn't write its tree: bash 3.2 makes it in /tmp (the build addition's
                // `sh-thd*` rule)
                let script = r#"/usr/bin/perl - github.com:443 example.org:443 <<'EOF'
use IO::Socket::INET;
my ($h, $p) = $ENV{HTTPS_PROXY} =~ m{//([^:/]+):(\d+)} or die "no HTTPS_PROXY\n";
for my $t (@ARGV) {
    my $s = IO::Socket::INET->new(PeerAddr => $h, PeerPort => $p) or die "the proxy: $!\n";
    print $s "CONNECT $t HTTP/1.1\r\nHost: $t\r\n\r\n";
    my $l = <$s>;
    print "$t: $l";
    close $s;
}
my $d = IO::Socket::INET->new(PeerAddr => "1.1.1.1", PeerPort => 443, Timeout => 10);
print $d ? "direct: open\n" : "direct: refused\n";
EOF"#;
                let mut s = job("xnet", script, freeze(b, &work, &blobs), 512);
                s.place.net_hosts = vec!["github.com:443".into()];
                hub.submit(s);
                let r = hub.result("xnet").await;
                let log = log(b, dir.path(), "xnet");
                assert_eq!(r["verdict"], "Pass", "{r} {log}");
                for want in [
                    "github.com:443: HTTP/1.1 200",
                    "example.org:443: HTTP/1.1 403",
                    "direct: refused",
                ] {
                    assert!(log.contains(want), "{want}: {log}");
                }
                hub.reg.remove("mac").await.expect("removed");
            })
        })
        .unwrap()
    }
}
