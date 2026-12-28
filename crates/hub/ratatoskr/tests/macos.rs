//! The hub on macOS (the macOS lane runs the whole workspace, so these rows run there; every row but the sshd one
//! also runs on Linux, which is where they are written): placement and the trust filter, a runner's returned files
//! never written through a link, the generated ssh config
//! against a localhost `sshd`, a sync into a local mirror, an agent's job with no eligible runner, and `runner add` of
//! a macOS host (a Mac is a hub and a runner). The sshd row is `#[ignore = "macos-sshd"]`: the lane turns
//! on Remote Login with a throwaway key and a `localhost` entry in `~/.ssh/config`, names the host in
//! `DRGNX_TEST_SSHD_HOST` and runs `cargo nextest run -p ratatoskr --test it --run-ignored only -E 'test(macos::)'`
//! (docs/develop/ci.md, "macOS").
//!
//! Every row says its pattern: [D] pure (real git or ssh in a temp dir where it names them), [C] a real child whose
//! announced end the row waits on. No sleeps, no widened deadlines.
#![cfg(all(unix, not(target_os = "android")))]

use forseti::place::{
    Accept, Candidate, Pick, PlaceCtx, RunnerState, Send, filter, pick, trust_ok, why_here,
};
use forseti::{
    Expect, Job, JobId, JobSpec, JobState, JobTrust, Kind, Lane, Priority, Range, RunnerTrust,
    WaitReason, Weight,
};
use holl::proc::Io;
use holl::runners::local::{Admission, LocalRunner};
use holl::runners::queue::{Placement, Queue, QueueCfg, Submit};
use holl::runners::registry::{Cfg, MemStore, RegError, Registry};
use holl::runners::transport::{Channel, Channels, LinkError, OpensshTransport, Transport};
use holl::runners::{Remote, RunnerCfg, ssh_config};
use mimir::BoxFuture;
use runstav::methods::runners::AddParams;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

fn spec(trust: JobTrust, keys: &[&str]) -> JobSpec {
    JobSpec {
        os: Default::default(),
        name: "j".into(),
        kind: Kind::Test,
        weight: Weight::Light,
        suite: None,
        tree: PathBuf::from("/src/p"),
        cwd: PathBuf::from("."),
        command: vec!["true".into()],
        select: None,
        needs: vec![],
        inputs_extra: vec![],
        inputs_outside: vec![],
        features: vec![],
        cores: Range { min: 1, max: 1 },
        mem_mib: Range { min: 64, max: 256 },
        disk_gib: 0,
        timeout_s: 60,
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
        project: "alpha".into(),
        role: Default::default(),
        trust,
        keys: keys.iter().map(|k| k.to_string()).collect(),
        local_only: false,
        writes: vec![],
        derived: Default::default(),
        artifacts: Default::default(),
    }
}

fn job(trust: JobTrust, keys: &[&str]) -> Job {
    Job {
        id: JobId("j".into()),
        spec: spec(trust, keys),
        own: Priority::P3,
        submitted: 0,
        state: JobState::Queued,
        attempt: 1,
        evicted_once: false,
        disturbed: false,
        blocked_caller: false,
    }
}

fn cand(name: &str, local: bool, trust: RunnerTrust) -> Candidate {
    Candidate {
        name: name.into(),
        local,
        trust,
        keys_allowed: vec![],
        os: Default::default(),
        features: vec!["podman".into()],
        state: RunnerState::Ready,
        accept: Accept::All,
        link_bps: None,
        missing_bytes: 0,
        start_s: 0.0,
        wait_s: 0.0,
        speed: 1.0,
        history: vec![],
        cloud: None,
        counts: Default::default(),
    }
}

fn ctx() -> PlaceCtx {
    PlaceCtx {
        eff: Priority::P3,
        send: Send::All,
        machines_cell_allows: true,
        gates_allowed: false,
        cloud_after_s: 120.0,
        now: 1_000_000,
        commits_not_on_origin: 0,
    }
}

