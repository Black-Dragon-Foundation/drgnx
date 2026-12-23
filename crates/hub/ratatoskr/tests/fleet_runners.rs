//! The hub's runner rows over real SSH to a real `sleipnir serve` in a fake runner (`#[ignore = "fleet"]`,
//! test/runners/): the link session, the queue's placement, the health check. They run in a fleet's harness only:
//!
//! ```text
//! cargo test -p ratatoskr --features fleet --test fleet --no-run
//! # the bundle each row installs, in the fleet's share (`fleet.sh put`): the programs of tests/support/fleet_root.rs
//! fleet.sh up --runners 1
//! DRGNX_FLEET_TEST_BIN=<the test binary> fleet.sh test --test-threads=1 fleet_runners::
//! ```
//!
//! Each row installs the shared bundle (a `test-hooks` build) into a runner root of its own and writes the quiet
//! machine's figures there (`test-machine.json`), so admission reads the fake runner, not the desktop's load and
//! disk. Every row is [C]: a real `serve`, and the jobs it starts, announce their state in frames or files, and the
//! row waits on that state; a job that must stay running parks on a FIFO in its container until the row writes to it.
#![cfg(target_os = "linux")]

use forseti::{Expect, JobSpec, JobTrust, Kind, Lane, Priority, Range, Weight};
use ratatoskr::proc::Command;
use ratatoskr::runners::link::{LinkEvent, Route, Session};
use ratatoskr::runners::local::{Admission, LocalRunner};
use ratatoskr::runners::queue::{
    Outcome, Placement, Queue, QueueCfg, RemoteRunner, SendMode, Submit,
};
use ratatoskr::runners::transport::{Channel, Channels};
use serde_json::json;
use sleipnir::proto::{AttemptState, Frame, JobRef, Nonce, PROTO_VERSION};
use std::path::PathBuf;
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

fn ssh(runner: &str) -> Command {
    let mut c = Command::new("ssh");
    c.args(["-F", &ssh_config(), "-o", "BatchMode=yes", runner]);
    c
}

