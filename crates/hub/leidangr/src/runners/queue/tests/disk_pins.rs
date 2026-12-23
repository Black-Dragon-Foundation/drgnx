//! The runner's disk and the hub (artifact placement spec §7.1, §7.2): the hub sends each runner its pins at every
//! change, and plans no eviction after a disk report (the runner plans its own disk).
//!
//! test-pattern: [D] pure: a queue fed by hand (`test_queue`), a runner whose control channel the test reads
//! (`add_heard`), frames as a runner would send them.

use super::artifact_copies::committed;
use super::*;

/// The frames of type T (`pins`, `evict`) RUNNER was sent up to now, as JSON: read up to a `ping` sent after them (one
/// session sends in order). A frame about a job (`cancel`, `done`) waits for the ack of the store's writer and the `ping`
/// does not: a test that reads one settles the queue first.
pub(super) async fn frames_heard(
    q: &Queue,
    runner: &str,
    lines: &mut tokio::io::Lines<tokio::io::BufReader<tokio::io::DuplexStream>>,
    mark: u64,
    t: &str,
) -> Vec<Value> {
    let name = runner.to_string();
    assert!(q.core(move |st| {
        st.runners[&name]
            .session
            .send(Frame::Ping { at: mark, ms: 0 })
    }));
    let mut heard = vec![];
    while let Some(line) = lines.next_line().await.unwrap() {
        let Ok(f) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if f["t"] == "ping" && f["at"] == mark {
            return heard;
        }
        if f["t"] == t {
            heard.push(f);
        }
    }
    panic!("the link to {runner} ended");
}

/// Whether the `pins` frame F pins ID (queued).
pub(super) fn pins_name(f: &Value, id: &str) -> bool {
    f["pins"]["pinned"]
        .as_array()
        .is_some_and(|a| a.iter().any(|v| v == id))
}

/// Job `x1` on `r1`, using the command artifact of key `c…`.
fn consumer() -> Submit {
    let mut s = job("x1", Priority::P3, 64);
    s.place.machine = Machine::Runner("r1".into());
    s.spec.artifacts = vec![forseti::ArtifactUse {
        name: "tool".into(),
        kind: "command".into(),
        use_: "ro".into(),
        at: None,
        key: forseti::ArtifactKey("c".repeat(64)),
        route: None,
        build: None,
    }]
    .into();
    s
}

/// [D] pure (links fed by hand; placement spec §7.2): a runner hears its pins at every change, never only after a
/// disk report: when it commits an artifact, and when a consumer of that artifact enters the queue (its artifact ids
/// are pinned); no `disk` frame comes in between
#[test]
fn pins_go_out_when_a_job_enters_and_on_commit() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut heard, _answer) = add_heard(&q, "r1");
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            frames_heard(&q, "r1", &mut heard, 1, "pins").await;
            let s = consumer();
            let key = s.spec.artifacts[0].key.clone();
            let project = s.spec.project.0.clone();
            let role = s.spec.role;
            let ids = forseti::artifact::item_ids(&project, "command", role, &key);
            // the runner commits the artifact: it hears its pins again
            frame(
                &q,
                "r1",
                committed(
                    &project,
                    &key.0,
                    forseti::artifact::variant_of("command", role),
                    "command",
                ),
                101,
            );
            let after_commit = frames_heard(&q, "r1", &mut heard, 2, "pins").await;
            assert!(!after_commit.is_empty(), "no pins after the commit");
            // a consumer enters: the runner hears the artifact pinned
            q.submit_on_owner(s, 102);
            let after_enter = frames_heard(&q, "r1", &mut heard, 3, "pins").await;
            let last = after_enter
                .last()
                .expect("no pins after the consumer entered");
            assert!(ids.iter().any(|id| pins_name(last, id)), "{last}");
        })
    })
    .unwrap();
}

