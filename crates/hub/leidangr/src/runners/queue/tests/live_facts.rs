//! The live facts of a running job on a runner (jobs panel, D4 and D5): how far its tests are, and when it last showed
//! life. What the queue's owner keeps of each, and how it reaches the connections that follow.
//!
//! test-pattern: [D] pure: a queue fed by hand (`test_queue`), frames as a runner would send them, the state read back.

use super::*;
use crate::exec::feed::Delivery;
use runstav::methods::runners::{TestProgress as WireProgress, TestsEvent};
use sleipnir::proto::{AttemptInfo, AttemptState, RunningTest, TestProgress};

/// Job `x1` placed on `r1`, admitted and started at 101: the attempt's ref.
fn running_on_r1(q: &Arc<Queue>) -> JobRef {
    add(q, "r1", 600);
    hello(q, "r1", true, 100);
    ready(q, "r1", 8000, &[], &[], 100);
    let mut b = job("x1", Priority::P3, 64);
    b.place.machine = Machine::Runner("r1".into());
    q.submit_on_owner(b, 100);
    q.tick(100);
    let r = current(q, "x1");
    admitted(q, "r1", &r, 256, 101);
    started(q, "r1", &r, 101);
    r
}

fn progress(ran: u32, total: u32) -> TestProgress {
    TestProgress {
        ran,
        total: Some(total),
        failed: 0,
        skipped: 0,
        running: vec![],
    }
}

fn tests_frame(q: &Queue, r: &JobRef, p: TestProgress, now: u64) {
    frame(
        q,
        "r1",
        Frame::Tests {
            r: r.clone(),
            progress: p,
        },
        now,
    );
}

/// Job `x1`'s tests as the owner holds them.
fn tests_of(q: &Queue) -> Option<WireProgress> {
    q.core(|st| st.live.tests("x1").map(super::super::live::progress_wire))
}

/// Job `x1`'s quiet mark at NOW, with MINUTES as the setting.
fn quiet_at(q: &Queue, now: u64, minutes: u64) -> Option<u64> {
    q.core(move |st| st.live.quiet_at("x1", now, minutes))
}

fn follow(q: &Queue, conn: u64) -> Arc<Mutex<Vec<TestsEvent>>> {
    let got: Arc<Mutex<Vec<TestsEvent>>> = Arc::default();
    let sink = {
        let got = got.clone();
        Box::new(move |e: &TestsEvent| {
            saman::lock(&got).push(e.clone());
            Delivery::Sent
        })
    };
    q.tests_feed().subscribe(conn, &[], sink);
    got
}

// [D] pure (D4): a `tests` frame of the current attempt sets the job's progress; a frame of an attempt that is not the
// hub's current one (another nonce) sets nothing; the job's end removes it
#[test]
fn test_progress_is_kept_until_the_job_ends() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let r = running_on_r1(&q);
            assert_eq!(tests_of(&q), None, "no frame yet");
            let mut p = progress(3, 10);
            p.running = vec![RunningTest {
                name: "b t".into(),
                since_ms: 5,
                slow: true,
                retry: Some(2),
            }];
            tests_frame(&q, &r, p, 120);
            let got = tests_of(&q).expect("the frame's progress");
            assert_eq!((got.ran, got.total), (3, Some(10)));
            assert_eq!(got.running.len(), 1);
            assert!(got.running[0].slow);
            // another attempt's frame is ignored
            let other = JobRef {
                nonce: Nonce([9; 16]),
                ..r.clone()
            };
            tests_frame(&q, &other, progress(9, 10), 121);
            assert_eq!(tests_of(&q).map(|p| p.ran), Some(3));
            // the end removes it
            frame(
                &q,
                "r1",
                Frame::Finished {
                    r,
                    result: json!({ "verdict": "Pass" }),
                },
                130,
            );
            assert_eq!(tests_of(&q), None);
            let row = q.live_row("x1", 131).await.unwrap();
            assert_eq!(row.tests, None);
        })
    })
    .unwrap();
}

// [D] pure (D4): two frames of a job are two `jobs/tests` events for a subscriber, in order, each once
#[test]
fn a_tests_subscriber_gets_each_change_once() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let r = running_on_r1(&q);
            let got = follow(&q, 5);
            tests_frame(&q, &r, progress(1, 10), 110);
            tests_frame(&q, &r, progress(2, 10), 111);
            let events = saman::lock(&got).clone();
            let seen: Vec<(String, u32)> = events
                .iter()
                .map(|e| (e.job.clone(), e.progress.ran))
                .collect();
            assert_eq!(
                seen,
                [("x1".to_string(), 1), ("x1".to_string(), 2)],
                "{events:?}"
            );
            // a frame of another attempt tells no one
            let other = JobRef {
                nonce: Nonce([9; 16]),
                ..r
            };
            tests_frame(&q, &other, progress(7, 10), 112);
            assert_eq!(saman::lock(&got).len(), 2);
        })
    })
    .unwrap();
}

// [D] pure (D5): a job whose log grows every 5 minutes for 30 minutes is never quiet; once the growth stops it is quiet
// from the last growth, 10 minutes later
#[test]
fn a_job_with_log_growth_is_never_quiet() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let r = running_on_r1(&q);
            let mut upto = 0;
            for t in (400..=1900).step_by(300) {
                upto += 100;
                q.on_link(
                    LinkEvent::Logged {
                        runner: "r1".into(),
                        r: r.clone(),
                        upto,
                    },
                    t,
                );
                assert_eq!(quiet_at(&q, t + 599, 10), None, "after the growth at {t}");
            }
            assert_eq!(quiet_at(&q, 1900 + 600, 10), Some(1900));
        })
    })
    .unwrap();
}