/// SCRIPT's stdout on RUNNER; panics when it fails.
fn sh_bytes(b: &saman::Blocking, runner: &str, script: &str) -> Vec<u8> {
    let out = ssh(runner).arg(script).output(b).expect("ssh");
    assert!(
        out.status.success(),
        "{runner}: {script}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

fn sh(b: &saman::Blocking, runner: &str, script: &str) -> String {
    String::from_utf8_lossy(&sh_bytes(b, runner, script))
        .trim()
        .to_string()
}

/// A fresh runner root NAME on RUNNER, with the quiet machine.
fn root(b: &saman::Blocking, runner: &str, name: &str) -> String {
    crate::fleet_root::install(b, name, QUIET_MACHINE, |script| sh(b, runner, script))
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

fn spec(script: &str) -> JobSpec {
    JobSpec {
        name: "fleet".into(),
        kind: Kind::Test,
        weight: Weight::Light,
        suite: None,
        tree: PathBuf::from("/src/p"),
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
        trust: JobTrust::Private,
        keys: vec![],
        local_only: false,
        writes: vec![],
        derived: Default::default(),
        artifacts: Default::default(),
        os: Default::default(),
    }
}

/// The hub's log of one attempt: only frames about R (its nonce too) are written, to PATH.
struct OneLog {
    r: JobRef,
    path: PathBuf,
}

impl Route for OneLog {
    fn log_path(&self, _b: &saman::Blocking, _runner: &str, r: &JobRef) -> Option<PathBuf> {
        (*r == self.r).then(|| self.path.clone())
    }
}

/// A link to `serve` in ROOT on RUNNER over one `ssh` (its stdin and stdout are the control channel).
struct Link {
    session: Session,
    events: UnboundedReceiver<LinkEvent>,
    child: ratatoskr::proc::Piped,
}

impl Link {
    fn open(
        b: &saman::Blocking,
        runner: &str,
        root: &str,
        prefix: &str,
        hub: &str,
        route: Arc<dyn Route>,
    ) -> Link {
        let (channels, child) = serve(b, runner, root, prefix, hub);
        let (tx, events) = tokio::sync::mpsc::unbounded_channel();
        Link {
            session: Session::start(runner, Default::default(), channels, route, tx),
            events,
            child,
        }
    }
}

/// `serve` in ROOT on RUNNER over one `ssh`: its stdin and stdout are the control channel.
fn serve(
    b: &saman::Blocking,
    runner: &str,
    root: &str,
    prefix: &str,
    hub: &str,
) -> (Channels, ratatoskr::proc::Piped) {
    serve_with(b, runner, root, prefix, hub, "")
}

/// [`serve`] with EXTRA options after the usual ones.
fn serve_with(
    b: &saman::Blocking,
    runner: &str,
    root: &str,
    prefix: &str,
    hub: &str,
    extra: &str,
) -> (Channels, ratatoskr::proc::Piped) {
    let mut child = ratatoskr::proc::Command::new("ssh")
        .args(["-F", &ssh_config(), "-o", "BatchMode=yes", runner])
        .arg(format!(
            "{root}/bin/test/sleipnir serve --root {root} --prefix {prefix} --hub-id {hub} {extra}"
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

impl Link {
    fn send(&self, f: Frame) {
        assert!(self.session.send(f), "the link has ended");
    }

    /// The first event PICK takes, within the wait.
    async fn next<T>(&mut self, what: &str, mut pick: impl FnMut(&LinkEvent) -> Option<T>) -> T {
        let events = &mut self.events;
        skuld::wait_until_async(what, WAIT, || {
            let mut got = None;
            while got.is_none() {
                match events.try_recv() {
                    Ok(e) => got = pick(&e),
                    Err(tokio::sync::mpsc::error::TryRecvError::Empty) => break,
                    Err(e) => panic!("the link's events ended while waiting for {what}: {e}"),
                }
            }
            std::future::ready(got)
        })
        .await
    }

    async fn frame<T>(&mut self, what: &str, mut pick: impl FnMut(&Frame) -> Option<T>) -> T {
        self.next(what, |e| match e {
            LinkEvent::Frame { frame, .. } => pick(frame),
            LinkEvent::Lost { why, .. } => panic!("the link was lost waiting for {what}: {why}"),
            _ => None,
        })
        .await
    }

    async fn hello(&mut self, hub: &str) -> Vec<sleipnir::proto::AttemptInfo> {
        self.send(Frame::Machine {
            role: forseti::MachineRole::Dedicated,
            sizing: Box::default(),
        });
        self.send(Frame::Hello {
            version: PROTO_VERSION,
            hub_id: hub.into(),
        });
        self.frame("hello-ok", |f| match f {
            Frame::HelloOk { attempts, .. } => Some(attempts.clone()),
            _ => None,
        })
        .await
    }

    /// Cuts the channel: ssh killed, so `serve` sees an EOF without `bye`.
    async fn cut(mut self) {
        annall::done(self.child.kill().await, "fleet_runners");
    }
}

/// Drains the queue's link events into it, ticks it, and returns what CHECK makes of it, within the wait. The queue's
/// own loop does this in the hub.
async fn drive<T>(
    q: &Queue,
    events: &mut UnboundedReceiver<LinkEvent>,
    outcomes: &mut Vec<Outcome>,
    what: &str,
    check: impl FnMut(&Queue, &[Outcome]) -> Option<T>,
) -> T {
    drive_at(q, events, outcomes, what, 0, check).await
}

/// [`drive`] with the hub's clock OFFSET seconds off the runner's.
async fn drive_at<T>(
    q: &Queue,
    events: &mut UnboundedReceiver<LinkEvent>,
    outcomes: &mut Vec<Outcome>,
    what: &str,
    offset: u64,
    mut check: impl FnMut(&Queue, &[Outcome]) -> Option<T>,
) -> T {
    skuld::wait_until_async(what, WAIT, || {
        while let Ok(ev) = events.try_recv() {
            if let LinkEvent::Lost { why, .. } = &ev {
                panic!("the link was lost waiting for {what}: {why}");
            }
            // the session reads the skew on both ends' wall clocks: the hub's OFFSET is the runner's clock behind
            let ev = match ev {
                LinkEvent::Clock {
                    runner,
                    mut skew,
                    slow,
                    watch,
                } => {
                    skew.ms -= offset as i64 * 1000;
                    LinkEvent::Clock {
                        runner,
                        skew,
                        slow,
                        watch,
                    }
                }
                ev => ev,
            };
            outcomes.extend(q.on_link(ev, now() + offset));
        }
        outcomes.extend(q.tick(now() + offset).outcomes);
        std::future::ready(check(q, outcomes))
    })
    .await
}

/// A queue on a temporary folder whose one local slot JOB holds, and runner r1 (serve in ROOT) added with IMAGE for its
/// health check's canary.
fn queue_with_r1(
    b: &saman::Blocking,
    dir: &std::path::Path,
    root: &str,
    prefix: &str,
    hub: &str,
    img: &str,
) -> (
    ratatoskr::runners::queue::TestQueue,
    UnboundedReceiver<LinkEvent>,
    ratatoskr::proc::Piped,
) {
    // this machine takes light jobs only, but while its heavy mode is on: the rows may place a heavy job here
    let local = LocalRunner::new(b, Admission::Fixed(1), dir);
    local.set_heavy_until(Some(now() + 3600));
    let (q, events) = Queue::for_test(
        b,
        QueueCfg {
            hub_id: hub.into(),
            exec_root: dir.to_path_buf(),
            local,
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
            trust: forseti::RunnerTrust::Mine,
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

/// A heavy job ID for any runner, run in IMAGE (none: the runner can't start it).
fn heavy_job(id: &str, image: Option<&str>) -> Submit {
    let mut s = spec(&format!("echo {id}"));
    s.weight = Weight::Heavy;
    Submit {
        id: id.into(),
        session: Some("s1".into()),
        own: Priority::P3,
        spec: s,
        place: Placement {
            heavy: true,
            send: SendMode::Heavy,
            image: image.map(String::from),
            ..Placement::default()
        },
        pending: serde_json::Value::Null,
        inputs: None,
    }
}

/// Benches r1, which is ready: one program of its bundle in ROOT is moved away, so two health checks fail, a strike each.
async fn bench_r1(
    b: &saman::Blocking,
    q: &Queue,
    events: &mut UnboundedReceiver<LinkEvent>,
    outcomes: &mut Vec<Outcome>,
    root: &str,
) {
    drive(q, events, outcomes, "r1 ready", |q, _| {
        q.runner_on_owner("r1").filter(|r| r.state.is_ready())
    })
    .await;
    sh(
        b,
        "r1",
        &format!("mv {root}/bin/test/drgnx-view {root}/drgnx-view.away"),
    );
    for n in 1..=2 {
        q.check_now_on_owner("r1");
        drive(q, events, outcomes, &format!("strike {n}"), |q, _| {
            q.runner_on_owner("r1").filter(|r| r.strikes >= n)
        })
        .await;
    }
}

mod health {
    use super::*;

    /// [C] Two jobs with no image to run them in end `infra: setup`, each after its counted tries, and bench no healthy
    /// runner: the health check that each such end makes due passes and clears the strike.
    #[test]
    #[ignore = "fleet"]
    fn a_broken_image_ends_its_jobs_and_benches_no_healthy_runner() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let (prefix, hub) = ("flbench", "hubbench");
                let root = root(b, "r1", "fl-bench");
                let img = image(b, "r1");
                let dir = tempfile::tempdir().unwrap();
                let (q, mut events, _child) =
                    queue_with_r1(b, dir.path(), &root, prefix, hub, &img);
                let mut outcomes = vec![];
                for id in ["xbad1", "xbad2"] {
                    q.submit_on_owner(heavy_job(id, None), now());
                }
                drive(
                    &q,
                    &mut events,
                    &mut outcomes,
                    "both jobs ended and r1 in rotation with no strike",
                    |q, o| {
                        let r1 = q.runner_on_owner("r1")?;
                        assert!(!r1.state.text().starts_with("benched"), "{r1:?}");
                        let done = o
                            .iter()
                            .filter(
                                |o| matches!(o, Outcome::Done { id, .. } if id.starts_with("xbad")),
                            )
                            .count();
                        (done == 2 && r1.state.is_ready() && r1.strikes == 0).then_some(())
                    },
                )
                .await;
                for o in &outcomes {
                    if let Outcome::Done { id, result, .. } = o {
                        assert_eq!(
                            result["verdict"],
                            json!({"Infra": "setup"}),
                            "{id}: {result}"
                        );
                    }
                }
            })
        })
        .unwrap()
    }

    /// [C] Two failed health checks (a program of its bundle is gone) bench a runner, and the next heavy job runs on this
    /// machine, never there. Once the program is back, a health check that passes (the probe and the contract, the canary
    /// `true` in its image under the caps, disk above the guard, its clock within 2 s) returns it to rotation with no
    /// strikes.
    #[test]
    #[ignore = "fleet"]
    fn a_passing_check_returns_with_zero_strikes() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let (prefix, hub) = ("flcheck", "hubcheck");
                let root = root(b, "r1", "fl-check");
                let img = image(b, "r1");
                let dir = tempfile::tempdir().unwrap();
                let (q, mut events, _child) =
                    queue_with_r1(b, dir.path(), &root, prefix, hub, &img);
                let mut outcomes = vec![];
                bench_r1(b, &q, &mut events, &mut outcomes, &root).await;
                let r1 = q.runner_on_owner("r1").expect("r1");
                let state = r1.state.text();
                assert!(state.starts_with("benched: health check: "), "{r1:?}");
                assert!(state.contains("lacks `drgnx-view`"), "{r1:?}");
                assert_eq!(r1.strikes, 2);
                q.release_on_owner("xbusy");
                q.submit_on_owner(heavy_job("xgood", Some(&img)), now());
                // placed, or still waiting after many looks: the row then says why it waits
                let mut looks = 0;
                let row = drive(
                    &q,
                    &mut events,
                    &mut outcomes,
                    "the next job placed",
                    |q, _| {
                        looks += 1;
                        q.row_on_owner("xgood")
                            .filter(|r| r.machine.is_some() || looks > 1000)
                    },
                )
                .await;
                assert_eq!(row.machine.as_deref(), Some("local"), "{row:?}");
                sh(
                    b,
                    "r1",
                    &format!("mv {root}/drgnx-view.away {root}/bin/test/drgnx-view"),
                );
                q.check_now_on_owner("r1");
                // judged: back in rotation, or a third strike naming what failed
                let r1 = drive(
                    &q,
                    &mut events,
                    &mut outcomes,
                    "r1's check judged",
                    |q, _| {
                        q.runner_on_owner("r1")
                            .filter(|r| r.state.is_ready() || r.strikes > 2)
                    },
                )
                .await;
                assert!(r1.state.is_ready(), "{r1:?}");
                assert_eq!((r1.strikes, r1.last.as_deref()), (0, None), "{r1:?}");
            })
        })
        .unwrap()
    }

    /// [C] A runner whose clock is more than 2 s off the hub's fails its first health check, so it takes no job, and its
    /// state says why. No strike: it was in no rotation yet.
    #[test]
    #[ignore = "fleet"]
    fn clock_skew_over_2s_fails_the_check() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let (prefix, hub) = ("flskew", "hubskew");
                let root = root(b, "r1", "fl-skew");
                let img = image(b, "r1");
                let dir = tempfile::tempdir().unwrap();
                let (q, mut events, _child) =
                    queue_with_r1(b, dir.path(), &root, prefix, hub, &img);
                let mut outcomes = vec![];
                // the hub's clock 5 s ahead of the runner's
                let r1 = drive_at(
                    &q,
                    &mut events,
                    &mut outcomes,
                    "r1's check judged",
                    5,
                    |q, _| {
                        q.runner_on_owner("r1").filter(|r| {
                            r.state.is_ready() || r.state.text().contains("health check failed")
                        })
                    },
                )
                .await;
                let state = r1.state.text();
                // the reading has the link's own error in it, so it is about 5 s
                let off = state
                    .split_once("clock is ")
                    .and_then(|(_, t)| t.split_once(" s off the hub's"))
                    .and_then(|(n, _)| n.parse::<f64>().ok());
                assert!(off.is_some_and(|s| (-5.5..=-4.5).contains(&s)), "{state}");
                assert_eq!(r1.strikes, 0, "{r1:?}");
            })
        })
        .unwrap()
    }
}

