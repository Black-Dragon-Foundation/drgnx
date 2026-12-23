//! Sync's rows over real SSH to a real `sleipnir serve` in a fake runner (`#[ignore = "fleet"]`, test/runners/): a
//! job's trust from what the public origin has (unpushed commits keep it private), a `shared` runner fetching from
//! the origin itself, and the overlay a `shared` runner gets only when the project allows it and it passes the scan.
//! They run in a fleet's harness only:
//!
//! ```text
//! cargo test -p ratatoskr --features fleet --test fleet --no-run
//! cargo build -p sleipnir --features test-hooks        # the bundle each row installs (fleet.sh test shares it)
//! fleet.sh up --runners 1
//! DRGNX_FLEET_TEST_BIN=<the test binary> fleet.sh test --test-threads=1 fleet_sync::
//! ```
//!
//! Each row installs the shared `sleipnir` (a `test-hooks` build, which alone fetches from a plain `http://` origin)
//! into a runner root of its own and writes the quiet machine's figures there. The origin is git's own `http-backend`
//! served by the row from the harness. Every row is [C]: a real `serve` announces its state in frames, the queue's
//! rows say where each job is and why, and the row waits on that.
#![cfg(target_os = "linux")]

use forseti::{Expect, JobSpec, Kind, Lane, Priority, Range, RunnerTrust, Weight};
use ratatoskr::proc::{Command, Io};
use ratatoskr::runners::link::{LinkEvent, Session};
use ratatoskr::runners::local::{Admission, LocalRunner};
use ratatoskr::runners::queue::{
    Outcome, Placement, Queue, QueueCfg, RemoteRunner, SendMode, Submit,
};
use ratatoskr::runners::returned;
use ratatoskr::runners::sync::{self, Frozen, Visibility};
use ratatoskr::runners::transport::{Channel, Channels};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::mpsc::UnboundedReceiver;

/// How long a row waits on any one announced state before it fails.
const WAIT: u64 = 120;

/// The machine the rows' runners report to admission: idle, with room.
const QUIET_MACHINE: &str = r#"{
"disk_free_gb": 100, "disk_total_gb": 200, "mem_available_mib": 8192}"#;

fn ssh_config() -> String {
    format!("{}/.ssh/config", stig::var(stig::HOME_VAR).unwrap())
}

/// How long one command of a row on a runner may take: past it the row fails with the command's name.
const COMMAND: std::time::Duration = std::time::Duration::from_secs(60);

