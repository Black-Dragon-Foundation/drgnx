//! A runner's link health (jobs panel, D6) and the pushed log of a runner's job (D3): what the queue keeps of each
//! runner's last frame and clock reading, and how a `log` frame reaches the feed.
//!
//! test-pattern: [D] pure: a queue fed by hand (`test_queue`), frames as a runner would send them.

use super::*;
use crate::exec::feed::{Delivery, FeedEvent};
use runstav::methods::exec::ExecStatus;
use runstav::methods::runners::LinkHealth;

/// What runner NAME's link is now.
fn link_of(q: &Queue, name: &str) -> Option<LinkHealth> {
    let name = name.to_string();
    q.core(move |st| st.link_health(&name))
}

// [D] pure: after a clock reading (a `pong`) and a frame at hub time 250, the link says the round trip (twice the
// reading's `within`), the skew and when the runner was last heard
#[test]
fn runners_list_shows_ping_skew_and_last_heard() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            q.on_link(
                LinkEvent::Clock {
                    runner: "r1".into(),
                    skew: health::Skew {
                        ms: -350,
                        within_ms: 12,
                    },
                    slow: None,
                    watch: None,
                },
                100,
            );
            hello(&q, "r1", true, 200);
            ready(&q, "r1", 9000, &[], &[], 250);
            assert_eq!(
                link_of(&q, "r1"),
                Some(LinkHealth {
                    ping_ms: 24,
                    skew_ms: -350,
                    skew_within_ms: 12,
                    heard_at: 250,
                    // a state has no read time: the hub's arrival time stands for it
                    ready_at_ms: Some(250_000),
                    slow: None,
                    watch: None,
                })
            );
            // a log position is a frame of the runner too: it was heard
            q.on_link(
                LinkEvent::Logged {
                    runner: "r1".into(),
                    r: JobRef {
                        job: "x".into(),
                        attempt: 1,
                        nonce: Nonce([1; 16]),
                    },
                    upto: 3,
                },
                300,
            );
            assert_eq!(link_of(&q, "r1").map(|l| l.heard_at), Some(300));
        })
    })
    .unwrap();
}

// [D] pure (serve frame loop design: a `ready` may be one read old): the time the runner read its machine for its last
// `ready` reaches the link's health on the hub's clock (the runner's time less its skew)
#[test]
fn a_ready_carries_its_sample_time_to_the_list() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            q.on_link(
                LinkEvent::Clock {
                    runner: "r1".into(),
                    skew: health::Skew {
                        ms: -350,
                        within_ms: 12,
                    },
                    slow: None,
                    watch: None,
                },
                100,
            );
            hello(&q, "r1", true, 200);
            settle_room(&q, "r1", 9000, 250);
            assert_eq!(
                link_of(&q, "r1").and_then(|l| l.ready_at_ms),
                Some(250_000),
                "a state has no read time: the hub's arrival time stands for it"
            );
        })
    })
    .unwrap();
}

// [D] virtual clock (the desktop, December 2026: a new `serve` waits for the old one, or reads its disk register for
// minutes): the steps that a starting `serve` says keep its link past the bound of a silent one, the hub names the last one
// when it stops waiting for the `hello-ok`, and the `hello-ok` that comes after them all settles the same link
#[cfg(feature = "test-hooks")]
#[test]
fn the_steps_of_a_start_keep_the_link_and_are_named() {
    saman::entry(|b| {
        crate::clock::on_virtual(async {
            let dir = tempfile::tempdir().unwrap();
            let (q, links) = test_queue(b, dir.path(), None, true);
            let (_heard, mut answer) = add_heard(&q, "r1");
            let _pump = q.feed_links(links, 100);
            let log = annall::daily::capture_all();
            let settled = crate::clock::spawn("test:settle", {
                let q = q.clone();
                async move { q.settled("r1", HELLO_SETTLE).await }
            });
            let step = |s: &str| Frame::Starting { step: s.into() };
            for s in ["waits for the old serve (process 7, ending)", "the images"] {
                crate::clock::advance(Duration::from_secs(25)).await;
                say(&mut answer, &step(s)).await;
                crate::clock::barrier().await;
            }
            crate::clock::advance(Duration::from_secs(40)).await;
            settled.await.unwrap();
            let logged = String::from_utf8(saman::lock(&log).clone()).unwrap();
            assert!(
                logged.contains("no hello-ok within 30s") && logged.contains("process 7, ending"),
                "the hub does not name the step: {logged}"
            );
            assert!(
                q.core(|st| !st.runners["r1"].session.ended()),
                "90 s of a start that speaks lost the link"
            );
            assert_eq!(
                q.core(|st| st.runners["r1"].link.start_step().map(String::from)),
                Some("the images".into())
            );
            hello(&q, "r1", true, 190);
            ready(&q, "r1", 8000, &[], &[], 190);
            assert_eq!(
                q.core(|st| st.runners["r1"].link.start_step().map(String::from)),
                None,
                "the start is over"
            );
            assert_eq!(q.runner_on_owner("r1").unwrap().state.text(), "ready");
        })
    })
    .unwrap();
}