/// The wall clock as the queue takes it: a value, never waited on.
fn now() -> u64 {
    skuld::host_now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

mod queue {
    use super::*;

    /// [C] The project sends only heavy jobs (`runners.send heavy`), and this machine's one slot is taken: the
    /// heavy job is offered to the runner and runs there, the light one waits here, saying why. A real `serve` admits
    /// and runs the heavy one; its result comes back through the link.
    #[test]
    #[ignore = "fleet"]
    fn a_job_marked_heavy_goes_to_the_runner_with_send_heavy() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let (r1, prefix, hub) = ("r1", "flheavy", "hubheavy");
                let root = root(b, r1, "fl-heavy");
                let img = image(b, r1);
                let dir = tempfile::tempdir().unwrap();
                let (q, mut events) = Queue::for_test(
                    b,
                    QueueCfg {
                        hub_id: hub.into(),
                        exec_root: dir.path().to_path_buf(),
                        local: LocalRunner::new(b, Admission::Fixed(1), dir.path()),
                        store: dir.path().join("runtime.db"),
                        disks: urdr::disk::Disks::default(),
                    },
                );
                q.adopt_on_owner("xbusy", Priority::P1, now());
                let (channels, _child) = serve(b, r1, &root, prefix, hub);
                let session =
                    Session::start(r1, Default::default(), channels, q.route(), q.link_events());
                q.add_runner_on_owner(
                    RemoteRunner {
                        os: Default::default(),
                        name: r1.into(),
                        trust: forseti::RunnerTrust::Mine,
                        arch: std::env::consts::ARCH.into(),
                        accept: forseti::Accept::All,
                        grace_s: 600,
                        image: Some(img.clone()),
                        role: forseti::MachineRole::Dedicated,
                        enabled: Default::default(),
                    },
                    session,
                );
                let place = |heavy: bool| Placement {
                    heavy,
                    send: SendMode::Heavy,
                    image: Some(img.clone()),
                    ..Placement::default()
                };
                let mut heavy = spec("echo heavy");
                heavy.weight = Weight::Heavy;
                for (id, spec, heavy) in [
                    ("xheavy", heavy, true),
                    ("xlight", spec("echo light"), false),
                ] {
                    q.submit_on_owner(
                        Submit {
                            id: id.into(),
                            session: Some("s1".into()),
                            own: Priority::P3,
                            spec,
                            place: place(heavy),
                            pending: serde_json::Value::Null,
                            inputs: None,
                        },
                        now(),
                    );
                }
                let mut outcomes = vec![];
                let heavy = drive(
                    &q,
                    &mut events,
                    &mut outcomes,
                    "the heavy job offered to r1",
                    |q, _| q.row_on_owner("xheavy").filter(|r| r.machine.is_some()),
                )
                .await;
                assert_eq!(
                    (heavy.machine.as_deref(), heavy.attempt),
                    (Some("r1"), Some(1))
                );
                let (attempt, result) = drive(
                    &q,
                    &mut events,
                    &mut outcomes,
                    "the heavy job's result",
                    |_, o| {
                        o.iter().find_map(|o| match o {
                            Outcome::Done {
                                id,
                                attempt,
                                result,
                                ..
                            } if id == "xheavy" => Some((*attempt, result.clone())),
                            _ => None,
                        })
                    },
                )
                .await;
                assert_eq!(
                    (attempt, &result["verdict"]),
                    (1, &json!("Pass")),
                    "{result}"
                );
                let light = q.row_on_owner("xlight").expect("the light job's row");
                assert_eq!(light.machine, None, "the light job left this machine");
                assert!(
                    light.waiting.as_deref().is_some_and(|w| !w.is_empty()),
                    "{light:?}"
                );
                let log = eitri::fs::read_to_string_async(dir.path().join("xheavy/log"))
                    .await
                    .unwrap_or_default();
                assert!(log.contains("heavy"), "{log}");
            })
        })
        .unwrap()
    }
}