/// SCRIPT's stdout on RUNNER; panics when it fails or takes longer than [`COMMAND`].
fn sh(b: &saman::Blocking, runner: &str, script: &str) -> String {
    let out = ratatoskr::proc::Command::new("ssh")
        .args(["-F", &ssh_config(), "-o", "BatchMode=yes", runner])
        .arg(script)
        .deadline(COMMAND)
        .output(b)
        .unwrap_or_else(|e| panic!("{runner}: {script}: {e}"));
    assert!(
        out.status.success(),
        "{runner}: {script}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// The programs of a runner's bundle: a `serve` whose bundle lacks one refuses the health check's canary, so its runner is
/// never ready.
const BUNDLE: [&str; 4] = ["sleipnir", "drgnx-key", "drgnx-njosn", "drgnx-view"];

/// A fresh runner root NAME on RUNNER: the shared programs as bundle `test`, and the quiet machine. It is on the runner's
/// storage volume when there is one, else in its home: an overlay's upper folder can't be on the fake runner's own overlay,
/// and without an overlay the pool has no layers.
fn root(b: &saman::Blocking, runner: &str, name: &str) -> String {
    let share =
        stig::var("DRGNX_FLEET_SHARE").expect("DRGNX_FLEET_SHARE: run through fleet.sh test");
    for p in BUNDLE {
        assert!(
            eitri::fs::present(b, PathBuf::from(&share).join(p)),
            "fleet.sh test puts {p} in the share"
        );
    }
    let base = sh(
        b,
        runner,
        "test -w /fleet/storage && echo /fleet/storage || echo $HOME",
    );
    let root = format!("{base}/{name}");
    let from = BUNDLE.map(|p| format!("/fleet/share/{p}")).join(" ");
    sh(
        b,
        runner,
        &format!(
            "rm -rf {root} && mkdir -p {root}/bin/test && cp {from} {root}/bin/test/ \
             && printf %s '{QUIET_MACHINE}' > {root}/test-machine.json"
        ),
    );
    root
}

/// The fake runner's base image, by digest.
fn image(b: &saman::Blocking, runner: &str) -> String {
    let d = sh(
        b,
        runner,
        "podman image inspect registry.fedoraproject.org/fedora:45 --format '{{.Digest}}'",
    );
    format!("registry.fedoraproject.org/fedora@{d}")
}

/// `serve` in ROOT on RUNNER over one `ssh`: its stdin and stdout are the control channel.
fn serve(
    b: &saman::Blocking,
    runner: &str,
    root: &str,
    prefix: &str,
    hub: &str,
) -> (Channels, ratatoskr::proc::Piped) {
    let mut child = ratatoskr::proc::Command::new("ssh")
        .args(["-F", &ssh_config(), "-o", "BatchMode=yes", runner])
        .arg(format!(
            "{root}/bin/test/sleipnir serve --root {root} --prefix {prefix} --hub-id {hub}"
        ))
        .spawn_piped(b)
        .expect("ssh");
    let control = Channel::new(
        Box::new(child.stdin.take().unwrap()),
        Box::new(child.stdout.take().unwrap()),
    );
    let idle = || Channel::new(Box::new(tokio::io::sink()), Box::new(tokio::io::empty()));
    let channels = Channels {
        control,
        bulk_in: idle(),
        bulk_out: idle(),
    };
    (channels, child)
}

/// The wall clock as the queue takes it: a value, never waited on.
fn now() -> u64 {
    skuld::host_now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// Drains the queue's link events into it, ticks it, and returns what CHECK makes of it, within the wait.
async fn drive<T>(
    q: &Queue,
    events: &mut UnboundedReceiver<LinkEvent>,
    outcomes: &mut Vec<Outcome>,
    what: &str,
    mut check: impl FnMut(&Queue, &[Outcome]) -> Option<T>,
) -> T {
    skuld::wait_until_async(what, WAIT, || {
        while let Ok(ev) = events.try_recv() {
            if let LinkEvent::Lost { why, .. } = &ev {
                panic!("the link was lost waiting for {what}: {why}");
            }
            outcomes.extend(q.on_link(ev, now()));
        }
        outcomes.extend(q.tick(now()).outcomes);
        std::future::ready(check(q, outcomes))
    })
    .await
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

/// This harness's address on the fleet network, as RUNNER reaches it.
fn harness_addr(runner: &str) -> IpAddr {
    let s = UdpSocket::bind("0.0.0.0:0").unwrap();
    s.connect((runner, 22)).unwrap();
    s.local_addr().unwrap().ip()
}

/// A smart-HTTP origin on this harness (git's own `http-backend` behind a minimal HTTP/1.1 server) over the
/// repositories in ROOT: its port.
fn origin_server(root: PathBuf) -> u16 {
    let l = TcpListener::bind("0.0.0.0:0").unwrap();
    let port = l.local_addr().unwrap().port();
    saman::spawn_thread("origin-server", move |b| {
        for s in l.incoming().flatten() {
            serve_one(b, s, &root);
        }
    })
    .unwrap();
    port
}

fn serve_one(b: &saman::Blocking, mut s: TcpStream, root: &Path) {
    let mut r = BufReader::new(s.try_clone().unwrap());
    let mut line = String::new();
    r.read_line(&mut line).unwrap();
    let mut words = line.split_whitespace();
    let (method, target) = (
        words.next().unwrap_or("").to_string(),
        words.next().unwrap_or("").to_string(),
    );
    let mut headers = BTreeMap::new();
    loop {
        let mut h = String::new();
        if r.read_line(&mut h).unwrap() == 0 || h == "\r\n" || h == "\n" {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let mut body = Vec::new();
    if let Some(n) = headers.get("content-length") {
        body.resize(n.parse().unwrap(), 0);
        r.read_exact(&mut body).unwrap();
    } else if headers
        .get("transfer-encoding")
        .is_some_and(|v| v.eq_ignore_ascii_case("chunked"))
    {
        loop {
            let mut size = String::new();
            r.read_line(&mut size).unwrap();
            let n = usize::from_str_radix(size.trim().split(';').next().unwrap(), 16).unwrap();
            let mut chunk = vec![0; n + 2];
            r.read_exact(&mut chunk).unwrap();
            if n == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..n]);
        }
    }
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let mut cgi = Command::new("git");
    cgi.arg("http-backend")
        .env_clear()
        .env("PATH", stig::var_os("PATH").unwrap())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_PROJECT_ROOT", root)
        .env("GIT_HTTP_EXPORT_ALL", "1")
        .env("PATH_INFO", path)
        .env("QUERY_STRING", query)
        .env("REQUEST_METHOD", &method)
        .env("REMOTE_ADDR", "127.0.0.1")
        .env("CONTENT_LENGTH", body.len().to_string());
    for (h, var) in [
        ("content-type", "CONTENT_TYPE"),
        ("content-encoding", "HTTP_CONTENT_ENCODING"),
        ("git-protocol", "GIT_PROTOCOL"),
    ] {
        if let Some(v) = headers.get(h) {
            cgi.env(var, v);
        }
    }
    let mut child = cgi.spawn(b, Io::Pipe, Io::Pipe, Io::Inherit).unwrap();
    child.stdin.take().unwrap().write_all(&body).unwrap();
    let out = child.wait_with_output().unwrap();
    let o = out.stdout;
    let split = o
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| (i, 4))
        .or_else(|| o.windows(2).position(|w| w == b"\n\n").map(|i| (i, 2)))
        .unwrap();
    let head = String::from_utf8_lossy(&o[..split.0]).to_string();
    let rest = &o[split.0 + split.1..];
    let mut status = "200 OK".to_string();
    let mut reply = Vec::new();
    for h in head.lines() {
        match h.strip_prefix("Status:") {
            Some(st) => status = st.trim().to_string(),
            None => reply.extend_from_slice(format!("{h}\r\n").as_bytes()),
        }
    }
    let mut msg = format!("HTTP/1.1 {status}\r\n").into_bytes();
    msg.extend_from_slice(&reply);
    msg.extend_from_slice(
        format!(
            "Content-Length: {}\r\nConnection: close\r\n\r\n",
            rest.len()
        )
        .as_bytes(),
    );
    msg.extend_from_slice(rest);
    s.write_all(&msg).unwrap();
}

/// The project: a public origin (a bare repository served over HTTP to the runner) and the user's worktree of it
/// with one commit pushed.
struct Project {
    origin: PathBuf,
    work: PathBuf,
    blobs: PathBuf,
}

impl Project {
    fn new(b: &saman::Blocking, dir: &Path, runner: &str) -> Project {
        let served = dir.join("served");
        eitri::fs::create_dir_all(b, &served).unwrap();
        let origin = served.join("origin.git");
        git(b, dir, &["init", "-q", "--bare", origin.to_str().unwrap()]);
        let work = dir.join("work");
        eitri::fs::create_dir_all(b, &work).unwrap();
        git(b, &work, &["init", "-q"]);
        let port = origin_server(served);
        let url = format!("http://{}:{port}/origin.git", harness_addr(runner));
        git(b, &work, &["remote", "add", "origin", &url]);
        let p = Project {
            origin,
            work,
            blobs: dir.join("blobs"),
        };
        p.commit(b, "hello.txt", "hello from origin\n");
        p.push(b);
        p
    }

    fn commit(&self, b: &saman::Blocking, file: &str, text: &str) {
        let path = self.work.join(file);
        if let Some(parent) = path.parent() {
            eitri::fs::create_dir_all(b, parent).unwrap();
        }
        eitri::fs::write(b, path, text).unwrap();
        git(b, &self.work, &["add", "-A"]);
        git(b, &self.work, &["commit", "-qm", file]);
    }

    /// Pushes to the origin, and the worktree's refs/remotes/origin follow, as after a `git push`.
    fn push(&self, b: &saman::Blocking) {
        let o = self.origin.to_str().unwrap();
        git(b, &self.work, &["push", "-q", o, "HEAD:main"]);
        git(
            b,
            &self.work,
            &["fetch", "-q", o, "+refs/heads/*:refs/remotes/origin/*"],
        );
    }

    fn freeze(&self, b: &saman::Blocking, shared_overlay: bool) -> Frozen {
        sync::freeze(
            b,
            &self.work,
            &[],
            Visibility::Public,
            shared_overlay,
            &self.blobs,
        )
        .expect("the inputs freeze")
    }
}

/// A queue on DIR whose one local slot a job holds, and the `shared` runner r1 (serve in ROOT).
fn queue_shared(
    b: &saman::Blocking,
    dir: &Path,
    root: &str,
    prefix: &str,
    hub: &str,
    img: &str,
) -> (
    ratatoskr::runners::queue::TestQueue,
    UnboundedReceiver<LinkEvent>,
    ratatoskr::proc::Piped,
) {
    queue_on(b, dir, root, prefix, hub, img, RunnerTrust::Shared)
}

/// [`queue_shared`] with r1 of TRUST.
fn queue_on(
    b: &saman::Blocking,
    dir: &Path,
    root: &str,
    prefix: &str,
    hub: &str,
    img: &str,
    trust: RunnerTrust,
) -> (
    ratatoskr::runners::queue::TestQueue,
    UnboundedReceiver<LinkEvent>,
    ratatoskr::proc::Piped,
) {
    let (q, events) = Queue::for_test(
        b,
        QueueCfg {
            hub_id: hub.into(),
            exec_root: dir.join("exec"),
            local: LocalRunner::new(b, Admission::Fixed(1), dir),
            store: dir.join("runtime.db"),
            disks: urdr::disk::Disks::default(),
        },
    );
    q.adopt_on_owner("xbusy", Priority::P1, now());
    let (channels, child) = serve(b, "r1", root, prefix, hub);
    let session = Session::start(
        "r1",
        Default::default(),
        channels,
        q.route(),
        q.link_events(),
    );
    q.add_runner_on_owner(
        RemoteRunner {
            os: Default::default(),
            name: "r1".into(),
            trust,
            arch: std::env::consts::ARCH.into(),
            accept: forseti::Accept::All,
            grace_s: 600,
            image: Some(img.into()),
            role: forseti::MachineRole::Dedicated,
            enabled: Default::default(),
        },
        session,
    );
    (q, events, child)
}

/// Job ID running SCRIPT in the project's tree (in IMAGE), with its inputs FROZEN.
fn job(id: &str, script: &str, frozen: Frozen, image: &str) -> Submit {
    let spec = JobSpec {
        name: id.into(),
        kind: Kind::Test,
        weight: Weight::Light,
        suite: None,
        tree: frozen.worktree.clone(),
        cwd: PathBuf::from("."),
        command: vec!["sh".into(), "-c".into(), script.into()],
        select: None,
        needs: vec![],
        inputs_extra: vec![],
        inputs_outside: vec![],
        features: vec![],
        cores: Range { min: 1, max: 1 },
        mem_mib: Range { min: 64, max: 256 },
        disk_gib: 0,
        timeout_s: 600,
        restartable: true,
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
        trust: frozen.trust(&[]),
        keys: vec![],
        local_only: false,
        writes: vec![],
        derived: Default::default(),
        artifacts: Default::default(),
        os: Default::default(),
    };
    Submit {
        id: id.into(),
        session: Some("s1".into()),
        own: Priority::P3,
        spec,
        place: Placement {
            send: SendMode::All,
            image: Some(image.into()),
            ..Placement::default()
        },
        pending: serde_json::Value::Null,
        inputs: Some(frozen),
    }
}

/// Waits until r1 is in rotation (its `hello-ok`).
async fn ready(q: &Queue, events: &mut UnboundedReceiver<LinkEvent>, outcomes: &mut Vec<Outcome>) {
    drive(q, events, outcomes, "r1 ready", |q, _| {
        q.runner_on_owner("r1")
            .filter(|r| r.state.is_ready())
            .map(|_| ())
    })
    .await;
}

/// Ticks the queue a few times with r1 ready: job ID is offered nowhere, and waits saying WHY (a part of it).
fn stays_here(q: &Queue, id: &str, why: &str) {
    for _ in 0..5 {
        q.tick(now());
        let row = q.row_on_owner(id).expect("the row");
        assert_eq!(
            (row.machine.as_deref(), row.attempt),
            (None, None),
            "{row:?}"
        );
        let w = row.waiting.unwrap_or_default();
        assert!(w.contains(why), "{id}: {w:?} doesn't say {why:?}");
    }
}

/// Job ID's result, once its runner sent it.
async fn result(
    q: &Queue,
    events: &mut UnboundedReceiver<LinkEvent>,
    outcomes: &mut Vec<Outcome>,
    id: &str,
) -> serde_json::Value {
    drive(q, events, outcomes, &format!("{id}'s result"), |_, o| {
        o.iter().find_map(|o| match o {
            Outcome::Done { id: x, result, .. } if x == id => Some(result.clone()),
            _ => None,
        })
    })
    .await
}

mod sync_rows {
    use super::*;

    /// [C] a public project's job with one commit the origin lacks is `private`, so it never goes to the shared
    /// runner, and its row's refusal for that runner says "1 commit not on origin". Once pushed, a new job of the project is
    /// public and is offered to it; the first job's inputs stay as they were frozen.
    #[test]
    #[ignore = "fleet"]
    fn one_unpushed_commit_keeps_a_public_job_off_shared() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let (prefix, hub) = ("flh7", "hubh7");
                let root = root(b, "r1", "fl-h7");
                let img = image(b, "r1");
                let dir = tempfile::tempdir().unwrap();
                let p = Project::new(b, dir.path(), "r1");
                p.commit(b, "ahead.txt", "not pushed\n");
                let (q, mut events, _child) = queue_shared(b, dir.path(), &root, prefix, hub, &img);
                let mut outcomes = vec![];
                ready(&q, &mut events, &mut outcomes).await;
                let ahead = p.freeze(b, false);
                assert_eq!(ahead.trust(&[]), forseti::JobTrust::Private);
                q.submit_on_owner(job("xahead", "true", ahead, &img), now());
                stays_here(
                    &q,
                    "xahead",
                    "r1: 1 commit not on origin; runner r1 is shared",
                );
                p.push(b);
                q.submit_on_owner(job("xpushed", "true", p.freeze(b, false), &img), now());
                let row = drive(&q, &mut events, &mut outcomes, "xpushed offered", |q, _| {
                    q.row_on_owner("xpushed").filter(|r| r.machine.is_some())
                })
                .await;
                assert_eq!((row.machine.as_deref(), row.attempt), (Some("r1"), Some(1)));
                stays_here(
                    &q,
                    "xahead",
                    "r1: 1 commit not on origin; runner r1 is shared",
                );
            })
        })
        .unwrap()
    }

    /// [C] A public job on the shared runner: the runner fetches the commit from the origin itself (into its mirror,
    /// with no bundle from the hub), checks its slot out, and the job reads the committed file.
    #[test]
    #[ignore = "fleet"]
    fn the_shared_runner_fetches_from_origin() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let (prefix, hub) = ("florigin", "huborigin");
                let root = root(b, "r1", "fl-origin");
                let img = image(b, "r1");
                let dir = tempfile::tempdir().unwrap();
                let p = Project::new(b, dir.path(), "r1");
                let (q, mut events, _child) = queue_shared(b, dir.path(), &root, prefix, hub, &img);
                let mut outcomes = vec![];
                ready(&q, &mut events, &mut outcomes).await;
                let f = p.freeze(b, false);
                let repo = f.repo.clone();
                q.submit_on_owner(job("xorigin", "cat hello.txt", f, &img), now());
                let r = result(&q, &mut events, &mut outcomes, "xorigin").await;
                assert_eq!(r["verdict"], "Pass", "{r}");
                let log = eitri::fs::read_to_string_async(dir.path().join("exec/xorigin/log"))
                    .await
                    .unwrap_or_default();
                assert!(log.contains("hello from origin"), "{log}");
                let refs = sh(
                    b,
                    "r1",
                    &format!("git --git-dir {root}/git/{repo} for-each-ref --format='%(refname)'"),
                );
                assert!(refs.contains("refs/origin/heads/main"), "{refs}");
                assert!(
                    !refs.contains("refs/hub/"),
                    "nothing came from the hub: {refs}"
                );
            })
        })
        .unwrap()
    }

    /// [C] An uncommitted file keeps a public job off the shared runner while the project's
    /// `runners.shared-overlay` is off; on, a file that looks like a secret still does, naming it; a clean
    /// overlay goes, the job reads it, and its result comes back as the shared runner's.
    #[test]
    #[ignore = "fleet"]
    fn shared_overlay_off_by_default_and_scanned_when_on() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let (prefix, hub) = ("flover", "hubover");
                let root = root(b, "r1", "fl-over");
                let img = image(b, "r1");
                let dir = tempfile::tempdir().unwrap();
                let p = Project::new(b, dir.path(), "r1");
                eitri::fs::write_async(p.work.join("note.txt"), "overlay!\n")
                    .await
                    .unwrap();
                let (q, mut events, _child) = queue_shared(b, dir.path(), &root, prefix, hub, &img);
                let mut outcomes = vec![];
                ready(&q, &mut events, &mut outcomes).await;
                q.submit_on_owner(job("xoff", "cat note.txt", p.freeze(b, false), &img), now());
                stays_here(&q, "xoff", "runners.shared-overlay");
                // split, so the repository's own secret check passes this file
                let key = concat!("AKIA", "IOSFODNN7EXAMPLE");
                eitri::fs::write_async(
                    p.work.join("leak.txt"),
                    format!("aws_access_key_id = {key}\n"),
                )
                .await
                .unwrap();
                q.submit_on_owner(job("xleak", "cat note.txt", p.freeze(b, true), &img), now());
                stays_here(&q, "xleak", "leak.txt");
                eitri::fs::remove_file_async(p.work.join("leak.txt"))
                    .await
                    .unwrap();
                q.submit_on_owner(job("xon", "cat note.txt", p.freeze(b, true), &img), now());
                let r = result(&q, &mut events, &mut outcomes, "xon").await;
                assert_eq!(r["verdict"], "Pass", "{r}");
                // a shared runner's result comes back named as the shared runner's, so it is labelled and never counts for a
                // gate
                let shared = outcomes.iter().find_map(|o| match o {
                    Outcome::Done { id, shared, .. } if id == "xon" => Some(shared.clone()),
                    _ => None,
                });
                assert_eq!(shared, Some(Some("r1".to_string())), "{outcomes:?}");
                let log = eitri::fs::read_to_string_async(dir.path().join("exec/xon/log"))
                    .await
                    .unwrap_or_default();
                assert!(log.contains("overlay!"), "{log}");
                stays_here(&q, "xoff", "runners.shared-overlay");
            })
        })
        .unwrap()
    }

    /// [C] A job that declares `writes` and `outputs`, on a `mine` runner, runs in a private copy: its change comes
    /// back as a patch and its output as an archive, both in the job's folder before its verdict; at the verdict the
    /// change is applied to the worktree (it is as the job's inputs were frozen) and the output unpacked.
    #[test]
    #[ignore = "fleet"]
    fn a_runners_changes_and_outputs_come_back() {
        saman::entry(|b| saman::block_on_current(async move {
            let (prefix, hub) = ("flret", "hubret");
            let root = root(b, "r1","fl-ret");
            let img = image(b, "r1");
            let dir = tempfile::tempdir().unwrap();
            let p = Project::new(b, dir.path(),"r1");
            let (q, mut events, _child) =
                queue_on(b, dir.path(), &root, prefix, hub, &img, RunnerTrust::Mine);
            let mut outcomes = vec![];
            ready(&q, &mut events, &mut outcomes).await;
            let script =
                "echo 'from the runner' >> hello.txt && mkdir -p dist && echo built > dist/out.txt";
            let mut s = job("xret", script, p.freeze(b,false), &img);
            s.place.writes = vec!["hello.txt".into()];
            s.spec.outputs = vec!["dist/**".into()];
            q.submit_on_owner(s, now());
            let done = drive(&q, &mut events, &mut outcomes, "xret's result", |_, o| {
                o.iter().find_map(|o| match o {
                    Outcome::Done { id, .. } if id == "xret" => Some(o.clone()),
                    _ => None,
                })
            })
            .await;
            let Outcome::Done { result, back, .. } = done else {
                unreachable!()
            };
            assert_eq!(result["verdict"], "Pass", "{result}");
            let job_dir = dir.path().join("exec/xret");
            let patch = eitri::fs::read_to_string_async(job_dir.join("returned.patch"))
                .await
                .unwrap_or_default();
            assert!(patch.contains("+from the runner"), "{patch:?}");
            assert!(eitri::fs::present_async(&job_dir.join("returned.outputs")).await);
            let back = back.expect("what came back");
            let lines = returned::take_back(b, &job_dir,&back, false, &|_, _| Ok(()));
            assert_eq!(
                lines,
                vec![
                    format!(
                        "its outputs: 1 file in {}",
                        job_dir.join("outputs").display()
                    ),
                    "runner r1's changes were applied to 1 file".to_string(),
                ]
            );
            assert_eq!(
                eitri::fs::read_to_string_async(p.work.join("hello.txt"))
                    .await
                    .unwrap(),
                "hello from origin\nfrom the runner\n"
            );
            assert_eq!(
                eitri::fs::read_to_string_async(job_dir.join("outputs/dist/out.txt"))
                    .await
                    .unwrap(),
                "built\n"
            );
        }))
        .unwrap()
    }
}