// [D] pure (D5, Review focus 4): a runner whose clock is 10 minutes ahead sends `active`; the fact is the hub's
// receipt time, so the job is not quiet until 10 minutes after that time, whatever the skew says
#[test]
fn quiet_uses_the_hub_clock_for_runner_facts() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let r = running_on_r1(&q);
            q.on_link(
                LinkEvent::Clock {
                    runner: "r1".into(),
                    skew: health::Skew {
                        ms: 600_000,
                        within_ms: 10,
                    },
                    slow: None,
                    watch: None,
                },
                200,
            );
            // without a fact the job is quiet 10 minutes after its start (101)
            assert_eq!(quiet_at(&q, 701, 10), Some(101));
            frame(&q, "r1", Frame::Active { r, cpu: true }, 1000);
            // 5 minutes after the fact: not quiet (the start's 10 minutes are long past, so only the fact holds it)
            assert_eq!(quiet_at(&q, 1300, 10), None);
            // 10 minutes after the hub's receipt: quiet since that time, not since the runner's 1600
            assert_eq!(quiet_at(&q, 1600, 10), Some(1000));
            // an `active` that says no CPU is no fact
            let r2 = current(&q, "x1");
            frame(&q, "r1", Frame::Active { r: r2, cpu: false }, 1500);
            assert_eq!(quiet_at(&q, 1600, 10), Some(1000));
        })
    })
    .unwrap();
}

// [D] pure (D5, spec: the mark is computed, a restart repairs nothing): a job quiet for 30 minutes whose runner is lost
// and reattaches at R is not quiet until R + 10 minutes, and then quiet since R. (The live facts are the owner's
// memory alone, so a link lost and found again starts them the way a restarted hub's reattach does.)
#[test]
fn quiet_needs_no_repair_after_a_restart() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let r = running_on_r1(&q);
            assert_eq!(quiet_at(&q, 1901, 10), Some(101), "quiet for 30 minutes");
            lost(&q, "r1", 2000);
            let again = Frame::HelloOk {
                version: PROTO_VERSION,
                bundle: String::new(),
                hub_id: "h".into(),
                runner_id: String::new(),
                boot_id: String::new(),
                linger: true,
                attempts: vec![AttemptInfo {
                    r,
                    state: AttemptState::Running,
                    log_offset: 0,
                    frozen: None,
                }],
                missing: vec![],
                ceiling_mib: 0,
            };
            assert!(q.set_session_on_owner(
                "r1",
                Session::start("r1", Default::default(), idle(), q.route(), q.link_events())
            ));
            frame(&q, "r1", again, 2100);
            assert_eq!(quiet_at(&q, 2100 + 599, 10), None);
            assert_eq!(quiet_at(&q, 2100 + 600, 10), Some(2100));
        })
    })
    .unwrap();
}

// [D] pure (D5): a job here whose guard reads CPU every minute is never quiet; with no reading for 10 minutes it is
// quiet since the last one
#[test]
fn a_busy_local_job_is_not_quiet() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            q.submit_on_owner(here_job("x1", Priority::P3, 64), 100);
            assert_eq!(q.tick(100).starts, vec!["x1".to_string()]);
            for t in (160..=1900).step_by(60) {
                q.cpu_seen("x1", t).await.unwrap();
                assert_eq!(quiet_at(&q, t + 59, 10), None, "after the reading at {t}");
            }
            assert_eq!(quiet_at(&q, 1900 + 600, 10), Some(1900));
        })
    })
    .unwrap();
}

// [D] pure (D5): the same for a job on a runner: `active` frames keep it from being quiet, and a frame of another
// attempt does not
#[test]
fn a_busy_runner_job_is_not_quiet() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let r = running_on_r1(&q);
            // few frames, each less than the quiet minutes apart: the mailbox has a permit for each message, and the Out
            // that carries them back is not read here
            let last = 1660;
            for t in (160..=last).step_by(300) {
                frame(
                    &q,
                    "r1",
                    Frame::Active {
                        r: r.clone(),
                        cpu: true,
                    },
                    t,
                );
                assert_eq!(quiet_at(&q, t + 299, 10), None, "after the frame at {t}");
            }
            let other = JobRef {
                nonce: Nonce([9; 16]),
                ..r
            };
            frame(
                &q,
                "r1",
                Frame::Active {
                    r: other,
                    cpu: true,
                },
                2400,
            );
            assert_eq!(quiet_at(&q, last + 600, 10), Some(last));
        })
    })
    .unwrap();
}

// [D] pure (D5): the setting is read at each look, so a change applies at once; a running job's row and `jobs/why` ask
// the same reader
#[test]
fn the_quiet_minutes_setting_applies_at_once() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            running_on_r1(&q);
            let minutes = Arc::new(std::sync::atomic::AtomicU64::new(10));
            let read = {
                let minutes = minutes.clone();
                Arc::new(move || minutes.load(std::sync::atomic::Ordering::SeqCst))
            };
            q.read_quiet_minutes(read);
            // 15 minutes after the start
            let now = 101 + 900;
            assert_eq!(q.live_row("x1", now).await.unwrap().quiet_since, Some(101));
            minutes.store(20, std::sync::atomic::Ordering::SeqCst);
            assert_eq!(q.live_row("x1", now).await.unwrap().quiet_since, None);
            minutes.store(1, std::sync::atomic::Ordering::SeqCst);
            assert_eq!(
                q.live_row("x1", 101 + 60).await.unwrap().quiet_since,
                Some(101)
            );
        })
    })
    .unwrap();
}
