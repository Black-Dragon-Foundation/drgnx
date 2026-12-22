//! The runner audits of 2026-12-21 (state copies, events that never came): each copy has one owner, and a change of the
//! owner reaches its readers as an event.
//!
//! test-pattern: [D] pure: a queue fed by hand (`test_queue`), frames as a runner would send them.

use std::sync::atomic::{AtomicU64, Ordering};

use super::*;

/// The `machine` frames runner RUNNER was sent up to now (read up to a `ping` sent after them), as JSON.
async fn machines_heard(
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
    let mut seen = vec![];
    while let Some(line) = lines.next_line().await.unwrap() {
        let Ok(f) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if f["t"] == "ping" && f["at"] == mark {
            return seen;
        }
        if f["t"] == "machine" {
            seen.push(f);
        }
    }
    panic!("the link to {runner} ended");
}

// [D] pure (audit D1): a change of `jobs.sizing` reaches a linked runner's `serve` as one `machine` frame with the new
// keys, with no new link: the hub and the runner never size with two values
#[test]
fn a_sizing_change_sends_each_linked_runner_a_machine_frame() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let reserve = Arc::new(AtomicU64::new(1024));
            let read = Arc::clone(&reserve);
            q.read_sizing(Arc::new(
                move || json!({"machine": {"r1": {"reserve-mib": read.load(Ordering::SeqCst)}}}),
            ));
            let (mut lines, _answer) = add_heard(&q, "r1");
            let first = machines_heard(&q, "r1", &mut lines, 1).await;
            assert_eq!(first.len(), 1, "{first:?}");
            assert_eq!(first[0]["sizing"]["reserve_mib"], 1024);
            reserve.store(4096, Ordering::SeqCst);
            q.sizing_changed();
            let next = machines_heard(&q, "r1", &mut lines, 2).await;
            assert_eq!(next.len(), 1, "one frame for the change: {next:?}");
            assert_eq!(next[0]["sizing"]["reserve_mib"], 4096);
        })
    })
    .unwrap();
}

// [D] owner thread (audit D5): what the registry's records gave the queue (a runner's pause, this machine's opt-ins) is
// no store's: a rebuild of the queue's state after a panic keeps it, as it keeps the sizing reader
#[test]
fn a_rebuild_keeps_the_pauses_and_the_local_opt_ins() {
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (q, mut out) = super::owner_tests::owned(b, &rt, dir.path(), false);
        let opt_in: BTreeSet<(Feature, ProjectId)> =
            [(Feature::Render, ProjectId::from("drgnx"))].into();
        assert!(rt.block_on(q.set_paused("r1", true)).is_ok());
        assert!(rt.block_on(q.set_local_features(opt_in.clone())).is_ok());
        let panicked = rt.block_on(q.ask_owner(|_, _, _| {
            panic!("a test panic in a message of the owner thread");
        }));
        assert!(panicked.is_err(), "the owner panics");
        assert!(
            super::owner_tests::reached("the owner says it rebuilt", || {
                let Some(rx) = out.as_mut() else { return false };
                let mut rebuilt = false;
                while let Ok(o) = rx.try_recv() {
                    rebuilt |= o.rebuilt;
                }
                rebuilt
            }),
            "the queue was rebuilt"
        );
        let restored = rt.block_on(q.restore_owned(Kept::default(), Default::default()));
        assert!(restored.is_ok(), "{restored:?}");
        let paused = rt.block_on(q.ask_owner(|_, q, st| q.paused_in(st, "r1")));
        assert!(paused.unwrap(), "the pause holds");
        assert_eq!(rt.block_on(q.local_features()).unwrap(), opt_in);
    })
    .unwrap();
}

// [D] pure (audit D5): the opt-ins of a runner come with its link in one message, so a placement pass between its
// `hello-ok` and a later message never sees a runner with no features
#[test]
fn a_first_link_takes_the_runners_opt_ins() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            prove(&q, "r1");
            let mut r = remote("r1", 600);
            r.enabled = [(Feature::Render, ProjectId::from("drgnx"))].into();
            q.add_runner_on_owner(
                r,
                Session::start("r1", Default::default(), idle(), q.route(), q.link_events()),
            );
            hello(&q, "r1", true, 100);
            settle_room(&q, "r1", 8000, 100);
            let probe = Frame::ProbeResult {
                facts: None,
                missing: vec![],
                limits: None,
                features: vec!["podman".into(), "gpu".into()],
                mem_available_mib: 16_384,
            };
            frame(&q, "r1", probe, 100);
            let mut s = job("x1", Priority::P3, 64);
            s.spec.features = vec!["render".into()];
            s.spec.project = ProjectId::from("drgnx");
            q.submit_on_owner(s, 100);
            assert_eq!(placed(&q, 100).as_deref(), Some("r1"));
        })
    })
    .unwrap();
}

// [D] pure (audit D6): a new session takes the record as it stands (a new canary image after `runner bench` or a
// re-pull), not the copy of the first link
#[test]
fn a_new_session_takes_the_record_as_it_stands() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            let mut r = remote("r1", 600);
            r.image = Some("img@sha256:bb".into());
            assert!(q.relink_on_owner(
                r,
                Session::start("r1", Default::default(), idle(), q.route(), q.link_events())
            ));
            let image = q.core(|st| st.runners["r1"].r.image.clone());
            assert_eq!(image.as_deref(), Some("img@sha256:bb"));
        })
    })
    .unwrap();
}