mod drill {
    use super::*;
    use ratatoskr::runners::queue::{ROWS, Suite};

    /// [`drive`], with a lost link handed to the queue as the hub's own loop does.
    async fn drive_through_losses<T>(
        q: &Queue,
        events: &mut UnboundedReceiver<LinkEvent>,
        outcomes: &mut Vec<Outcome>,
        what: &str,
        mut check: impl FnMut(&[Outcome]) -> Option<T>,
    ) -> T {
        skuld::wait_until_async(what, WAIT, || {
            while let Ok(ev) = events.try_recv() {
                outcomes.extend(q.on_link(ev, now()));
            }
            outcomes.extend(q.tick(now()).outcomes);
            std::future::ready(check(outcomes))
        })
        .await
    }

    /// [C] A job of 240 rows (plist lines; a row runs when the selector the hub puts in its command picks it) runs on
    /// r1, a runner with no grace. It parks after row 150; once the hub's copy of its log shows that row, the link is
    /// cut. The hub takes rows 1–150 from its copy and requeues the job, and attempt 2 runs only rows 151–240, on r2.
    /// When r1 is back its late attempt 1 is stopped, so no row runs to its end twice. The result counts all 240 rows
    /// and says how they split.
    #[test]
    #[ignore = "fleet"]
    fn a_dropped_link_at_row_150_of_240_reruns_only_the_rest() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let (prefix, hub) = ("fldrill", "hubdrill");
                let (root1, root2) = (root(b, "r1", "fl-drill"), root(b, "r2", "fl-drill"));
                let img = image(b, "r1");
                assert_eq!(image(b, "r2"), img, "both runners hold the same base image");
                let dir = tempfile::tempdir().unwrap();
                let (q, mut events) = Queue::for_test(
                    b,
                    QueueCfg {
                        hub_id: hub.into(),
                        exec_root: dir.path().to_path_buf(),
                        local: LocalRunner::new(b, Admission::Fixed(1), dir.path()),
                        store: dir.path().join("runtime.db"),
                        disks: urdr::disk::Disks::default(),
                    },
                );
                q.adopt_on_owner("xbusy", Priority::P1, now());
                // restored, as the hub's queue is: the owner takes the end of its file work (the rows of attempt 1) only then
                q.restore_owned(Default::default(), ["xbusy".to_string()].into())
                    .await
                    .unwrap();
                let runner = |name: &str, grace_s: u64| RemoteRunner {
                    os: Default::default(),
                    name: name.into(),
                    trust: forseti::RunnerTrust::Mine,
                    arch: std::env::consts::ARCH.into(),
                    accept: forseti::Accept::All,
                    grace_s,
                    image: Some(img.clone()),
                    role: forseti::MachineRole::Dedicated,
                    enabled: Default::default(),
                };
                let (channels, mut child1) = serve(b, "r1", &root1, prefix, hub);
                q.add_runner_on_owner(
                    runner("r1", 0),
                    Session::start(
                        "r1",
                        Default::default(),
                        channels,
                        q.route(),
                        q.link_events(),
                    ),
                );
                // the selector's items follow the script as its arguments: `t1 t2 …`; each row is a TAP line
                let script = "for n in \"$@\"; do echo \"ok 1 - $n\"; \
             if [ $n = t150 ]; then mkfifo /tmp/gate; read x < /tmp/gate; fi; done";
                let mut s = spec(script);
                s.command.extend(["sh".into(), ROWS.into()]);
                s.weight = Weight::Heavy;
                q.submit_on_owner(
                    Submit {
                        id: "xdrill".into(),
                        session: Some("s1".into()),
                        own: Priority::P3,
                        spec: s,
                        place: Placement {
                            heavy: true,
                            send: SendMode::Heavy,
                            image: Some(img.clone()),
                            suite: Some(Suite {
                                parser: "tap".into(),
                                dialect: Some("args:{name}".into()),
                                listed: (1..=240).map(|i| format!("t{i}")).collect(),
                                classes: Default::default(),
                            }),
                            ..Placement::default()
                        },
                        pending: serde_json::Value::Null,
                        inputs: None,
                    },
                    now(),
                );
                let mut outcomes = vec![];
                let log = dir.path().join("xdrill/log");
                drive(
                    &q,
                    &mut events,
                    &mut outcomes,
                    "row 150 in the hub's copy of the log",
                    |_, _| {
                        eitri::fs::read_to_string(b, &log)
                            .ok()
                            .filter(|l| l.contains("ok 1 - t150"))
                            .map(|_| ())
                    },
                )
                .await;
                let (channels, _child2) = serve(b, "r2", &root2, prefix, hub);
                q.add_runner_on_owner(
                    runner("r2", 600),
                    Session::start(
                        "r2",
                        Default::default(),
                        channels,
                        q.route(),
                        q.link_events(),
                    ),
                );
                // the cut: r1's link is lost, and with no grace attempt 1 ends at once
                annall::done(child1.kill().await, "fleet_runners");
                let (attempt, result) = drive_through_losses(
                    &q,
                    &mut events,
                    &mut outcomes,
                    "attempt 2's result",
                    |o| {
                        o.iter().find_map(|o| match o {
                            Outcome::Done {
                                id,
                                attempt,
                                result,
                                ..
                            } if id == "xdrill" => Some((*attempt, result.clone())),
                            _ => None,
                        })
                    },
                )
                .await;
                assert_eq!(
                    (attempt, &result["verdict"]),
                    (2, &json!("Pass")),
                    "{result}"
                );
                assert_eq!(
                    result["counts"],
                    json!({"ran": 240, "passed": 240, "failed": 0, "skipped": 0, "crashed": 0})
                );
                assert_eq!(
                    result["split"],
                    "rows 1–150 on r1 (attempt 1), 151–240 on r2 (attempt 2)"
                );
                let rows = |text: &str| -> Vec<String> {
                    text.lines()
                        .filter(|l| l.starts_with("ok 1 - t"))
                        .map(String::from)
                        .collect()
                };
                let first = rows(
                    &eitri::fs::read_to_string_async(dir.path().join("xdrill/log.1"))
                        .await
                        .unwrap(),
                );
                let second = rows(&eitri::fs::read_to_string_async(&log).await.unwrap());
                assert_eq!(first.len(), 150, "{first:?}");
                assert_eq!(
                    second.len(),
                    90,
                    "attempt 2 reran only the rest: {second:?}"
                );
                assert!(second[0].ends_with(" - t151") && second[89].ends_with(" - t240"));
                // r1 is back: its attempt 1, late, is stopped where it parked
                let (channels, _child1) = serve(b, "r1", &root1, prefix, hub);
                assert!(q.set_session_on_owner(
                    "r1",
                    Session::start(
                        "r1",
                        Default::default(),
                        channels,
                        q.route(),
                        q.link_events()
                    )
                ));
                let late = drive_through_losses(
                    &q,
                    &mut events,
                    &mut outcomes,
                    "attempt 1's late result",
                    |o| {
                        o.iter().find_map(|o| match o {
                            Outcome::Late {
                                id,
                                attempt: 1,
                                result,
                            } if id == "xdrill" => Some(result.clone()),
                            _ => None,
                        })
                    },
                )
                .await;
                assert_eq!(late["verdict"], "Cancelled", "{late}");
                let late_rows = late["rows"].as_array().map_or(0, Vec::len);
                assert!(late_rows <= 150, "attempt 1 ran on past row 150: {late}");
            })
        })
        .unwrap()
    }
}