/// [D] pure (the proof run 10g; artifact image or pulled image alike): a queued job's toolchain, the key its pool folders
/// are partitioned by, is in the runner's pins, so the runner keeps its warm folders and takes those of any other
/// toolchain first; the pin goes when the job ends
#[test]
fn a_queued_jobs_toolchain_is_pinned_and_let_go_when_it_ends() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut heard, _answer) = add_heard(&q, "r1");
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            let mut s = consumer();
            let tc = format!("sha256:{}", "6a".repeat(32));
            s.spec.derived.toolchain = Some(tc.clone());
            let pin = format!("{}{tc}", sleipnir::sync::outputs::TOOLCHAIN_PIN);
            q.submit_on_owner(s, 102);
            let after_enter = frames_heard(&q, "r1", &mut heard, 1, "pins").await;
            let last = after_enter.last().expect("no pins after the job entered");
            assert!(pins_name(last, &pin), "{last}");
            q.stop_on_owner("x1", "test", 103).unwrap();
            let after_end = frames_heard(&q, "r1", &mut heard, 2, "pins").await;
            let last = after_end.last().expect("no pins after the job ended");
            assert!(!pins_name(last, &pin), "{last}");
        })
    })
    .unwrap();
}

/// [D] pure (links fed by hand; placement spec §7.2): a queued consumer of an artifact ends (the user stops it): the
/// runner hears its pins at once, and they no longer name the artifact
#[test]
fn pins_let_go_when_a_job_ends() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut heard, _answer) = add_heard(&q, "r1");
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            let s = consumer();
            let key = s.spec.artifacts[0].key.clone();
            let project = s.spec.project.0.clone();
            let role = s.spec.role;
            let ids = forseti::artifact::item_ids(&project, "command", role, &key);
            frame(
                &q,
                "r1",
                committed(
                    &project,
                    &key.0,
                    forseti::artifact::variant_of("command", role),
                    "command",
                ),
                101,
            );
            q.submit_on_owner(s, 102);
            frames_heard(&q, "r1", &mut heard, 1, "pins").await;
            q.stop_on_owner("x1", "test", 103).unwrap();
            let after_end = frames_heard(&q, "r1", &mut heard, 2, "pins").await;
            let last = after_end.last().expect("no pins after the consumer ended");
            assert!(ids.iter().all(|id| !pins_name(last, id)), "{last}");
        })
    })
    .unwrap();
}

/// [D] pure (links fed by hand; placement spec §7.1): the runner plans its own disk. A `disk` report far below the
/// floor and over the quota, with an old item past its age, makes no `evict` order
#[test]
fn a_report_never_makes_an_order() {
    saman::entry(|b| {
        use forseti::disk::{DiskItem, DiskReport, ItemKind};
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut heard, _answer) = add_heard(&q, "r1");
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            let gb = 1u64 << 30;
            let now = 100 + 30 * 24 * 3600;
            let old = DiskItem {
                id: "build:old".into(),
                kind: ItemKind::BuildDir,
                owner: "p".into(),
                machine: String::new(),
                bytes: 100 * gb,
                last_used: 100,
                created: 100,
                name: None,
                budget_bytes: None,
                shared: 0,
                family: None,
                sizing: Default::default(),
                trust: forseti::JobTrust::Private,
            };
            let rep = DiskReport {
                free: gb,
                total: 1000 * gb,
                ours: 100 * gb,
                quota: Some(gb),
                btrfs_unallocated: None,
                classes: vec![],
                items: vec![old],
                fs: vec![],
                ephemeral: false,
                hosted: false,
                ..Default::default()
            };
            frame(&q, "r1", Frame::Disk(Box::new(rep)), now);
            let evicts = frames_heard(&q, "r1", &mut heard, 1, "evict").await;
            assert!(evicts.is_empty(), "the hub ordered an eviction: {evicts:?}");
            assert!(q.core(|st| st.disk.open_orders().is_empty()));
        })
    })
    .unwrap();
}