// the owner's output keeps the wait marks of the messages it follows until the job layer drops it (the row above hung for
// 300 s, December 2026): a barrier waits for the task that asked while nobody takes the output, and returns once the
// links' feed takes it
#[cfg(feature = "test-hooks")]
#[test]
fn a_barrier_returns_once_the_owners_output_is_taken() {
    saman::entry(|b| {
        crate::clock::on_virtual(async {
            let dir = tempfile::tempdir().unwrap();
            let (q, links) = test_queue(b, dir.path(), None, true);
            let asker = q.clone();
            let (answered, has_answer) = tokio::sync::oneshot::channel();
            let _asks = crate::clock::spawn("test:asks", async move {
                asker.setup_ask(|_, _, _| ()).await.unwrap();
                saman::delivered(answered.send(()), "the test waits for it");
                std::future::pending::<()>().await
            });
            has_answer.await.unwrap();
            // the ask is over and its task is parked: only the output that nobody takes holds it now
            skuld::wait_until_async("the ask waits for its output", 30, || async {
                let left = crate::clock::settle_real(Duration::ZERO, &[]).await;
                (left.waiting == ["test:asks"] && left.busy.is_empty()).then_some(())
            })
            .await;
            let _pump = q.feed_links(links, 100);
            let left = stund::real::timeout(Duration::from_secs(10), crate::clock::barrier()).await;
            assert_eq!(left, Ok(vec![]), "the output is not taken");
        })
    })
    .unwrap();
}

/// F written to a link as its runner writes it.
#[cfg(feature = "test-hooks")]
async fn say(to: &mut tokio::io::DuplexStream, f: &Frame) {
    let mut w = hofr::FrameWriter::new(Vec::new());
    w.write(f).unwrap();
    tokio::io::AsyncWriteExt::write_all(to, &w.into_inner())
        .await
        .unwrap();
}

// [D] pure (serve frame loop design, item 5): a runner whose `serve` has had a call in flight past `SLOW_CALL_S` names it
// in its pongs; the hub warns once per call (two such pongs, one WARN), the runner's link shows the call, and the link
// shows none once a pong names none
#[test]
fn a_slow_call_past_the_bound_is_one_warn_and_shown() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            // the WARN is the owner thread's: its lines are captured there
            let log = q.core(|_| annall::daily::capture());
            let clock = |age_ms: Option<u64>| LinkEvent::Clock {
                runner: "r1".into(),
                skew: health::Skew {
                    ms: 0,
                    within_ms: 5,
                },
                slow: age_ms.map(|age_ms| hofr::SlowCall {
                    label: "disk-report".into(),
                    attempt: None,
                    age_ms,
                    queued_ms: 0,
                    call: 7,
                }),
                watch: None,
            };
            hello(&q, "r1", true, 100);
            q.on_link(clock(Some(5_000)), 100);
            assert_eq!(
                link_of(&q, "r1").and_then(|l| l.slow),
                None,
                "a call of 5 s is not slow"
            );
            q.on_link(clock(Some(75_000)), 170);
            q.on_link(clock(Some(85_000)), 180);
            let text = String::from_utf8_lossy(&saman::lock(&log)).to_string();
            assert_eq!(text.matches("runs for").count(), 1, "{text}");
            assert!(
                text.contains("disk-report") && text.contains("r1"),
                "{text}"
            );
            assert_eq!(
                link_of(&q, "r1").and_then(|l| l.slow),
                Some(runstav::methods::runners::SlowCall {
                    label: "disk-report".into(),
                    attempt: None,
                    age_ms: 85_000,
                })
            );
            q.on_link(clock(None), 190);
            assert_eq!(link_of(&q, "r1").and_then(|l| l.slow), None);
        })
    })
    .unwrap();
}