/// The output pool's rows over a real `serve`: a stage's declared output is a folder that the next job borrows. The
/// "tool" is a shell script of the row's own (the fixtures' cargo, CMake and pnpm images wait for their pinned digests
/// in the registry), so these rows prove the pool, not a toolchain.
mod pool_rows {
    use super::*;
    use forseti::{Derived, OutputDecl, Point, Reuse, TrimDecl};

    /// A job like [`job`] on worktree TREE whose stage declares the output `target` (REUSE) at `$OUT`.
    fn pooled(
        id: &str,
        script: &str,
        frozen: Frozen,
        image: &str,
        tree: &str,
        reuse: Reuse,
    ) -> Submit {
        let mut s = job(id, script, frozen, image);
        s.spec.tree = PathBuf::from(tree);
        s.spec.derived = Derived {
            outputs: vec![OutputDecl {
                name: "target".into(),
                path: "target".into(),
                point: Point::Env("OUT".into()),
                mtime: true,
                reuse,
                trim: TrimDecl::default(),
            }],
            expand: true,
            env: vec![("OUT".into(), "{out:target}".into())],
            ..Derived::default()
        };
        s
    }

    /// Submits S and waits for its result: the verdict.
    async fn run(
        b: &saman::Blocking,
        q: &Queue,
        events: &mut UnboundedReceiver<LinkEvent>,
        outcomes: &mut Vec<Outcome>,
        s: Submit,
    ) -> String {
        let id = s.id.clone();
        q.submit_on_owner(s, now());
        let done = drive(q, events, outcomes, &format!("{id}'s result"), |_, o| {
            o.iter().find_map(|o| match o {
                Outcome::Done { id: i, result, .. } if *i == id => Some(result.clone()),
                _ => None,
            })
        })
        .await;
        let verdict = done["verdict"].as_str().unwrap_or("?").to_string();
        if verdict != "Pass" {
            // the job's own log, from the runner, says why
            let log = done["log"].as_str().unwrap_or("/dev/null");
            let text = sh(b, "r1", &format!("tail -c 3000 {log} 2>&1"));
            panic!("{id} ended {verdict}: {done}\n{text}");
        }
        verdict
    }