mod link {
    use super::*;

    /// [C] A job writes a log of several chunks; the channel is cut mid-log; a new link reattaches at the hub's offset;
    /// after the job ends, the hub's copy equals the runner's file byte for byte (no chunk lost or doubled).
    #[test]
    #[ignore = "fleet"]
    fn the_hubs_log_equals_the_runners_byte_for_byte_after_a_cut() {
        saman::entry(|b| saman::block_on_current(async move {
            let (r1, prefix, hub) = ("r1", "flcut", "hubcut");
            let root = root(b, r1,"fl-cut");
            let img = image(b, r1);
            let dir = tempfile::tempdir().unwrap();
            let r = JobRef {
                job: "j1".into(),
                attempt: 1,
                nonce: Nonce([7; 16]),
            };
            let path = dir.path().join("log");
            let route = Arc::new(OneLog {
                r: r.clone(),
                path: path.clone(),
            });
            let mut a = Link::open(b, r1, &root, prefix, hub, route.clone());
            assert_eq!(a.hello(hub).await, []);
            // 3 MiB and more of log, then a line, then it parks until released
            let script = "head -c 3500000 /dev/zero | tr '\\0' x; echo; echo started; mkfifo /tmp/gate; \
                      read x < /tmp/gate; echo released";
            a.send(Frame::Job {
                r: r.clone(),
                spec: Box::new(spec(script)),
                priority: Priority::P3,
                input_key: String::new(),
                head: None,
                expected: None,
                est: Default::default(),
            });
            let admitted = a
                .frame("admit or refuse", |f| match f {
                    Frame::Admit { r: x, .. } if *x == r => Some(Ok(())),
                    Frame::Refuse { r: x, why, .. } if *x == r => Some(Err(why.clone())),
                    _ => None,
                })
                .await;
            assert_eq!(admitted, Ok(()));
            a.send(Frame::Start {
                r: r.clone(),
                image: Some(img),
                env: vec![],
                net_hosts: vec![],
                net: vec![],
                pins: vec![],
                parser: "exit".into(),
            });
            a.frame("started", |f| {
                matches!(f, Frame::Started { r: x, .. } if *x == r).then_some(())
            })
            .await;
            // the cut: after the first chunk reached the hub's copy
            a.next("a first log chunk", |e| match e {
                LinkEvent::Logged { upto, .. } if *upto > 0 => Some(()),
                _ => None,
            })
            .await;
            a.cut().await;
            let held = eitri::fs::metadata_async(&path).await.map_or(0, |m| m.len());
            let mut again = Link::open(b, r1, &root, prefix, hub, route);
            let listed = again.hello(hub).await;
            assert_eq!(listed.len(), 1, "{listed:?}");
            assert_eq!((&listed[0].r, listed[0].state), (&r, AttemptState::Running));
            again.send(Frame::Attach {
                r: r.clone(),
                log_offset: held,
            });
            // the job parks after `started`: release it once the hub's copy shows it
            again.next("the log to show `started`", |e| match e {
                LinkEvent::Logged { .. } => eitri::fs::read(b, &path)
                    .ok()
                    .filter(|l| l.ends_with(b"started\n"))
                    .map(|_| ()),
                _ => None,
            })
            .await;
            sh(
                b,
                r1,
                &format!("podman exec {prefix}-j1_1 sh -c 'echo go > /tmp/gate'"),
            );
            let result = again
                .frame("finished", |f| match f {
                    Frame::Finished { r: x, result } if *x == r => Some(result.clone()),
                    _ => None,
                })
                .await;
            assert_eq!(result["verdict"], "Pass", "{result}");
            let theirs = sh_bytes(b, r1, &format!("cat {root}/jobs/j1.1/log"));
            let ours = eitri::fs::read_async(&path).await.unwrap();
            assert!(theirs.len() > 3_500_000, "{}", theirs.len());
            assert!(
                ours == theirs,
                "the hub's copy ({} bytes) differs from the runner's ({} bytes)",
                ours.len(),
                theirs.len()
            );
            again.send(Frame::Done { r });
            again.send(Frame::Bye { why: "test".into() });
            again
                .next("bye", |e| matches!(e, LinkEvent::Bye { .. }).then_some(()))
                .await;
        }))
        .unwrap()
    }
}