// [D] pure (audit D8): the machine's ceiling is one value on the hub: a `ceiling` frame after a `state` frame changes
// what the placement's room test reads too, not only the floor test's
#[test]
fn a_ceiling_frame_changes_the_one_ceiling() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            frame(&q, "r1", Frame::Ceiling { mib: 12_000 }, 101);
            let (floor, room) = q.core(|st| {
                let r = &st.runners["r1"];
                (r.ceiling_mib, r.ready.as_ref().map(|n| n.state.ceiling_mib))
            });
            assert_eq!(floor, Some(12_000));
            assert_eq!(room, Some(12_000), "one ceiling");
        })
    })
    .unwrap();
}

// [D] pure (audit D11): an input the runner's guard removed is no longer counted as there: an eviction ends what the
// hub believes it synced
#[test]
fn an_eviction_ends_the_synced_inputs() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            q.core(|st| {
                if let Some(r) = st.runners.get_mut("r1") {
                    r.synced.push("k1".into());
                }
            });
            frame(
                &q,
                "r1",
                Frame::Evicted {
                    order: None,
                    done: vec![forseti::disk::Evicted {
                        id: "slots/s1".into(),
                        kind: forseti::disk::ItemKind::Slot,
                        bytes: 1 << 20,
                        why: forseti::disk::Why::Floor,
                        at: 112,
                        refused: None,
                        freed: Some(1 << 20),
                    }],
                },
                112,
            );
            assert!(q.core(|st| st.runners["r1"].synced.is_empty()));
        })
    })
    .unwrap();
}

// [D] pure (audit D2): a runner's bench is in the job store with its health: a hub restart (a new queue on the same
// store) keeps it benched, with its reason
#[test]
fn a_bench_holds_across_a_hub_restart() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            {
                let (q, _rx) = test_queue(b, dir.path(), None, true);
                add(&q, "r1", 600);
                hello(&q, "r1", true, 100);
                let sync = forseti::Verdict::Infra(crate::runners::health::SYNC.into());
                for at in [1000u64, 2000] {
                    let v = sync.clone();
                    q.core(move |st| Queue::strike_of(st, "r1", &v, at));
                }
                let r1 = q.runner_on_owner("r1").unwrap();
                assert!(r1.state.text().starts_with("benched"), "{r1:?}");
                assert!(q.end(b).is_some(), "the old queue ended");
            }
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 3000);
            let r1 = q.runner_on_owner("r1").unwrap();
            assert!(r1.state.text().starts_with("benched"), "{r1:?}");
        })
    })
    .unwrap();
}

/// A disk source of the hub's whose listing stands still until the test lets it go, or ends (its sender dropped): a
/// slow disk.
struct StuckSource {
    began: Mutex<Option<std::sync::mpsc::Sender<()>>>,
    go: Mutex<std::sync::mpsc::Receiver<()>>,
}

impl StuckSource {
    /// How long the test waits for the pass to begin.
    const WAIT: Duration = Duration::from_secs(5);
}

impl crate::runners::disk::DiskSource for StuckSource {
    fn name(&self) -> &'static str {
        "stuck"
    }

    fn items(&self, b: &saman::Blocking, _now: u64) -> villa::Result<Vec<forseti::disk::DiskItem>> {
        if let Some(tx) = saman::lock(&self.began).take() {
            annall::done(tx.send(()).map_err(|_| "gone"), "test");
        }
        // the test's word, or its end: a pass on the owner would hold the owner here, and the test's next ask fails at
        // its bound (`jobs.sizing.store.ask-bound-s`), which drops the sender
        annall::done(saman::recv(b, &saman::lock(&self.go)), "test");
        Ok(vec![])
    }

    fn live(&self, _b: &saman::Blocking, _id: &str) -> bool {
        false
    }

    fn remove(&self, _b: &saman::Blocking, _id: &str) -> villa::Result<u64> {
        Ok(0)
    }
}

// [D] pure (audit M1: the hub's disk pass ran on the queue's owner, so a slow disk held every frame, pull and ask): the
// hub's disk sources run on the queue's file thread; while a slow one stands still, the owner answers at once
#[test]
fn a_slow_disk_pass_holds_no_message_of_the_queue() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (began_tx, began) = std::sync::mpsc::channel();
            let (go, go_rx) = std::sync::mpsc::channel();
            let stuck = Arc::new(StuckSource {
                began: Mutex::new(Some(began_tx)),
                go: Mutex::new(go_rx),
            });
            q.core(move |st| st.disk.add_source(stuck));
            // the pass is due at the first tick
            q.tick(1000);
            saman::recv_timeout(b, &began, StuckSource::WAIT).expect("the pass began");
            // the owner answers while the pass stands still
            add(&q, "r1", 600);
            assert_eq!(q.core(|st| st.runners.len()), 1);
            annall::done(go.send(()).map_err(|_| "gone"), "test");
        })
    })
    .unwrap();
}