    /// The shell "tool": builds a unit into $OUT only when its source differs from what $OUT holds, logging each build.
    const BUILD: &str = "for u in u1 u2; do \
        if [ ! -e $OUT/$u.src ] || [ \"$(cat $u)\" != \"$(cat $OUT/$u.src)\" ]; then cp $u $OUT/$u.src; echo built $u >> $OUT/log; fi; done";

    /// [C] two worktrees take turns on one folder: the second job rebuilds only the unit that differs.
    #[test]
    #[ignore = "fleet"]
    fn fleet_two_worktrees_reuse_one_folder_and_rebuild_only_the_changed_unit() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let (prefix, hub) = ("flpl1", "hubpl1");
                let root = root(b, "r1", "fl-pl1");
                let img = image(b, "r1");
                let dir = tempfile::tempdir().unwrap();
                let p = Project::new(b, dir.path(), "r1");
                p.commit(b, "u1", "one\n");
                p.commit(b, "u2", "two\n");
                let (q, mut events, _child) =
                    queue_on(b, dir.path(), &root, prefix, hub, &img, RunnerTrust::Mine);
                let mut outcomes = vec![];
                ready(&q, &mut events, &mut outcomes).await;
                let first = format!("{BUILD}; [ \"$(cat $OUT/log)\" = \"built u1\nbuilt u2\" ]");
                let a = pooled(
                    "xpl1a",
                    &first,
                    p.freeze(b, false),
                    &img,
                    "/src/a",
                    Reuse::Always,
                );
                assert_eq!(run(b, &q, &mut events, &mut outcomes, a).await, "Pass");
                // another worktree, u2 changed: only u2 is built again, in the same folder
                p.commit(b, "u2", "two, changed\n");
                let second =
                    format!("{BUILD}; [ \"$(cat $OUT/log)\" = \"built u1\nbuilt u2\nbuilt u2\" ]");
                let other = pooled(
                    "xpl1b",
                    &second,
                    p.freeze(b, false),
                    &img,
                    "/src/b",
                    Reuse::Always,
                );
                assert_eq!(run(b, &q, &mut events, &mut outcomes, other).await, "Pass");
            })
        })
        .unwrap()
    }

    /// [C] a worktree whose files are older than the folder's output never tests stale code: A's file is older than the
    /// output B built, yet A's job rebuilds it.
    #[test]
    #[ignore = "fleet"]
    fn fleet_a_worktree_older_than_the_folder_never_tests_stale_code() {
        saman::entry(|b| saman::block_on_current(async move {
            let (prefix, hub) = ("flpl2", "hubpl2");
            let root = root(b, "r1","fl-pl2");
            let img = image(b, "r1");
            let dir = tempfile::tempdir().unwrap();
            let p = Project::new(b, dir.path(),"r1");
            let (q, mut events, _child) =
                queue_on(b, dir.path(), &root, prefix, hub, &img, RunnerTrust::Mine);
            let mut outcomes = vec![];
            ready(&q, &mut events, &mut outcomes).await;
            // a tool that trusts mtimes: it rebuilds only when its source is newer than its output
            let tool = "if [ ! -e $OUT/built ] || [ f.txt -nt $OUT/built ]; then cp f.txt $OUT/built; fi; \
                        [ \"$(cat $OUT/built)\" = \"$(cat f.txt)\" ]";
            p.commit(b, "f.txt", "A code\n");
            let a0 = pooled(
                "xpl2a0",
                tool,
                p.freeze(b,false),
                &img,
                "/src/a",
                Reuse::Always,
            );
            assert_eq!(run(b, &q,&mut events, &mut outcomes, a0).await, "Pass");
            p.commit(b, "f.txt", "B code\n");
            let b1 = pooled(
                "xpl2b1",
                tool,
                p.freeze(b,false),
                &img,
                "/src/b",
                Reuse::Always,
            );
            assert_eq!(run(b, &q,&mut events, &mut outcomes, b1).await, "Pass");
            // A's file has the age it had before B built: only the manifest says it differs from what was built
            p.commit(b, "f.txt", "A code\n");
            let a2 = pooled(
                "xpl2a2",
                tool,
                p.freeze(b,false),
                &img,
                "/src/a",
                Reuse::Always,
            );
            assert_eq!(
                run(b, &q,&mut events, &mut outcomes, a2).await,
                "Pass",
                "A's job tested the code B built"
            );
        }))
        .unwrap()
    }

    /// [C] an output tied to lock files is reused only with the same lock files: a changed lock takes another folder.
    #[test]
    #[ignore = "fleet"]
    fn fleet_node_modules_is_reused_only_with_the_same_lock() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let (prefix, hub) = ("flpl3", "hubpl3");
                let root = root(b, "r1", "fl-pl3");
                let img = image(b, "r1");
                let dir = tempfile::tempdir().unwrap();
                let p = Project::new(b, dir.path(), "r1");
                let (q, mut events, _child) =
                    queue_on(b, dir.path(), &root, prefix, hub, &img, RunnerTrust::Mine);
                let mut outcomes = vec![];
                ready(&q, &mut events, &mut outcomes).await;
                let lock = || Reuse::Lock(vec!["lock.txt".into()]);
                p.commit(b, "lock.txt", "v1\n");
                let install = "[ ! -e $OUT/installed ] && echo yes > $OUT/installed";
                let first = pooled("xpl3a", install, p.freeze(b, false), &img, "/src/a", lock());
                assert_eq!(run(b, &q, &mut events, &mut outcomes, first).await, "Pass");
                // the same lock (another file changed): nothing to install, the folder is reused
                p.commit(b, "other.txt", "x\n");
                let same = pooled(
                    "xpl3b",
                    "[ -e $OUT/installed ]",
                    p.freeze(b, false),
                    &img,
                    "/src/b",
                    lock(),
                );
                assert_eq!(run(b, &q, &mut events, &mut outcomes, same).await, "Pass");
                // a changed lock: a folder of its own, empty
                p.commit(b, "lock.txt", "v2\n");
                let other = pooled("xpl3c", install, p.freeze(b, false), &img, "/src/c", lock());
                assert_eq!(run(b, &q, &mut events, &mut outcomes, other).await, "Pass");
            })
        })
        .unwrap()
    }

    /// A stage job like [`pooled`] whose pass is recorded per unit: its units are the two folders `u1` and `u2`, listed
    /// by the runner in the job's container as `lines`, and its "tool" counts its own runs in `$OUT/log` (it expects
    /// N earlier ones).
    fn recorded(b: &saman::Blocking, id: &str, n: u32, frozen: Frozen, img: &str) -> Submit {
        use ratatoskr::runners::check::PackJob;
        use ratatoskr::runners::frozen::FrozenFiles;
        use ratatoskr::runners::unitcache::UnitCache;
        let script =
            format!("[ \"$(cat $OUT/log 2>/dev/null | wc -l)\" = {n} ] && echo ran >> $OUT/log");
        let files = FrozenFiles::new(b, &frozen).unwrap().files().to_vec();
        let mut s = pooled(id, &script, frozen.clone(), img, "/src/a", Reuse::Always);
        s.place.pack = Some(PackJob {
            stage: "units".into(),
            stage_id: forseti::stage::StageId {
                stage: "units".into(),
                key: forseti::stage::KeyCfg {
                    lists: true,
                    ..Default::default()
                },
                ..Default::default()
            },
            tree_key: frozen.input_key.clone(),
            units: Some(UnitCache {
                list: vec!["sh".into(), "-c".into(), "printf 'u1 u1\\nu2 u2\\n'".into()],
                reader: "lines".into(),
                template: s.spec.command.clone(),
                tree_key: frozen.input_key.clone(),
                files: Some(Arc::new(files)),
                ..UnitCache::default()
            }),
            ..PackJob::default()
        });
        s
    }

    /// [C] a second check of an unchanged tree runs no unit, and a change to one unit runs again: the runner lists the
    /// units in its container, the hub keys them and answers with what to run (`units-plan`), and a pass records them.
    /// The tool counts its runs, so a run that should have been skipped fails the next one's count.
    #[test]
    #[ignore = "fleet"]
    fn fleet_a_second_check_of_an_unchanged_tree_runs_no_unit() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let (prefix, hub) = ("flun1", "hubun1");
                let root = root(b, "r1", "fl-un1");
                let img = image(b, "r1");
                let dir = tempfile::tempdir().unwrap();
                let p = Project::new(b, dir.path(), "r1");
                p.commit(b, "u1/f", "one\n");
                p.commit(b, "u2/f", "two\n");
                let (q, mut events, _child) =
                    queue_on(b, dir.path(), &root, prefix, hub, &img, RunnerTrust::Mine);
                let mut outcomes = vec![];
                ready(&q, &mut events, &mut outcomes).await;
                // the first check runs the stage once (no earlier run) and records both units
                let first = recorded(b, "xun1a", 0, p.freeze(b, false), &img);
                assert_eq!(run(b, &q, &mut events, &mut outcomes, first).await, "Pass");
                // the same tree: every unit has a record, so the stage does not run (it would find one earlier run, not
                // the zero it expects, and end red)
                let second = recorded(b, "xun1b", 0, p.freeze(b, false), &img);
                assert_eq!(run(b, &q, &mut events, &mut outcomes, second).await, "Pass");
                // one unit changed: the stage runs again, after exactly the one earlier run
                p.commit(b, "u2/f", "two, changed\n");
                let third = recorded(b, "xun1c", 1, p.freeze(b, false), &img);
                assert_eq!(run(b, &q, &mut events, &mut outcomes, third).await, "Pass");
            })
        })
        .unwrap()
    }

    /// A stage job like [`recorded`] whose stage has `key-paths` (one claimed folder per unit, `g1` and `g2`) and a
    /// selector dialect: SCRIPT gets the names of the units that run as its arguments.
    fn grouped(b: &saman::Blocking, id: &str, script: &str, frozen: Frozen, img: &str) -> Submit {
        use ratatoskr::runners::check::PackJob;
        use ratatoskr::runners::frozen::FrozenFiles;
        use ratatoskr::runners::unitcache::UnitCache;
        let files = FrozenFiles::new(b, &frozen).unwrap().files().to_vec();
        let mut s = pooled(id, script, frozen.clone(), img, "/src/a", Reuse::Always);
        let template: Vec<String> = ["sh", "-c", script, "sh", "{rows}"]
            .map(String::from)
            .to_vec();
        s.place.pack = Some(PackJob {
            stage: "conformance".into(),
            stage_id: forseti::stage::StageId {
                stage: "conformance".into(),
                key: forseti::stage::KeyCfg {
                    lists: true,
                    extras: forseti::passkey::Extras {
                        key_paths: vec![
                            ("g1".into(), vec!["g1/".into()]),
                            ("g2".into(), vec!["g2/".into()]),
                        ],
                        ..Default::default()
                    },
                    ..Default::default()
                },
                ..Default::default()
            },
            tree_key: frozen.input_key.clone(),
            units: Some(UnitCache {
                list: vec!["sh".into(), "-c".into(), "printf 'g1 g1\\ng2 g2\\n'".into()],
                reader: "lines".into(),
                dialect: Some("args:{name}".into()),
                template,
                tree_key: frozen.input_key.clone(),
                files: Some(Arc::new(files)),
                ..UnitCache::default()
            }),
            ..PackJob::default()
        });
        s
    }

    /// [C] (Task 40) a stage with `key-paths` and a dialect: a scenario edit under one group's folder reruns that group
    /// only. The first check runs the stage and records both groups, the second (same tree) runs nothing (its script
    /// would fail), and after an edit under `g2/` the stage runs with the one argument `g2`.
    #[test]
    #[ignore = "fleet"]
    fn fleet_a_scenario_edit_reruns_one_conformance_group() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let (prefix, hub) = ("flkp1", "hubkp1");
                let root = root(b, "r1", "fl-kp1");
                let img = image(b, "r1");
                let dir = tempfile::tempdir().unwrap();
                let p = Project::new(b, dir.path(), "r1");
                p.commit(b, "g1/f", "one\n");
                p.commit(b, "g2/f", "two\n");
                let (q, mut events, _child) =
                    queue_on(b, dir.path(), &root, prefix, hub, &img, RunnerTrust::Mine);
                let mut outcomes = vec![];
                ready(&q, &mut events, &mut outcomes).await;
                let first = grouped(b, "xkp1a", "true", p.freeze(b, false), &img);
                assert_eq!(run(b, &q, &mut events, &mut outcomes, first).await, "Pass");
                // every group has a record: nothing runs (this script would end red if it did)
                let second = grouped(b, "xkp1b", "false", p.freeze(b, false), &img);
                assert_eq!(run(b, &q, &mut events, &mut outcomes, second).await, "Pass");
                // g2's scenario changed: the stage runs, and only g2 is asked for
                p.commit(b, "g2/f", "two, changed\n");
                let third = grouped(b, "xkp1c", "[ \"$*\" = g2 ]", p.freeze(b, false), &img);
                assert_eq!(run(b, &q, &mut events, &mut outcomes, third).await, "Pass");
            })
        })
        .unwrap()
    }

    /// The rows of a job that waits for a pool folder in the hub's queue. The queue is in the row's process; the runner is a
    /// real `serve` with real jobs on real folders. The order is forced by two locks and no wait on time: a job parks on
    /// a FIFO in its container, and the row holds a folder's `hold` as an ended job's `job-exec` does for a moment.
    mod waits {
        use super::*;
        use sleipnir::proto::Frame;
        use std::cell::RefCell;
        use tokio::io::AsyncReadExt as _;

        /// A job's end that the row chooses.
        const PARK: &str = "mkfifo /tmp/gate; read x < /tmp/gate";

        /// What the runner said so far.
        #[derive(Default)]
        struct Seen {
            /// The folders that each `merge-waiting` refusal of a job named.
            refused: BTreeMap<String, Vec<Vec<String>>>,
            started: BTreeMap<String, stund::Instant>,
            lost: u32,
        }

        /// A lock file held shared by a process on the runner; [`Held::let_go`] ends the process.
        struct Held(ratatoskr::proc::Piped);

        impl Held {
            async fn take(b: &saman::Blocking, lock: &str) -> Held {
                let mut child = Command::new("ssh")
                    .args(["-F", &ssh_config(), "-o", "BatchMode=yes", "r1"])
                    .arg(format!(
                        "flock -s -w 10 '{lock}' sh -c 'echo held; cat > /dev/null'"
                    ))
                    .spawn_piped(b)
                    .expect("ssh");
                let mut said = [0; 5];
                let out = child.stdout.as_mut().unwrap();
                stund::timeout(COMMAND, out.read_exact(&mut said))
                    .await
                    .expect("the lock is taken in time")
                    .expect("the lock is held");
                assert_eq!(&said, b"held\n");
                Held(child)
            }

            /// The process ends (its stdin closes) and the kernel lets the lock go: the moment before it.
            fn let_go(&mut self) -> stund::Instant {
                let at = stund::Instant::now();
                drop(self.0.stdin.take());
                at
            }
        }

        /// The hub's queue and the runner r1.
        struct Rig {
            q: ratatoskr::runners::queue::TestQueue,
            events: UnboundedReceiver<LinkEvent>,
            outcomes: Vec<Outcome>,
            seen: Seen,
            /// The `ssh` that carries `serve`: it lives as long as the rig.
            _serve: ratatoskr::proc::Piped,
            project: Project,
            root: String,
            prefix: &'static str,
            hub: &'static str,
            img: String,
            /// The answer of the last [`Rig::look`]: a wait that ends without what it waits for prints it.
            looked: RefCell<String>,
        }

        impl Rig {
            /// NAME: the row's own word. No layer stacks on another (`stack-max` 0), so a job whose source waits for its merge
            /// waits too.
            async fn new(
                b: &saman::Blocking,
                dir: &Path,
                (prefix, hub): (&'static str, &'static str),
            ) -> Rig {
                let root = root(b, "r1", &format!("fl-{prefix}"));
                let img = image(b, "r1");
                let project = Project::new(b, dir, "r1");
                let (q, events, serve) =
                    queue_on(b, dir, &root, prefix, hub, &img, RunnerTrust::Mine);
                q.read_sizing(Arc::new(|| serde_json::json!({"merge": {"stack-max": 0}})));
                let mut rig = Rig {
                    q,
                    events,
                    outcomes: vec![],
                    seen: Seen::default(),
                    _serve: serve,
                    project,
                    root,
                    prefix,
                    hub,
                    img,
                    looked: RefCell::default(),
                };
                rig.ready().await;
                rig
            }

            /// Waits until r1 is in rotation. A health check that failed ends the row at once, in the check's words: the next
            /// one comes later than the wait.
            async fn ready(&mut self) {
                use runstav::methods::runners::RunnerStatus;
                self.until("r1 ready", |r| {
                    let state = r.q.runner_on_owner("r1")?.state;
                    if let RunnerStatus::Unproven { failed: Some(why) } = &state {
                        panic!("r1's health check: {why}");
                    }
                    state.is_ready().then_some(())
                })
                .await;
            }

            /// SCRIPT's answer on r1, kept for the words of a wait that ends without what it waits for.
            fn look(&self, b: &saman::Blocking, script: &str) -> String {
                let said = sh(b, "r1", script);
                *self.looked.borrow_mut() = format!("{script}: {said}");
                said
            }

            /// Takes the link's events into the queue, notes them, and returns what CHECK makes of it, within [`WAIT`] of
            /// elapsed time: a check can be a command on the runner, which takes longer than the wait's own step.
            async fn until<T>(
                &mut self,
                what: &str,
                mut check: impl FnMut(&Rig) -> Option<T>,
            ) -> T {
                let from = stund::Instant::now();
                self.looked.get_mut().clear();
                skuld::wait_until_async(what, WAIT, || {
                    while let Ok(ev) = self.events.try_recv() {
                        self.note(&ev);
                        self.outcomes.extend(self.q.on_link(ev, now()));
                    }
                    self.outcomes.extend(self.q.tick(now()).outcomes);
                    let got = check(self);
                    if got.is_none() && from.elapsed().as_secs() >= WAIT {
                        panic!(
                            "{}: {what}: not within {WAIT} s; the last look: {}; refused: {:?}; started: {:?}; links lost: {}",
                            self.prefix,
                            self.looked.borrow(),
                            self.seen.refused,
                            self.seen.started.keys(),
                            self.seen.lost
                        );
                    }
                    std::future::ready(got)
                })
                .await
            }

            fn note(&mut self, ev: &LinkEvent) {
                match ev {
                    LinkEvent::Lost { .. } => self.seen.lost += 1,
                    LinkEvent::Frame { frame, .. } => match frame {
                        Frame::Refuse {
                            r,
                            reason: Some(forseti::WaitReason::MergeWaiting { folders, .. }),
                            ..
                        } => self
                            .seen
                            .refused
                            .entry(r.job.clone())
                            .or_default()
                            .push(folders.clone()),
                        Frame::Started { r, .. } => {
                            let at = stund::Instant::now();
                            self.seen.started.entry(r.job.clone()).or_insert(at);
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }

            /// Submits job ID of STAGE with SCRIPT; stages share one output, and MODE says what this one keeps of it.
            fn submit(
                &self,
                b: &saman::Blocking,
                (id, stage): (&str, &str),
                script: &str,
                mode: forseti::OutputsMode,
            ) {
                let frozen = self.project.freeze(b, false);
                let mut s = pooled(id, script, frozen, &self.img, "/src/a", Reuse::Always);
                s.spec.name = stage.into();
                s.spec.derived.outputs_share = "compiled".into();
                s.spec.derived.outputs_mode = mode;
                self.q.submit_on_owner(s, now());
            }

            /// Job ID's result, once its end came.
            fn ended(&self, id: &str) -> Option<serde_json::Value> {
                self.outcomes.iter().find_map(|o| match o {
                    Outcome::Done { id: i, result, .. } if i == id => Some(result.clone()),
                    _ => None,
                })
            }

            /// The row fails: job ID ended with DONE, and its log says more.
            fn fell(b: &saman::Blocking, id: &str, done: &serde_json::Value) -> ! {
                let log = done["log"].as_str().unwrap_or("/dev/null");
                let text = sh(b, "r1", &format!("tail -c 3000 {log} 2>&1"));
                panic!("{id}: {done}\n{text}");
            }

            /// Job ID passed: its result.
            async fn passed(&mut self, b: &saman::Blocking, id: &str) -> serde_json::Value {
                let done = self.until(&format!("{id}'s result"), |r| r.ended(id)).await;
                if done["verdict"] != "Pass" {
                    Self::fell(b, id, &done);
                }
                done
            }

            /// The container of job ID's first attempt, as the runner names it: its prefix and the attempt's run id.
            fn container(&self, id: &str) -> String {
                format!("{}-{id}_1", self.prefix)
            }

            /// Waits until job ID is at its FIFO. A job that ended before it fails the row at once.
            async fn parked(&mut self, b: &saman::Blocking, id: &str) {
                self.until(&format!("{id} started"), |r| {
                    r.seen.started.get(id).copied()
                })
                .await;
                let at = format!(
                    "podman exec {} test -p /tmp/gate 2>&1 && echo yes || echo \"no: $?\"",
                    self.container(id)
                );
                self.until(&format!("{id} at its gate"), |r| {
                    if let Some(done) = r.ended(id) {
                        Self::fell(b, id, &done);
                    }
                    (r.look(b, &at) == "yes").then_some(())
                })
                .await;
            }

            fn go(&self, b: &saman::Blocking, id: &str) {
                let c = self.container(id);
                sh(
                    b,
                    "r1",
                    &format!("podman exec {c} sh -c 'echo go > /tmp/gate'"),
                );
            }

            /// The one pool folder, as a path below the pool.
            fn folder(&self, b: &saman::Blocking) -> String {
                let all = sh(
                    b,
                    "r1",
                    &format!(
                        "cd {}/pool && find . -name layers -prune -o -path '*/target/o*/hold' -print",
                        self.root
                    ),
                );
                let one = all
                    .strip_prefix("./")
                    .and_then(|p| p.strip_suffix("/hold"))
                    .unwrap_or_default();
                assert!(!one.is_empty() && !one.contains('\n'), "one folder: {all}");
                one.to_string()
            }

            /// The pid of `serve`.
            fn pid(&self, b: &saman::Blocking) -> String {
                let at = format!("pgrep -f '^{}/bin/test/sleipnir [s]erve'", self.root);
                sh(b, "r1", &at)
            }

            /// Waits until a look of `serve` met the lock that the row holds: a thread of it waits for a lock.
            async fn met_the_lock(&mut self, b: &saman::Blocking) {
                let pid = self.pid(b);
                let at =
                    // `grep` ends with 1 when it counts none, and with 2 on an error
                    format!("grep -Ec -- '-> FLOCK +ADVISORY +WRITE +{pid} ' /proc/locks || test $? = 1");
                self.until("serve waits for the lock", |r| {
                    (r.look(b, &at) != "0").then_some(())
                })
                .await;
            }

            /// Waits until each of IDS was refused at least N times for FOLDER, and none started.
            async fn refused(&mut self, ids: &[&str], n: usize, folder: &str) {
                let id = format!("output:{folder}");
                self.until(&format!("{ids:?} refused {n} time(s)"), |r| {
                    ids.iter()
                        .all(|j| r.seen.refused.get(*j).is_some_and(|x| x.len() >= n))
                        .then_some(())
                })
                .await;
                for j in ids {
                    let named = self.seen.refused.get(*j).unwrap();
                    assert!(named.iter().all(|f| *f == [id.clone()]), "{j}: {named:?}");
                    assert!(!self.seen.started.contains_key(*j), "{j} started");
                }
            }

            /// A build of the first tree makes the folder, then a build of the second tree ends in a layer over it while the
            /// row holds the folder's lock: the folder merges and then owes a walk that cannot run. Three scratches of the
            /// second tree arrive after the merge's end, the first alone (before that end a scratch stacks on the closed layer
            /// and starts at once). Each is refused and waits.
            async fn three_wait(&mut self, b: &saman::Blocking) -> (String, Held) {
                let keep = forseti::OutputsMode::Keep;
                self.project.commit(b, "u1", "one\n");
                self.submit(b, ("xa", "build"), "echo one > $OUT/made", keep);
                self.passed(b, "xa").await;
                self.project.commit(b, "u1", "two\n");
                let second =
                    format!("[ \"$(cat $OUT/made)\" = one ]; echo two > $OUT/made; {PARK}");
                self.submit(b, ("xb", "build"), &second, keep);
                self.parked(b, "xb").await;
                let folder = self.folder(b);
                let dir = format!("{}/pool/{folder}", self.root);
                let held = Held::take(b, &format!("{dir}/hold")).await;
                self.go(b, "xb");
                self.passed(b, "xb").await;
                // the merge's end renames each layer folder `lN` to `gone-…`; the folder `layers` stays
                let layers = format!("find '{dir}/layers' -maxdepth 1 -name 'l[0-9]*' | wc -l");
                assert_eq!(
                    self.look(b, &format!("test -d '{dir}/layers' && echo yes || echo no")),
                    "yes"
                );
                self.until("the merge's end", |r| {
                    (r.look(b, &layers) == "0").then_some(())
                })
                .await;
                self.scratch(b, "xw1");
                self.refused(&["xw1"], 1, &folder).await;
                self.scratch(b, "xw2");
                self.scratch(b, "xw3");
                self.refused(&["xw1", "xw2", "xw3"], 1, &folder).await;
                self.met_the_lock(b).await;
                (folder, held)
            }

            /// Scratch ID: it passes only on the second build's files.
            fn scratch(&self, b: &saman::Blocking, id: &str) {
                let script = "[ \"$(cat $OUT/made)\" = two ]";
                self.submit(b, (id, "suite"), script, forseti::OutputsMode::Scratch);
            }

            /// The three scratches started from FOLDER after LET_GO, and passed. One line for each says what it started from,
            /// how long it waited, how many refusals it met, and the time from the lock's end to its `started` frame.
            async fn three_passed(
                &mut self,
                b: &saman::Blocking,
                folder: &str,
                let_go: stund::Instant,
            ) {
                let name = folder.rsplit('/').next().unwrap().to_string();
                for id in ["xw1", "xw2", "xw3"] {
                    let done = self.passed(b, id).await;
                    let lend = &done["lend"];
                    let f = &lend["folders"][0];
                    let from = ["layered_over", "seeded_from"]
                        .iter()
                        .find_map(|k| f[*k].as_str());
                    assert_eq!(
                        (from, &f["warm"]),
                        (Some(name.as_str()), &serde_json::json!(true)),
                        "{id}: {lend}"
                    );
                    let started = self.seen.started[id];
                    annall::eline!(
                        "{}: {id}: from {name}, waited {} s, {} refusal(s), started {} ms after the lock's end",
                        self.prefix,
                        lend["waited_s"],
                        self.seen.refused[id].len(),
                        started.saturating_duration_since(let_go).as_millis()
                    );
                }
            }
        }

        /// [C] Three scratches arrive while the folder of their build merges or owes its walk. None starts empty: each waits
        /// in the hub, and the end of the process that holds the folder is the one event that starts them, from the build.
        #[test]
        #[ignore = "fleet"]
        fn fleet_three_scratches_wait_for_the_build_and_start_from_it() {
            saman::entry(|b| {
                saman::block_on_current(async move {
                    let dir = tempfile::tempdir().unwrap();
                    let mut r = Rig::new(b, dir.path(), ("flw1", "hubw1")).await;
                    let (folder, mut held) = r.three_wait(b).await;
                    let let_go = held.let_go();
                    r.three_passed(b, &folder, let_go).await;
                    assert_eq!(r.seen.lost, 0, "one link");
                })
            })
            .unwrap()
        }

        /// [C] The runner dies between the refusals and `outputs-free`, and the folder is still held when the new one starts.
        /// The scratches are offered again, wait again, and start from the build when the lock goes: none hangs.
        #[test]
        #[ignore = "fleet"]
        fn fleet_a_restart_between_the_refusal_and_the_free_word_loses_no_job() {
            saman::entry(|b| {
                saman::block_on_current(async move {
                    let dir = tempfile::tempdir().unwrap();
                    let mut r = Rig::new(b, dir.path(), ("flw2", "hubw2")).await;
                    let (folder, mut held) = r.three_wait(b).await;
                    let before = r.pid(b);
                    let kill = format!("pkill -KILL -f '^{}/bin/test/sleipnir [s]erve'", r.root);
                    sh(b, "r1", &kill);
                    r.until("the link's loss", |r| (r.seen.lost > 0).then_some(()))
                        .await;
                    let told: Vec<usize> = ["xw1", "xw2", "xw3"]
                        .iter()
                        .map(|j| r.seen.refused[*j].len())
                        .collect();
                    let (channels, serve) = serve(b, "r1", &r.root, r.prefix, r.hub);
                    r._serve = serve;
                    let session = Session::start(
                        "r1",
                        Default::default(),
                        channels,
                        r.q.route(),
                        r.q.link_events(),
                    );
                    assert!(r.q.set_session_on_owner("r1", session));
                    r.ready().await;
                    for (j, n) in ["xw1", "xw2", "xw3"].iter().zip(told) {
                        r.refused(&[*j], n + 1, &folder).await;
                    }
                    r.met_the_lock(b).await;
                    assert_ne!(r.pid(b), before, "a new serve");
                    let let_go = held.let_go();
                    r.three_passed(b, &folder, let_go).await;
                })
            })
            .unwrap()
        }

        /// [C] A scratch folder that a process still holds at its job's end goes when that process ends, with no restart of
        /// `serve`. The row's own `flock` stands for the job's `job-exec`, whose last moment no row can stretch; it is the same
        /// lock on the same file, taken while the job runs.
        #[test]
        #[ignore = "fleet"]
        fn fleet_a_held_scratch_folder_goes_without_a_restart() {
            saman::entry(|b| {
                saman::block_on_current(async move {
                    let dir = tempfile::tempdir().unwrap();
                    let mut r = Rig::new(b, dir.path(), ("flw3", "hubw3")).await;
                    let script = format!("echo x > $OUT/made; {PARK}");
                    r.submit(b, ("xs", "suite"), &script, forseti::OutputsMode::Scratch);
                    r.parked(b, "xs").await;
                    let (folder, pid) = (r.folder(b), r.pid(b));
                    let path = format!("{}/pool/{folder}", r.root);
                    let mut held = Held::take(b, &format!("{path}/hold")).await;
                    r.go(b, "xs");
                    r.passed(b, "xs").await;
                    r.met_the_lock(b).await;
                    let there = format!("test -d '{path}' && echo yes || echo no");
                    assert_eq!(sh(b, "r1", &there), "yes", "a held folder stays");
                    let let_go = held.let_go();
                    r.until("the scratch folder goes", |r| {
                        (r.look(b, &there) == "no").then_some(())
                    })
                    .await;
                    assert_eq!(r.pid(b), pid, "the same serve");
                    annall::eline!(
                        "flw3: the scratch folder went at most {} ms after the lock's end",
                        let_go.elapsed().as_millis()
                    );
                })
            })
            .unwrap()
        }
    }
}

mod telemetry_rows {
    use super::*;
    use ratatoskr::runners::telemetry::Sink;
    use runstav::methods::runners::TelemetryBatch;
    use sleipnir::proto::telemetry::Level;
    use std::sync::Mutex;

    /// A sink that keeps every batch it is given.
    fn keeping() -> (Sink, Arc<Mutex<Vec<TelemetryBatch>>>) {
        let kept: Arc<Mutex<Vec<TelemetryBatch>>> = Arc::default();
        let k = kept.clone();
        (
            Box::new(move |v| {
                if let Ok(b) = serde_json::from_value(v) {
                    saman::lock(&k).push(b);
                }
                true
            }),
            kept,
        )
    }

    /// The first sample at LEVEL under ID in BATCHES with METRIC among its values.
    fn seen(
        batches: &Mutex<Vec<TelemetryBatch>>,
        level: &str,
        id: impl Fn(&str) -> bool,
        metric: &str,
    ) -> Option<runstav::methods::runners::TelemetrySample> {
        saman::lock(batches)
            .iter()
            .flat_map(|b| b.samples.iter())
            .find(|s| s.level == level && id(&s.id) && s.values.iter().any(|v| v.metric == metric))
            .cloned()
    }

    /// [C] A synced job runs on r1 (so it holds a slot) while a viewer watches the job, slot and runner levels: the
    /// stream shows the job's memory under its id, the slot with the job on it (one job, its memory), and the
    /// machine's memory; and a range over the last minute finds the job's series in the runner's own history.
    #[test]
    #[ignore = "fleet"]
    fn fleet_runner_top_shows_a_running_job_and_its_slot() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let (prefix, hub) = ("fltop", "hubtop");
                let root = root(b, "r1", "fl-top");
                let img = image(b, "r1");
                let dir = tempfile::tempdir().unwrap();
                let p = Project::new(b, dir.path(), "r1");
                // shared: the runner fetches the pushed commit from the origin itself (a `mine` runner's job is sent as a
                // bundle, built on the caller's thread)
                let (q, mut events, _child) = queue_shared(b, dir.path(), &root, prefix, hub, &img);
                let mut outcomes = vec![];
                ready(&q, &mut events, &mut outcomes).await;
                let (jobs, job_batches) = keeping();
                let (slots, slot_batches) = keeping();
                let (machine, machine_batches) = keeping();
                let watches = [
                    q.telemetry_watch_on_owner("r1", Level::Job, vec![], 50, jobs),
                    q.telemetry_watch_on_owner("r1", Level::Slot, vec![], 50, slots),
                    q.telemetry_watch_on_owner("r1", Level::Runner, vec![], 50, machine),
                ]
                .map(|w| w.expect("watch"));
                q.submit_on_owner(job("xtop", "sleep 20", p.freeze(b, false), &img), now());
                drive(
                    &q,
                    &mut events,
                    &mut outcomes,
                    "the job's memory seen",
                    |_, _| seen(&job_batches, "job", |id| id == "xtop", "mem_mib"),
                )
                .await;
                let slot = drive(&q, &mut events, &mut outcomes, "its slot seen", |_, _| {
                    seen(&slot_batches, "slot", |_| true, "mem_mib").filter(|s| {
                        s.values
                            .iter()
                            .any(|v| v.metric == "jobs" && v.value == 1.0)
                    })
                })
                .await;
                assert!(!slot.id.is_empty(), "{slot:?}");
                assert!(
                    seen(
                        &machine_batches,
                        "runner",
                        |id| id == "runner",
                        "mem_avail_mib"
                    )
                    .is_some(),
                    "the machine's series came too"
                );
                let at = stund::wall()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_millis() as u64;
                let mut rx = q
                    .telemetry_range_on_owner(
                        "r1",
                        sleipnir::proto::telemetry::Range {
                            level: Level::Job,
                            ids: vec!["xtop".into()],
                            from: at - 60_000,
                            to: at + 1000,
                            step_ms: 0,
                        },
                    )
                    .expect("ask the history");
                let h = drive(&q, &mut events, &mut outcomes, "the history", |_, _| {
                    rx.try_recv().ok()
                })
                .await;
                assert!(
                    h.series
                        .iter()
                        .any(|s| s.id == "xtop" && s.metric == "mem_mib"),
                    "{h:?}"
                );
                for w in watches {
                    q.telemetry_unwatch(w);
                }
            })
        })
        .unwrap()
    }
}