// [D] pure (hub isolation, item 19): a runner whose `serve` has no file watches says why in its pongs; the hub warns
// once when it begins (two such pongs, one WARN), the link shows the reason, and shows none once a pong says none
#[test]
fn missing_file_watches_are_one_warn_and_shown() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            let log = q.core(|_| annall::daily::capture());
            let clock = |watch: Option<&str>| LinkEvent::Clock {
                runner: "r1".into(),
                skew: health::Skew {
                    ms: 0,
                    within_ms: 5,
                },
                slow: None,
                watch: watch.map(String::from),
            };
            hello(&q, "r1", true, 100);
            q.on_link(clock(None), 100);
            assert_eq!(link_of(&q, "r1").and_then(|l| l.watch), None);
            q.on_link(clock(Some("inotify_init1: Too many open files")), 110);
            q.on_link(clock(Some("inotify_init1: Too many open files")), 120);
            let text = String::from_utf8_lossy(&saman::lock(&log)).to_string();
            assert_eq!(
                text.matches("file watches unavailable").count(),
                1,
                "{text}"
            );
            assert!(
                text.contains("r1") && text.contains("Too many open files"),
                "{text}"
            );
            assert_eq!(
                link_of(&q, "r1").and_then(|l| l.watch).as_deref(),
                Some("inotify_init1: Too many open files")
            );
            q.on_link(clock(None), 130);
            assert_eq!(link_of(&q, "r1").and_then(|l| l.watch), None);
        })
    })
    .unwrap();
}

// [D] pure: a runner that no frame came from has no link health, and one that never answered a `ping` has none either
#[test]
fn a_runner_never_heard_has_no_link_health() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            add(&q, "r2", 600);
            assert_eq!(link_of(&q, "r1"), None);
            hello(&q, "r2", true, 100);
            assert_eq!(link_of(&q, "r2"), None, "heard, but no clock reading yet");
            assert_eq!(link_of(&q, "nobody"), None);
        })
    })
    .unwrap();
}

// [D] pure (D3): a `log` frame of a placed attempt, through the route the link's read loop calls, is one
// `exec/log-chunk` for the connection that follows the job; the end of the job gives it the end; the bytes are in the
// hub's copy and `log.at` has the runner's time of the chunk
#[test]
fn a_runner_jobs_log_is_pushed() {
    saman::entry(|b2| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b2, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            let mut b = job("x1", Priority::P3, 64);
            b.place.machine = Machine::Runner("r1".into());
            q.submit_on_owner(b, 100);
            q.tick(100);
            let r = current(&q, "x1");
            admitted(&q, "r1", &r, 256, 101);
            started(&q, "r1", &r, 101);
            let got: Arc<Mutex<Vec<FeedEvent>>> = Arc::default();
            let sink = {
                let got = got.clone();
                Box::new(move |e: &FeedEvent| {
                    saman::lock(&got).push(e.clone());
                    Delivery::Sent
                })
            };
            let log = dir.path().join("x1").join("log");
            let (fq, l) = (Arc::clone(&*q), log.clone());
            crate::blocking(b2, move |b| {
                fq.feed().subscribe(
                    b,
                    crate::exec::feed::Follow::new(b, 7, "x1", &l, 0),
                    None,
                    sink,
                )
            })
            .expect("a subscription");
            let (route, rr) = (q.route(), r.clone());
            let written = crate::blocking(b2, move |b| {
                route.write_log(b, "r1", &rr, 0, 1_700_000_000_000, b"hello\n")
            });
            assert!(matches!(written, Some(Ok(_))), "{written:?}");
            let events = saman::lock(&got).clone();
            assert!(
                matches!(&events[..], [FeedEvent::Chunk(c)]
                if c.id == "x1" && c.text == "hello\n" && c.from == 0 && c.to == 6
                    && c.at_ms == 1_700_000_000_000 && c.attempt == r.attempt),
                "{events:?}"
            );
            assert_eq!(eitri::fs::read_async(&log).await.unwrap(), b"hello\n");
            assert_eq!(
                eitri::fs::read_async(dir.path().join("x1").join("log.at"))
                    .await
                    .unwrap()
                    .len(),
                16
            );
            let (fq, l) = (Arc::clone(&*q), log.clone());
            crate::blocking(b2, move |b| {
                fq.feed().ended(b, "x1", &l, 6, ExecStatus::Done)
            });
            let events = saman::lock(&got).clone();
            assert!(
                matches!(events.last(), Some(FeedEvent::End(e)) if e.end == 6),
                "{events:?}"
            );
        })
    })
    .unwrap();
}