mod watchdog {
    use super::*;
    use std::io::{Read, Write};

    /// `POST /__mock/NAME` with BODY to the fleet's mock cloud (`fleet.sh up --cloud`).
    fn knob(b: &saman::Blocking, name: &str, body: &str) {
        let base = stig::var("DRGNX_TEST_CLOUD_ENDPOINT_AWS")
            .expect("a fleet up with --cloud: fleet.sh test passes the mock's endpoint");
        let addr = base.trim_start_matches("http://").trim_end_matches('/');
        let mut s = eitri::socket::connect_tcp(b, addr).unwrap();
        let req = format!(
            "POST /__mock/{name} HTTP/1.1\r\nHost: mock\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        s.write_all(req.as_bytes()).unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        assert!(out.starts_with("HTTP/1.1 200"), "{name}: {out}");
    }

    /// [C] r1 plays a spot machine (`fleet.sh up --runners 1 --cloud MOCK`): its watchdog reads the mock's IMDSv2 for a
    /// seeded instance, and `serve` runs with `--watchdog`. A job parks there; the mock posts a spot notice. The watchdog
    /// sees it and tells `serve`, which sends `preempting`: the hub requeues the attempt at once (the job still runs on
    /// r1, so this is no job end and no 600 s grace), with no strike and no verdict, and offers r1 nothing more. The
    /// watchdog's clock is a file, so none of its own limits comes due.
    #[test]
    #[ignore = "fleet"]
    fn a_spot_notice_requeues_at_once_with_no_strike() {
        saman::entry(|b| saman::block_on_current(async move {
            let (r1, prefix, hub) = ("r1", "flspot", "hubspot");
            let root = root(b, r1,"fl-spot");
            let img = image(b, r1);
            let endpoint = stig::var("DRGNX_TEST_CLOUD_ENDPOINT_AWS")
                .expect("a fleet up with --cloud: fleet.sh test passes the mock's endpoint");
            let id = format!("i-spot{}", std::process::id());
            knob(b, "seed", &format!(r#"{{"provider": "aws", "id": "{id}"}}"#));
            let wd = format!("{root}/watchdog");
            sh(
                b,
                r1,
                &format!(
                    "mkdir -p {wd} && printf 1000 > {wd}/clock && systemd-run --user --collect --unit={prefix}-watchdog \
                 {root}/bin/test/sleipnir watchdog --provider aws --idle 900 --lifetime 28800 --unattended 7200 \
                 --root {root} --dir {wd} --clock-file {wd}/clock --poweroff-cmd /bin/true \
                 --metadata-url {endpoint}__metadata/{id}"
                ),
            );
            let dir = tempfile::tempdir().unwrap();
            let (q, mut events) = Queue::for_test(b, QueueCfg {
                hub_id: hub.into(),
                exec_root: dir.path().to_path_buf(),
                local: LocalRunner::new(b, Admission::Fixed(1), dir.path()),
                store: dir.path().join("runtime.db"),
                disks: urdr::disk::Disks::default(),
            });
            // this machine's one slot is taken, so the requeued job has nowhere to go
            q.adopt_on_owner("xbusy", Priority::P1, now());
            let (channels, _child) =
                serve_with(b, r1, &root, prefix, hub, &format!("--watchdog {wd}"));
            let session = Session::start(r1, Default::default(), channels, q.route(), q.link_events());
            q.add_runner_on_owner(
                RemoteRunner {
                    os: Default::default(),
                    name: r1.into(),
                    trust: forseti::RunnerTrust::Mine,
                    arch: std::env::consts::ARCH.into(),
                    accept: forseti::Accept::All,
                    grace_s: 600,
                    image: Some(img.clone()),
                    role: forseti::MachineRole::Dedicated,
                    enabled: Default::default(),
                },
                session,
            );
            let mut job = heavy_job("xspot", Some(&img));
            job.spec.command = vec![
                "sh".into(),
                "-c".into(),
                "echo started; mkfifo /tmp/gate; read x < /tmp/gate".into(),
            ];
            q.submit_on_owner(job, now());
            let mut outcomes = vec![];
            let log = dir.path().join("xspot/log");
            drive(
                &q,
                &mut events,
                &mut outcomes,
                "the job running on r1",
                |q, _| {
                    let on_r1 = q.row_on_owner("xspot")?.machine.as_deref() == Some("r1");
                    let started = eitri::fs::read(b, &log).is_ok_and(|l| l.ends_with(b"started\n"));
                    (on_r1 && started).then_some(())
                },
            )
            .await;

            knob(b, "spot-notice", &format!(r#"{{"id": "{id}", "in_s": 0}}"#));
            // the requeue's reason shows until the next tick says why the job waits now, so each event is looked at as
            // it is taken in, before any tick
            let row =
                skuld::wait_until_async("the attempt requeued for the preemption", WAIT, || {
                    let mut got = None;
                    while got.is_none()
                        && let Ok(ev) = events.try_recv()
                    {
                        if let LinkEvent::Lost { why, .. } = &ev {
                            panic!("the link was lost waiting for the requeue: {why}");
                        }
                        outcomes.extend(q.on_link(ev, now()));
                        got = q.row_on_owner("xspot").filter(|r| {
                            r.waiting
                                .as_deref()
                                .is_some_and(|w| w.contains("back in the queue"))
                        });
                    }
                    if got.is_none() {
                        outcomes.extend(q.tick(now()).outcomes);
                    }
                    std::future::ready(got)
                })
                .await;
            assert_eq!(
                row.waiting.as_deref(),
                Some("back in the queue: preempted"),
                "{row:?}"
            );
            assert_eq!(row.machine, None, "{row:?}");
            let runner = q.runner_on_owner("r1").expect("r1");
            assert_eq!(
                (
                    runner.state.text().as_str(),
                    runner.strikes,
                    runner.last.as_deref()
                ),
                ("preempting", 0, None),
                "a preemption is no strike: {runner:?}"
            );
            assert!(
                !outcomes
                    .iter()
                    .any(|o| matches!(o, Outcome::Done { id, .. } if id == "xspot")),
                "a preemption is no verdict: {outcomes:?}"
            );
            // the job itself still ran: the requeue came from the notice, not from its end
            let running = sh(
                b,
                r1,
                &format!("podman ps --filter label=drgnx.runner={hub} --format '{{{{.Names}}}}'"),
            );
            assert!(!running.is_empty(), "the job's container ended");
            let seen = sh(b, r1,&format!("cat {wd}/preempting"));
            assert!(!seen.is_empty(), "the watchdog's notice");
            sh(
                b,
                r1,
                &format!(
                    "systemctl --user stop {prefix}-watchdog; podman rm -f $(podman ps -q --filter label=drgnx.runner={hub}) \
                 >/dev/null 2>&1; true"
                ),
            );
        }))
        .unwrap()
    }
}

mod cache_stats {
    use super::*;

    /// [C] (D7) A stage whose cache names a `stats` command: the real `serve` runs it in the job's container after the job,
    /// and the result of the `finished` frame carries the hits and misses it printed. The stage's own exit stands.
    #[test]
    #[ignore = "fleet"]
    fn a_cached_stage_reports_its_hits_on_the_hub() {
        saman::entry(|b| saman::block_on_current(async move {
            let (r1, prefix, hub) = ("r1", "flcache", "hubcache");
            let root = root(b, r1,"fl-cache");
            let img = image(b, r1);
            let dir = tempfile::tempdir().unwrap();
            let r = JobRef {
                job: "j1".into(),
                attempt: 1,
                nonce: Nonce([6; 16]),
            };
            let route = Arc::new(OneLog {
                r: r.clone(),
                path: dir.path().join("log"),
            });
            let mut a = Link::open(b, r1, &root, prefix, hub, route);
            assert_eq!(a.hello(hub).await, []);
            let mut s = spec("echo built");
            s.derived.caches = vec![forseti::CacheSpec {
                name: "objects".into(),
                inside: "/objects".into(),
                kind: Some("compiler".into()),
                sharing: forseti::Sharing::Shared,
                budget_gib: None,
                env: vec![],
                readonly_env: vec![],
                size_env: None,
                stats: Some(forseti::StatsSpec {
                    command: vec![
                        "sh".into(),
                        "-c".into(),
                        r#"echo '{"stats":{"cache_hits":{"counts":{"Rust":812}},"cache_misses":{"counts":{"Rust":40}}}}'"#
                            .into(),
                    ],
                    reader: "cache-json".into(),
                }),
            }];
            a.send(Frame::Job {
                r: r.clone(),
                spec: Box::new(s),
                priority: Priority::P3,
                input_key: String::new(),
                head: None,
                expected: None,
                est: Default::default(),
            });
            a.frame("admit", |f| {
                matches!(f, Frame::Admit { r: x, .. } if *x == r).then_some(())
            })
            .await;
            a.send(Frame::Start {
                r: r.clone(),
                image: Some(img),
                env: vec![],
                net_hosts: vec![],
                net: vec![],
                pins: vec![],
                parser: "exit".into(),
            });
            let result = a
                .frame("finished", |f| match f {
                    Frame::Finished { r: x, result } if *x == r => Some(result.clone()),
                    _ => None,
                })
                .await;
            assert_eq!(result["verdict"], "Pass", "{result}");
            assert_eq!(
                result["cache"],
                json!({"hits": 812, "misses": 40}),
                "{result}"
            );
            a.send(Frame::Done { r });
            a.send(Frame::Bye { why: "test".into() });
            a.next("bye", |e| matches!(e, LinkEvent::Bye { .. }).then_some(()))
                .await;
        }))
        .unwrap()
    }
}

mod progress {
    use super::*;

    /// [C] A stage whose spec names the `nextest` reader prints nextest's status lines (two passes, a slow test), and parks:
    /// the real `serve` sends `tests` frames with the counts and the slow test, and a last frame before it ends.
    #[test]
    #[ignore = "fleet"]
    fn a_nextest_stage_shows_progress_on_the_hub() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let (r1, prefix, hub) = ("r1", "flprog", "hubprog");
                let root = root(b, r1, "fl-prog");
                let img = image(b, r1);
                let dir = tempfile::tempdir().unwrap();
                let r = JobRef {
                    job: "j1".into(),
                    attempt: 1,
                    nonce: Nonce([5; 16]),
                };
                let route = Arc::new(OneLog {
                    r: r.clone(),
                    path: dir.path().join("log"),
                });
                let mut a = Link::open(b, r1, &root, prefix, hub, route);
                assert_eq!(a.hello(hub).await, []);
                let script = "echo '    Starting 4 tests across 1 binary'; \
                echo '        PASS [   0.006s] (1/4) b t::one'; \
                echo '        PASS [   0.007s] (2/4) b t::two'; \
                echo '        SLOW [> 60.000s] (─────────) b t::three'; \
                mkfifo /tmp/gate; read x < /tmp/gate; \
                echo '        PASS [  61.002s] (3/4) b t::three'; \
                echo '        PASS [   0.119s] (4/4) b t::four'";
                let mut s = spec(script);
                s.derived.progress = Some("nextest".into());
                a.send(Frame::Job {
                    r: r.clone(),
                    spec: Box::new(s),
                    priority: Priority::P3,
                    input_key: String::new(),
                    head: None,
                    expected: None,
                    est: Default::default(),
                });
                a.frame("admit", |f| {
                    matches!(f, Frame::Admit { r: x, .. } if *x == r).then_some(())
                })
                .await;
                a.send(Frame::Start {
                    r: r.clone(),
                    image: Some(img),
                    env: vec![],
                    net_hosts: vec![],
                    net: vec![],
                    pins: vec![],
                    parser: "exit".into(),
                });
                let seen = a
                    .frame("the slow test in a tests frame", |f| match f {
                        Frame::Tests { r: x, progress }
                            if *x == r && progress.running.iter().any(|t| t.slow) =>
                        {
                            Some(progress.clone())
                        }
                        _ => None,
                    })
                    .await;
                assert_eq!((seen.ran, seen.total), (2, Some(4)), "{seen:?}");
                assert!(seen.running[0].name.contains("three"), "{seen:?}");
                sh(
                    b,
                    r1,
                    &format!("podman exec {prefix}-j1_1 sh -c 'echo go > /tmp/gate'"),
                );
                let last = a
                    .frame("the last tests frame", |f| match f {
                        Frame::Tests { r: x, progress } if *x == r && progress.ran == 4 => {
                            Some(progress.clone())
                        }
                        _ => None,
                    })
                    .await;
                assert!(last.running.is_empty(), "{last:?}");
                a.send(Frame::Done { r });
                a.send(Frame::Bye { why: "test".into() });
                a.next("bye", |e| matches!(e, LinkEvent::Bye { .. }).then_some(()))
                    .await;
            })
        })
        .unwrap()
    }
}