/// The user's git in DIR: no system or global config, a fixed identity.
fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) -> String {
    let out = holl::proc::Command::new("git")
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
        .expect("git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn commit(b: &saman::Blocking, dir: &Path, file: &str, text: &str) -> String {
    eitri::fs::write(b, dir.join(file), text).unwrap();
    git(b, dir, &["add", "-A"]);
    git(b, dir, &["commit", "-qm", file]);
    git(b, dir, &["rev-parse", "HEAD"])
}

mod rows {
    use super::*;

    /// [D] The trust filter and the pick on a Mac hub (it is the local candidate): a public job may go to any runner, a
    /// private one never to `shared`, a keyed one to `my-cloud` only when every key is on its list; and a job the
    /// filter keeps off `shared` is never picked for it, however much sooner it would finish there.
    #[test]
    fn placement_and_trust_filter() {
        let (c, send) = (ctx(), Send::All);
        let shared = cand("box", false, RunnerTrust::Shared);
        let cloud = cand("aws", false, RunnerTrust::MyCloud);
        let mine = cand("desk", false, RunnerTrust::Mine);
        let public = job(JobTrust::Public, &[]);
        let private = job(JobTrust::Private, &[]);
        for r in [&shared, &cloud, &mine] {
            assert_eq!(
                filter(&public, r, send, c.machines_cell_allows, 0),
                Ok(()),
                "{}",
                r.name
            );
        }
        assert!(matches!(
            filter(&private, &shared, send, true, 0),
            Err(WaitReason::Trust(_))
        ));
        assert_eq!(filter(&private, &cloud, send, true, 0), Ok(()));
        assert_eq!(filter(&private, &mine, send, true, 0), Ok(()));
        let keyed = job(JobTrust::Public, &["TOKEN"]);
        assert!(!trust_ok(
            JobTrust::Public,
            &keyed.spec.keys,
            RunnerTrust::MyCloud,
            &[]
        ));
        assert!(trust_ok(
            JobTrust::Public,
            &keyed.spec.keys,
            RunnerTrust::MyCloud,
            &["TOKEN".to_string()]
        ));
        let mut slow_local = cand("local", true, RunnerTrust::Mine);
        slow_local.wait_s = 3600.0;
        assert_ne!(
            pick(&private, &[slow_local, shared], &c),
            Pick::Runner("box".into()),
            "a private job never goes to a shared runner"
        );
    }

    /// [D] A runner's returned files are written beneath the job's folder on a Mac hub as on Linux, never through a
    /// link (`O_NOFOLLOW_ANY` here, `openat2` there): a linked folder, a link deeper in the path and a link to a folder
    /// outside refuse the write and make nothing behind them; a linked file is replaced, never written through; `..`
    /// is refused; a nested path gets its folders.  (The hub's own copy of this row is a lib test.)
    #[test]
    fn returned_files_never_go_through_a_link() {
        saman::entry(|b| {
            use holl::runners::returned::write;
            use std::os::fd::{AsFd, OwnedFd};
            let d = tempfile::tempdir().unwrap();
            let job: OwnedFd = eitri::fs::open(b, d.path()).unwrap().into();
            let outside = tempfile::tempdir().unwrap();
            let sentinel = outside.path().join("sentinel");
            eitri::fs::write(b, &sentinel, "keep").unwrap();
            eitri::fs::symlink(b, outside.path(), d.path().join("reports")).unwrap();
            eitri::fs::symlink(b, &sentinel, d.path().join("out.txt")).unwrap();
            eitri::fs::create_dir(b, d.path().join("real")).unwrap();
            eitri::fs::symlink(b, outside.path(), d.path().join("real/inner")).unwrap();

            for rel in [
                "reports/junit.xml",
                "reports/new/deeper.txt",
                "real/inner/x.txt",
                "../escape.txt",
            ] {
                let r = write(b, job.as_fd(), rel.as_bytes(), b"x");
                assert!(r.is_err(), "{rel}: {r:?}");
            }
            let mut behind: Vec<_> = eitri::fs::read_dir(b, outside.path())
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect();
            behind.sort();
            assert_eq!(behind, ["sentinel"], "nothing written behind a link");
            assert!(!eitri::fs::present(
                b,
                d.path().parent().unwrap().join("escape.txt")
            ));

            assert_eq!(
                write(b, job.as_fd(), b"out.txt", b"returned").unwrap(),
                PathBuf::from("out.txt")
            );
            assert!(
                eitri::fs::symlink_metadata(b, d.path().join("out.txt"))
                    .unwrap()
                    .is_file()
            );
            assert_eq!(eitri::fs::read_to_string(b, &sentinel).unwrap(), "keep");
            assert_eq!(
                write(b, job.as_fd(), b"a/b/c.txt", b"c").unwrap(),
                PathBuf::from("a/b/c.txt")
            );
            assert_eq!(
                eitri::fs::read(b, d.path().join("a/b/c.txt")).unwrap(),
                b"c"
            );
        })
        .unwrap();
    }

    /// [D] A job no runner may take runs on the Mac, and says why: placement picks the local machine with the design's
    /// words, and a queue with no runner at all starts it here (its row names the local machine).
    #[test]
    fn an_agents_job_with_no_runner_runs_here_with_its_reason() {
        saman::entry(|b| {
            let local = cand("local", true, RunnerTrust::Mine);
            let j = job(JobTrust::Private, &[]);
            let cands = [local.clone(), cand("box", false, RunnerTrust::Shared)];
            assert_eq!(pick(&j, &cands, &ctx()), Pick::Local);
            assert_eq!(
                why_here(&j, &cands, &ctx()).as_deref(),
                Some("runs here: project alpha is private; the only free runner is shared")
            );
            let keyed = job(JobTrust::PrivateKeys, &["TOKEN"]);
            assert_eq!(
                why_here(&keyed, &cands, &ctx()).as_deref(),
                Some("runs here: needs key `TOKEN`, which no runner may get")
            );
            let dir = tempfile::tempdir().unwrap();
            let (q, _events) = Queue::for_test(
                b,
                QueueCfg {
                    hub_id: "hub".into(),
                    exec_root: dir.path().join("exec"),
                    local: LocalRunner::new(b, Admission::Fixed(1), dir.path()),
                    store: dir.path().join("runtime.db"),
                    store_must_exist: false,
                    disks: urdr::disk::Disks::default(),
                },
            );
            q.submit_on_owner(
                Submit {
                    id: "xagent".into(),
                    session: Some("s1".into()),
                    own: Priority::P3,
                    spec: spec(JobTrust::Private, &[]),
                    place: Placement::default(),
                    pending: None,
                    inputs: None,
                },
                1_000_000,
            );
            let t = q.tick(1_000_000);
            assert_eq!(t.starts, vec!["xagent".to_string()]);
            let row = q.row_on_owner("xagent").expect("its row");
            assert_eq!(row.machine.as_deref(), Some("local"), "{row:?}");
        })
        .unwrap();
    }

    /// [D] A commit reaches a local mirror (real git): the mirror lacks it, the hub measures the gap, a push puts the
    /// commit there, the gap is 0 and a later commit's gap is small enough for a push again.
    #[test]
    fn sync_into_a_local_mirror() {
        saman::entry(|b2| {
            use holl::runners::sync::{SyncPlan, Visibility, freeze, missing_bytes, plan};
            let t = tempfile::tempdir().unwrap();
            let origin = t.path().join("origin.git");
            git(
                b2,
                t.path(),
                &["init", "-q", "--bare", origin.to_str().unwrap()],
            );
            git(
                b2,
                t.path(),
                &["clone", "-q", origin.to_str().unwrap(), "work"],
            );
            let work = t.path().join("work");
            let a = commit(b2, &work, "a", "a\n");
            git(b2, &work, &["push", "-q", "origin", "HEAD:main"]);
            git(b2, &work, &["fetch", "-q", "origin"]);
            let root = t.path().join("runner");
            let mirror = sleipnir::sync::mirror::Mirror::ensure(b2, &root, "p").unwrap();
            assert!(!mirror.has_commit(b2, &a).unwrap());
            let tips = mirror.ref_tips(b2).unwrap();
            assert!(tips.is_empty());
            assert!(missing_bytes(b2, &work, &a, &tips).unwrap() > 0);
            let mirror_dir = root.join("git").join("p");
            git(
                b2,
                &work,
                &[
                    "push",
                    "-q",
                    mirror_dir.to_str().unwrap(),
                    "HEAD:refs/heads/main",
                ],
            );
            assert!(mirror.has_commit(b2, &a).unwrap());
            let tips = mirror.ref_tips(b2).unwrap();
            assert_eq!(tips, vec![a.clone()]);
            assert_eq!(missing_bytes(b2, &work, &a, &tips).unwrap(), 0);
            let b = commit(b2, &work, "b", "b\n");
            let gap = missing_bytes(b2, &work, &b, &tips).unwrap();
            assert!(gap > 0, "the next commit is missing");
            let frozen = freeze(
                b2,
                &work,
                &[],
                Visibility::Private,
                false,
                &t.path().join("blobs"),
            )
            .unwrap();
            assert_eq!(frozen.commit, b);
            assert_eq!(plan(&frozen, RunnerTrust::Mine, gap, None), SyncPlan::Push);
        })
        .unwrap();
    }

    /// A transport that runs each session's command on this machine, with `uname` saying Darwin and HOME a folder of
    /// the test's: what `runner add` sees when the host it was given is a Mac, whatever the machine under the test.
    struct MacHost {
        bin: PathBuf,
        home: PathBuf,
    }

    impl Transport for MacHost {
        fn open<'a>(&'a self, r: &'a RunnerCfg) -> BoxFuture<'a, Result<Channels, LinkError>> {
            Box::pin(async move {
                let path = format!(
                    "{}:{}",
                    self.bin.display(),
                    stig::var("PATH").unwrap_or_default()
                );
                let (control, home) = (r.remote.control.clone(), self.home.clone());
                let mut child = saman::blocking::FS
                    .run("macos-spawn", move |b| {
                        holl::proc::Command::new(&control[0])
                            .args(&control[1..])
                            .env("PATH", path)
                            .env(stig::HOME_VAR, &home)
                            .spawn(b, Io::Pipe, Io::Pipe, Io::Pipe)
                    })
                    .await
                    .map_err(|e| LinkError::Refused(e.to_string()))?
                    .map_err(|e| LinkError::Refused(e.to_string()))?;
                let (stdin, stdout, stderr) = (
                    child.stdin.take().unwrap(),
                    child.stdout.take().unwrap(),
                    child.stderr.take().unwrap(),
                );
                let mut control = Channel::new(
                    Box::new(tokio::process::ChildStdin::from_std(stdin).unwrap()),
                    Box::new(tokio::process::ChildStdout::from_std(stdout).unwrap()),
                );
                control.err = Some(Box::new(
                    tokio::process::ChildStderr::from_std(stderr).unwrap(),
                ));
                saman::spawn_blocking("macos-wait", move |_b| {
                    annall::done(child.wait(), "macos");
                })
                .detach("the child's wait ends with the child");
                let idle =
                    || Channel::new(Box::new(tokio::io::sink()), Box::new(tokio::io::empty()));
                Ok(Channels {
                    control,
                    bulk_in: idle(),
                    bulk_out: idle(),
                })
            })
        }
        fn round_trip<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Duration, LinkError>> {
            Box::pin(async { Ok(Duration::ZERO) })
        }
        fn replace_master<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<(), LinkError>> {
            Box::pin(async { Ok(()) })
        }
        fn stop<'a>(&'a self, _: &'a str) -> BoxFuture<'a, ()> {
            Box::pin(async {})
        }
    }

    /// The fake Mac's tools, in BIN: `uname` (arm64, Darwin), `sysctl` (Rosetta's flag: TRANSLATED), `shasum` (GNU's
    /// `sha256sum` under macOS's name) and `tmutil`, which writes what it was asked into LOG.
    fn mac_tools(b: &saman::Blocking, bin: &Path, translated: &str, log: &Path) {
        eitri::fs::create_dir_all(b, bin).unwrap();
        let tools = [
            (
                "uname",
                "case \"$1\" in -m) echo ${FAKE_MACHINE:-arm64} ;; -s) echo Darwin ;; esac"
                    .to_string(),
            ),
            (
                "sysctl",
                format!("[ \"$2\" = sysctl.proc_translated ] && echo {translated}"),
            ),
            ("shasum", "shift 2; exec sha256sum \"$@\"".to_string()),
            ("tmutil", format!("echo \"$@\" >> '{}'", log.display())),
        ];
        for (name, body) in tools {
            let f = bin.join(name);
            hlaup::write(b, &f, format!("#!/bin/sh\n{body}\n")).unwrap();
        }
    }

    /// [C] `runner add` of a Mac (Darwin on arm64) stages it like a Linux runner, with a Mac's own steps: the
    /// `aarch64-apple-darwin` bundle is copied into the runner root `~/.drgnx-runner.noindex` (Spotlight skips it),
    /// checked by `shasum`; the root is mode 0700 and excluded from Time Machine. (The fake bundle here doesn't serve, so
    /// the add then fails at the probe; the probe of a Mac is the macOS CI's.)
    #[test]
    fn runner_add_of_a_mac_stages_its_bundle() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let dir = tempfile::tempdir().unwrap();
                let bin = dir.path().join("bin");
                let home = dir.path().join("home");
                eitri::fs::create_dir_all_async(&home).await.unwrap();
                let tm = dir.path().join("tmutil.log");
                mac_tools(b, &bin, "0", &tm);
                let bundle = dir.path().join("bundles/aarch64-apple-darwin");
                eitri::fs::create_dir_all_async(&bundle).await.unwrap();
                let fake = b"#!/bin/sh\nexit 3\n";
                eitri::fs::write_async(bundle.join("sleipnir"), fake)
                    .await
                    .unwrap();
                let (queue, _events) = Queue::for_test(
                    b,
                    QueueCfg {
                        hub_id: "hub".into(),
                        exec_root: dir.path().join("exec"),
                        local: LocalRunner::new(b, Admission::Fixed(1), dir.path()),
                        store: dir.path().join("runtime.db"),
                        store_must_exist: false,
                        disks: urdr::disk::Disks::default(),
                    },
                );
                // the registry asks the queue's owner for the machine's settings, which answers after its restore
                queue
                    .restore_owned(Default::default(), Default::default())
                    .await
                    .unwrap();
                let store = Arc::new(MemStore::default());
                let owners = saman::tree::Tree::strict("mac-test", saman::tree::Mode::InOrder);
                let reg = Arc::new(Registry::new(Cfg {
                    transport: Arc::new(MacHost {
                        bin,
                        home: home.clone(),
                    }),
                    store: store.clone(),
                    queue: queue.clone(),
                    hub_id: "hub".into(),
                    hub_boot_id: "boot".into(),
                    runtime_dir: dir.path().to_path_buf(),
                    bundles: dir.path().join("bundles"),
                    bundle_foreign: None,
                    images: Arc::new(Vec::new),
                    toolchains: Arc::new(Vec::new),
                }));
                reg.start(&owners);
                let p: AddParams = serde_json::from_value(
                    json!({"host": "a-mac", "trust": "mine", "name": "mac"}),
                )
                .unwrap();
                let why = match reg.add(p).await {
                    Err(RegError::Refused(w) | RegError::Failed(w)) => w,
                    other => panic!("the fake bundle served: {other:?}"),
                };
                assert!(!why.contains("runs Darwin"), "{why}");
                let root = home.join(".drgnx-runner.noindex");
                let copied: Vec<_> = eitri::fs::read_dir_async(root.join("bin"))
                    .await
                    .unwrap()
                    .map(|e| e.unwrap().path().join("sleipnir"))
                    .collect();
                assert_eq!(copied.len(), 1, "{copied:?}");
                assert_eq!(eitri::fs::read_async(&copied[0]).await.unwrap(), fake);
                use std::os::unix::fs::PermissionsExt;
                let mode = eitri::fs::metadata_async(&root)
                    .await
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777;
                assert_eq!(mode, 0o700);
                let tm = eitri::fs::read_to_string_async(&tm).await.unwrap();
                assert_eq!(tm.trim(), format!("addexclusion {}", root.display()));
                use holl::runners::registry::Store;
                assert!(store.list().await.unwrap().is_empty());
            })
        })
        .unwrap();
    }

    /// [C] `runner add` of a Mac installs every project's toolchains before the probe: the bundle's `sleipnir tools`
    /// runs in the runner root with each pin, as the runner account and outside any job. (The fake bundle answers
    /// `tools` and refuses to serve, so the add then fails at the probe.)
    #[test]
    fn runner_add_of_a_mac_installs_its_toolchains() {
        saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let bin = dir.path().join("bin");
            let home = dir.path().join("home");
            eitri::fs::create_dir_all_async(&home).await.unwrap();
            mac_tools(b, &bin, "0", &dir.path().join("tm.log"));
            let bundle = dir.path().join("bundles/aarch64-apple-darwin");
            eitri::fs::create_dir_all_async(&bundle).await.unwrap();
            let log = dir.path().join("sleipnir.log");
            eitri::fs::write_async(
            bundle.join("sleipnir"),
            format!(
                "#!/bin/sh\necho \"$*\" >> '{}'\n[ \"$1\" = tools ] && {{ echo '{{\"outcomes\":[],\"features\":[]}}'; exit 0; }}\nexit 3\n",
                log.display()
            ),
        ).await
        .unwrap();
            let (queue, _events) = Queue::for_test(b, QueueCfg {
                hub_id: "hub".into(),
                exec_root: dir.path().join("exec"),
                local: LocalRunner::new(b, Admission::Fixed(1), dir.path()),
                store: dir.path().join("runtime.db"),
                store_must_exist: false,
                disks: urdr::disk::Disks::default(),
            });
            queue
                .restore_owned(Default::default(), Default::default())
                .await
                .unwrap();
            let owners = saman::tree::Tree::strict("mac-test", saman::tree::Mode::InOrder);
            let reg = Arc::new(Registry::new(Cfg {
                transport: Arc::new(MacHost {
                    bin,
                    home: home.clone(),
                }),
                store: Arc::new(MemStore::default()),
                queue: queue.clone(),
                hub_id: "hub".into(),
                hub_boot_id: "boot".into(),
                runtime_dir: dir.path().to_path_buf(),
                bundles: dir.path().join("bundles"),
                bundle_foreign: None,
                images: Arc::new(Vec::new),
                toolchains: Arc::new(|| vec!["node@22".into(), "rust@1.95".into()]),
            }));
            reg.start(&owners);
            let p: AddParams =
                serde_json::from_value(json!({"host": "a-mac", "trust": "mine", "name": "mac"}))
                    .unwrap();
            assert!(reg.add(p).await.is_err(), "the fake bundle served");
            let root = home.join(".drgnx-runner.noindex");
            let calls = eitri::fs::read_to_string_async(&log).await.unwrap();
            assert_eq!(
                calls.lines().next(),
                Some(format!("tools --root {} node@22 rust@1.95", root.display()).as_str()),
                "{calls}"
            );
        })
    }).unwrap();
    }

    /// [C] `runner add` of an Intel Mac is refused (no bundle for it); a Mac whose shell runs under Rosetta (x86_64,
    /// translated) is Apple silicon and takes the arm64 bundle, so it gets as far as the bundle.
    #[test]
    fn runner_add_of_an_intel_mac_is_refused() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                for (translated, refused) in [("0", true), ("1", false)] {
                    let dir = tempfile::tempdir().unwrap();
                    let bin = dir.path().join("bin");
                    let home = dir.path().join("home");
                    eitri::fs::create_dir_all_async(&home).await.unwrap();
                    mac_tools(b, &bin, translated, &dir.path().join("tm.log"));
                    eitri::fs::write_async(
                        bin.join("uname"),
                        "#!/bin/sh\ncase \"$1\" in -m) echo x86_64 ;; -s) echo Darwin ;; esac\n",
                    )
                    .await
                    .unwrap();
                    let (queue, _events) = Queue::for_test(
                        b,
                        QueueCfg {
                            hub_id: "hub".into(),
                            exec_root: dir.path().join("exec"),
                            local: LocalRunner::new(b, Admission::Fixed(1), dir.path()),
                            store: dir.path().join("runtime.db"),
                            store_must_exist: false,
                            disks: urdr::disk::Disks::default(),
                        },
                    );
                    let owners = saman::tree::Tree::strict("mac-test", saman::tree::Mode::InOrder);
                    let reg = Arc::new(Registry::new(Cfg {
                        transport: Arc::new(MacHost { bin, home }),
                        store: Arc::new(MemStore::default()),
                        queue: Arc::clone(&queue),
                        hub_id: "hub".into(),
                        hub_boot_id: "boot".into(),
                        runtime_dir: dir.path().to_path_buf(),
                        bundles: dir.path().join("bundles"),
                        bundle_foreign: None,
                        images: Arc::new(Vec::new),
                        toolchains: Arc::new(Vec::new),
                    }));
                    reg.start(&owners);
                    let p: AddParams = serde_json::from_value(
                        json!({"host": "a-mac", "trust": "mine", "name": "mac"}),
                    )
                    .unwrap();
                    let Err(RegError::Refused(why)) = reg.add(p).await else {
                        panic!("an add with no bundle went through");
                    };
                    if refused {
                        assert!(why.contains("Intel"), "{why}");
                    } else {
                        // Rosetta: the arm64 bundle is what is looked for (and this test has none)
                        assert!(why.contains("aarch64-apple-darwin"), "{why}");
                    }
                }
            })
        })
        .unwrap();
    }

    /// [C] What a Linux runner's add was refused with before: kept for the wording of a host that is neither.
    #[test]
    fn runner_add_of_another_kernel_is_refused_with_the_contract() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let dir = tempfile::tempdir().unwrap();
                let bin = dir.path().join("bin");
                eitri::fs::create_dir_all_async(&bin).await.unwrap();
                let uname = bin.join("uname");
                hlaup::write(
                    b,
                    &uname,
                    "#!/bin/sh\ncase \"$1\" in -m) echo amd64 ;; -s) echo FreeBSD ;; esac\n",
                )
                .unwrap();
                let (queue, _events) = Queue::for_test(
                    b,
                    QueueCfg {
                        hub_id: "hub".into(),
                        exec_root: dir.path().join("exec"),
                        local: LocalRunner::new(b, Admission::Fixed(1), dir.path()),
                        store: dir.path().join("runtime.db"),
                        store_must_exist: false,
                        disks: urdr::disk::Disks::default(),
                    },
                );
                let store = Arc::new(MemStore::default());
                let owners = saman::tree::Tree::strict("mac-test", saman::tree::Mode::InOrder);
                let reg = Arc::new(Registry::new(Cfg {
                    transport: Arc::new(MacHost {
                        bin,
                        home: dir.path().join("home"),
                    }),
                    store: store.clone(),
                    queue: queue.clone(),
                    hub_id: "hub".into(),
                    hub_boot_id: "boot".into(),
                    runtime_dir: dir.path().to_path_buf(),
                    bundles: dir.path().join("bundles"),
                    bundle_foreign: None,
                    images: Arc::new(Vec::new),
                    toolchains: Arc::new(Vec::new),
                }));
                reg.start(&owners);
                let p: AddParams = serde_json::from_value(
                    json!({"host": "a-bsd", "trust": "mine", "name": "bsd"}),
                )
                .unwrap();
                let Err(RegError::Refused(why)) = reg.add(p).await else {
                    panic!("a FreeBSD host was taken as a runner");
                };
                for want in ["a-bsd", "FreeBSD", "Linux", "macOS"] {
                    assert!(why.contains(want), "{want}: {why}");
                }
                use holl::runners::registry::Store;
                assert!(store.list().await.unwrap().is_empty());
            })
        })
        .unwrap();
    }

    /// [C] The generated ssh config against a localhost `sshd` (the lane's Remote Login, a throwaway key): the forced
    /// options win over the user's file (`ssh -G` shows no agent and no forwards), and the transport opens a session
    /// whose command's output comes back whole. The lane sets `DRGNX_TEST_SSHD_HOST`; a row that finds it unset fails.
    #[test]
    #[ignore = "macos-sshd"]
    fn the_generated_config_against_a_localhost_sshd() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                use tokio::io::AsyncReadExt;
                let host = stig::var("DRGNX_TEST_SSHD_HOST")
                    .expect("DRGNX_TEST_SSHD_HOST: the lane sets it");
                let dir = tempfile::tempdir().unwrap();
                let run = dir.path().join("run");
                eitri::fs::create_dir_all_async(&run).await.unwrap();
                let cfg = RunnerCfg {
                    name: "localsshd".into(),
                    host: host.clone(),
                    linger: true,
                    cloud: None,
                    pinned: vec![],
                    remote: Remote {
                        control: vec!["echo".into(), "from-sshd".into()],
                        bulk_in: vec!["true".into()],
                        bulk_out: vec!["true".into()],
                    },
                };
                cfg.check().unwrap();
                let config = ssh_config::write(
                    b,
                    &run,
                    &cfg.name,
                    &ssh_config::render(&cfg, &ssh_config::dir(&run, &cfg.name)),
                )
                .unwrap();
                let effective = holl::runners::transport::effective(&config, &host)
                    .await
                    .unwrap();
                assert!(!effective.forward_agent, "{effective:?}");
                assert!(effective.forwards.is_empty(), "{effective:?}");
                let transport = OpensshTransport::for_fleet_row(&run);
                let channels = transport.open(&cfg).await.expect("the session opens");
                let (_tx, mut rx, _err, _hold) = channels.control.split();
                let mut out = String::new();
                rx.read_to_string(&mut out).await.unwrap();
                assert_eq!(out.trim(), "from-sshd");
                transport.stop(&cfg.name).await;
            })
        })
        .unwrap()
    }
}
