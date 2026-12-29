//! The typed end of a job and its unreachable runner (jobs panel, D1 and D2): what a runner's `finished` frame gives the
//! job's end, and what the job store keeps when a runner is not heard.
//!
//! test-pattern: [D] pure: a queue fed by hand (`test_queue`), frames as a runner would send them, the store read back.

use super::*;
use crate::runners::job::{Failure, Phase, cache_hits, end_reason};
use runstav::methods::runners::{CacheHits, EndReason};

/// The id of the fetch artifact's download job below.
fn fetch_id() -> String {
    let k = forseti::ArtifactKey("f".repeat(64));
    artifact_build_id("p", &k.0, forseti::artifact::Variant::Any, "r1")
}

/// The download job of a fetch artifact (its network reaching `github.com:443`), made for a consumer `use`, offered to
/// `r1`, admitted and started.
fn fetch_on_r1(q: &Arc<Queue>) -> JobRef {
    fetch_on_r1_with(q, true)
}

/// [`fetch_on_r1`] on a runner whose `hello` says LINGER.
fn fetch_on_r1_with(q: &Arc<Queue>, linger: bool) -> JobRef {
    add(q, "r1", 600);
    hello(q, "r1", linger, 100);
    ready(q, "r1", 8000, &[], &[], 100);
    q.set_allow_on_owner(
        &forseti::ProjectId::from("p"),
        "net",
        "github.com:443",
        true,
    )
    .unwrap();
    q.submit_on_owner(fetch_user("use"), 100);
    q.tick(100);
    let art = fetch_id();
    let r = current(q, &art);
    admitted(q, "r1", &r, 256, 101);
    started(q, "r1", &r, 101);
    r
}

/// A consumer ID of the fetch artifact `deny-data` (its download reaches `github.com:443`).
fn fetch_user(id: &str) -> Submit {
    let k = forseti::ArtifactKey("f".repeat(64));
    let mut b = blank_spec("build");
    b.restartable = false;
    b.derived.hosts = vec!["github.com:443".into()];
    b.derived.net_errors = vec!["Could not resolve host".into()];
    b.derived.build = Some(forseti::ArtifactBuild {
        kind: "fetch".into(),
        key: k.clone(),
        name: "deny-data".into(),
        steps: vec![vec![
            "curl".into(),
            "-fsSL".into(),
            "https://github.com/x".into(),
        ]],
        keep: None,
        image: None,
    });
    let mut s = job(id, Priority::P3, 64);
    s.spec.project = forseti::ProjectId::from("p");
    s.spec.tree = std::path::PathBuf::from("/w/tree");
    s.spec.artifacts = vec![forseti::ArtifactUse {
        name: "deny-data".into(),
        kind: "fetch".into(),
        use_: "data".into(),
        at: None,
        key: k,
        route: None,
        build: Some(Box::new(b)),
    }]
    .into();
    s
}

/// The job as the store holds it, ended or not.
async fn stored(q: &Queue, id: &str) -> crate::runners::job::Job {
    q.job(id).await.unwrap().expect("the job is in the store")
}

// [D] pure (D1, the spec's red): a fetch job's failed `finished` frame gives its end the typed failure: the hosts its
// network reaches, the step and its exit, and the tail of the output; the wire's reason says it in data
#[test]
fn a_failed_fetch_artifact_job_answers_why_with_its_reason_and_log_tail() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let r = fetch_on_r1(&q);
            let result = json!({
                "verdict": "Red",
                "step": {
                    "index": 1, "of": 1, "exit": 6, "signal": null,
                    "tail": ["curl: (6) could not resolve host"],
                },
            });
            frame(&q, "r1", Frame::Finished { r, result }, 102);
            let job = stored(&q, &fetch_id()).await;
            let end = job.phase.ended().cloned().expect("it ended");
            assert_eq!(
                end.failure,
                Some(Failure::Fetch {
                    hosts: vec!["github.com:443".into()],
                    step: 1,
                    steps: 1,
                    exit: Some(6),
                    tail: vec!["curl: (6) could not resolve host".into()],
                })
            );
            assert_eq!(
                end_reason(&end),
                EndReason::FetchFailed {
                    hosts: vec!["github.com:443".into()],
                    step: 1,
                    steps: 1,
                    exit: Some(6),
                }
            );
        })
    })
    .unwrap();
}

// [D] pure (the user, 2026-12-14: `update --wait` did not wait for a running gate; 2026-12-16: a runner's jobs run on
// through the hub's restart): the hub is busy for the attempts a restart would cut short, and for no others. A runner
// whose jobs end with its link (no linger) is such a runner: its running job is busy until it ends. Read from the job
// store, so the hub's `status` says it with no list of its own.
#[test]
fn a_running_job_on_a_runner_without_linger_is_busy_until_it_ends() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            // the test queue's own `xbusy` holds its local slot, so the list is not empty: the fetch is what is not in it
            let before = q.unended_jobs().await.unwrap();
            assert!(
                !before.contains(&format!("job:{}", fetch_id())),
                "the fetch is not started yet: {before:?}"
            );
            let r = fetch_on_r1_with(&q, false);
            let live = q.unended_jobs().await.unwrap();
            assert!(
                live.contains(&format!("job:{}", fetch_id())),
                "the running job is named: {live:?}"
            );
            let result = json!({"verdict": "Pass"});
            frame(&q, "r1", Frame::Finished { r, result }, 102);
            let after = q.unended_jobs().await.unwrap();
            assert!(
                !after.contains(&format!("job:{}", fetch_id())),
                "the ended job is not: {after:?}"
            );
        })
    })
    .unwrap();
}

// [D] pure (the user, 2026-12-16): a job running on a runner that lingers outlives the hub (the runner's `serve` keeps
// its attempt in its unit; the new hub takes it back at the `hello`): the update does not wait for it. A job of the
// hub's own job layer here (`xbusy`) is the hub's work, and is named.
#[test]
fn a_running_job_on_a_lingering_runner_is_not_busy_and_one_here_is() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            fetch_on_r1(&q);
            let live = q.unended_jobs().await.unwrap();
            assert!(
                !live.contains(&format!("job:{}", fetch_id())),
                "a job that outlives the hub is not named: {live:?}"
            );
            assert!(
                live.contains(&"job:xbusy".to_string()),
                "the hub's own job here is: {live:?}"
            );
        })
    })
    .unwrap();
}

// [D] pure (the user, 2026-12-14: a failed `cargo fetch --locked` read `infra: no machine can take it`): a consumer whose
// input's download failed ends naming the input and the last error line of the download's output, never "no machine"
#[test]
fn a_consumer_whose_input_download_failed_ends_naming_the_input_and_the_error() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let r = fetch_on_r1(&q);
            let result = json!({
                "verdict": "Red",
                "step": {
                    "index": 1, "of": 1, "exit": 101, "signal": null,
                    "tail": ["Updating index", "error: the lock file needs to be updated but --locked was passed"],
                },
            });
            frame(&q, "r1", Frame::Finished { r, result }, 102);
            q.tick(103);
            let end = stored(&q, "use")
                .await
                .phase
                .ended()
                .cloned()
                .expect("the consumer ended");
            assert!(
                matches!(
                    &end.how,
                    crate::runners::job::How::InputFailed { input, job, last }
                        if input == "deny-data"
                            && *job == fetch_id()
                            && last.as_deref() == Some("error: the lock file needs to be updated but --locked was passed")
                ),
                "{:?}",
                end.how
            );
            assert!(
                matches!(&end.verdict, forseti::Verdict::Infra(t) if t.contains("deny-data") && !t.contains("no machine")),
                "{:?}",
                end.verdict
            );
            assert_eq!(
                end_reason(&end),
                EndReason::InputFailed {
                    input: "deny-data".into(),
                    job: fetch_id(),
                    last: Some(
                        "error: the lock file needs to be updated but --locked was passed".into()
                    ),
                }
            );
        })
    })
    .unwrap();
}

// [D] pure (c53, 2026-12-22: the build `grammar-sources` ran 5 times in 2 minutes, each `Red` with exit 128): a build
// whose run ended `Red` (not infra) failed for its content, and its id is its content's key, so it would fail the same
// again. A new consumer of the same input never starts that build again: it ends, naming the input and the build
#[test]
fn a_red_build_is_not_run_again_for_a_new_consumer() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let r = fetch_on_r1(&q);
            let result = json!({
                "verdict": "Red",
                "step": {
                    "index": 1, "of": 1, "exit": 128, "signal": null,
                    "tail": ["fatal: not a git repository"],
                },
            });
            frame(&q, "r1", Frame::Finished { r, result }, 102);
            q.tick(103);
            let before = stored(&q, &fetch_id()).await;
            q.submit_on_owner(fetch_user("use2"), 104);
            q.tick(104);
            q.tick(105);
            let build = stored(&q, &fetch_id()).await;
            assert_eq!(
                (build.attempt, build.phase.ended().is_some()),
                (before.attempt, true),
                "the Red build is not entered again: {:?}",
                build.phase
            );
            let end = stored(&q, "use2")
                .await
                .phase
                .ended()
                .cloned()
                .expect("the new consumer ended");
            assert!(
                matches!(&end.verdict, forseti::Verdict::Infra(t) if t.contains("deny-data")),
                "{:?}",
                end.verdict
            );
        })
    })
    .unwrap();
}

// [D] pure (the manager, 2026-12-22): a fetch whose failed step's tail holds one of its preset's network lines ended on
// the network, not on its content: it ends `infra: network: LINE`, and a new consumer of the input runs it again
#[test]
fn a_fetch_failed_by_the_network_is_infra_and_runs_again_for_a_new_consumer() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let r = fetch_on_r1(&q);
            let dns = "fatal: unable to access 'https://github.com/x/': Could not resolve host: github.com";
            let result = json!({
                "verdict": "Red",
                "step": {"index": 1, "of": 1, "exit": 128, "signal": null, "tail": [dns]},
            });
            frame(&q, "r1", Frame::Finished { r, result }, 102);
            q.tick(103);
            let build = stored(&q, &fetch_id()).await;
            let end = build.phase.ended().cloned().expect("the fetch ended");
            assert_eq!(
                end.verdict,
                forseti::Verdict::Infra(format!("network: {dns}")),
                "the network's fault is infra"
            );
            q.submit_on_owner(fetch_user("use2"), 104);
            q.tick(104);
            let again = stored(&q, &fetch_id()).await;
            assert!(
                again.attempt > build.attempt || again.phase.ended().is_none(),
                "a new consumer runs the fetch again: {:?}",
                again.phase
            );
        })
    })
    .unwrap();
}

// [D] pure (the cross-path row that failed twice under load, 2026-12-13): a runner's `ready` that lacks a started job
// (a runner that could not read its machine sends it empty, between `started` and `finished`) changes nothing: the
// attempt ends by its own `finished`, never by what `ready` lacks, so the job's history is the same as when no `ready`
// came
#[test]
fn a_ready_that_lacks_a_started_job_changes_nothing() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let r = fetch_on_r1(&q);
            ready_listing(&q, "r1", 8000, &[], &[], 110, Some(vec![]));
            ready_listing(&q, "r1", 8000, &[], &[], 112, Some(vec![]));
            let job = stored(&q, &fetch_id()).await;
            assert!(
                matches!(job.phase, Phase::Running { .. }),
                "the empty ready did not end it: {:?}",
                job.phase
            );
            frame(
                &q,
                "r1",
                Frame::Finished {
                    r,
                    result: json!({"verdict": "Pass", "wall_s": 1.0}),
                },
                114,
            );
            let job = stored(&q, &fetch_id()).await;
            let end = job
                .phase
                .ended()
                .cloned()
                .expect("its own `finished` ended it");
            assert!(
                !matches!(end.how, crate::runners::job::How::Lost(_)),
                "it ran to its end: {end:?}"
            );
            assert_eq!(end.verdict, forseti::Verdict::Pass);
        })
    })
    .unwrap();
}

// [D] pure (the flip's write-back proof, 2026-12-14: `jobs check --wait` came back before the patch was applied and the
// outputs were unpacked) a runner's returned data is put back before its job's end is decided: while the job layer's
// hook puts it back the job is still running in the store, and only after it does the end follow, with nothing left for
// the job layer to put back
#[test]
fn a_runners_returned_data_is_put_back_before_its_job_ends() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            let mut s = job("w1", Priority::P3, 64);
            s.spec.outputs = vec!["out/".into()];
            q.submit_on_owner(s, 100);
            q.tick(100);
            let r = current(&q, "w1");
            admitted(&q, "r1", &r, 256, 101);
            started(&q, "r1", &r, 101);
            let bound = std::time::Duration::from_secs(10);
            let (entered_tx, entered_rx) = std::sync::mpsc::channel::<String>();
            let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
            let go_rx = std::sync::Mutex::new(go_rx);
            q.on_returned(Arc::new(move |b, j, _back| {
                entered_tx.send(j.id.clone()).unwrap();
                // held until the test has looked at the store
                saman::recv_timeout(b, &saman::lock(&go_rx), bound).unwrap();
            }));
            let mut outs = q.take_out().expect("the queue's output");
            let mut out = frame(
                &q,
                "r1",
                Frame::Finished {
                    r,
                    result: json!({"verdict": "Pass"}),
                },
                102,
            );
            let id = saman::recv_timeout(b, &entered_rx, bound)
                .expect("the returned data was handed to the hook");
            assert_eq!(id, "w1");
            let job = stored(&q, "w1").await;
            assert!(
                matches!(job.phase, Phase::Running { .. }),
                "the job is not ended while its returned data is put back: {:?}",
                job.phase
            );
            while let Ok(o) = outs.try_recv() {
                out.extend(o.fx.outcomes);
            }
            assert!(
                !out.iter().any(|o| matches!(o, Outcome::Done { .. })),
                "no end is told yet: {out:?}"
            );
            go_tx.send(()).unwrap();
            q.settle(b);
            while let Ok(o) = outs.try_recv() {
                out.extend(o.fx.outcomes);
            }
            let job = stored(&q, "w1").await;
            assert!(job.phase.ended().is_some(), "ended: {:?}", job.phase);
            assert!(
                out.iter()
                    .any(|o| matches!(o, Outcome::Done { id, back: None, .. } if id == "w1")),
                "the end is told, with nothing left to put back: {out:?}"
            );
        })
    })
    .unwrap();
}

// [D] pure: a queue that nobody gave a hook tells what the runner returned with the job's end
#[test]
fn returned_data_with_no_hook_is_told_with_the_end() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            let mut s = job("w1", Priority::P3, 64);
            s.spec.outputs = vec!["out/".into()];
            q.submit_on_owner(s, 100);
            q.tick(100);
            let r = current(&q, "w1");
            admitted(&q, "r1", &r, 256, 101);
            started(&q, "r1", &r, 101);
            let result = json!({"verdict": "Pass"});
            let out = frame(&q, "r1", Frame::Finished { r, result }, 102);
            assert!(
                out.iter()
                    .any(|o| matches!(o, Outcome::Done { id, back: Some(_), .. } if id == "w1")),
                "{out:?}"
            );
        })
    })
    .unwrap();
}

/// A worktree with `a.txt` and `b.txt` (`old`), and a job `w1` that writes both, with the job layer's own way to put back.
fn patching(q: &Arc<Queue>, b: &saman::Blocking, dir: &std::path::Path) -> PathBuf {
    let tree = dir.join("tree");
    eitri::fs::create_dir_all(b, &tree).unwrap();
    for f in ["a.txt", "b.txt"] {
        eitri::fs::write(b, tree.join(f), "old\n").unwrap();
    }
    let root = dir.to_path_buf();
    q.on_returned(Arc::new(move |b, j, back| {
        let record = |_: &std::path::Path, _: &crate::runners::returned::Writes| Ok(());
        crate::runners::returned::take_back(b, &root.join(&j.id), &back, false, &record);
    }));
    add(q, "r1", 600);
    hello(q, "r1", true, 100);
    ready(q, "r1", 8000, &[], &[], 100);
    let mut s = job("w1", Priority::P3, 64);
    s.place.writes = vec!["*.txt".into()];
    s.spec.restartable = true;
    let mut inputs = frozen("K", 0);
    inputs.worktree.clone_from(&tree);
    s.inputs = Some(inputs);
    q.submit_on_owner(s, 100);
    q.tick(100);
    tree
}

/// The attempt of `w1` that r1 has returns a patch that makes each of FILES `new` (none: it returns nothing), then ends
/// VERDICT at NOW.
fn attempt_ends(q: &Arc<Queue>, b: &saman::Blocking, files: &[&str], verdict: &str, now: u64) {
    use sha2::Digest;
    let r = current(q, "w1");
    admitted(q, "r1", &r, 256, now);
    sync_done(q, "r1", &r, now);
    started(q, "r1", &r, now);
    let blob = |t: &str| sleipnir::sync::returned::blob_id(t.as_bytes());
    let (old, new) = (blob("old\n"), blob("new\n"));
    let of = |f: &&str| {
        format!(
            "diff --git a/{f} b/{f}\nindex {old}..{new} 100644\n--- a/{f}\n+++ b/{f}\n@@ -1 +1 @@\n-old\n+new\n"
        )
    };
    let patch = files.iter().map(of).collect::<String>().into_bytes();
    if !patch.is_empty() {
        let piece = Frame::Returned {
            r: r.clone(),
            what: "patch".into(),
            offset: 0,
            total: patch.len() as u64,
            sha256: Sha256(sha2::Sha256::digest(&patch).into()),
            left: vec![],
            kept: false,
            bytes: patch,
        };
        frame(q, "r1", piece, now);
    }
    let result = json!({ "verdict": verdict });
    frame(q, "r1", Frame::Finished { r, result }, now);
    q.settle(b);
    q.tick(now + 1);
}

// [D] tmpfs: the owner's turn never reads a returned file back: each piece is hashed as it is written, so the last one
// costs what the others do.
#[test]
fn one_owner_turn_reads_at_most_one_piece_of_a_large_returned_file() {
    use sha2::Digest;
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let _tree = patching(&q, b, dir.path());
            let r = current(&q, "w1");
            admitted(&q, "r1", &r, 256, 101);
            sync_done(&q, "r1", &r, 101);
            started(&q, "r1", &r, 101);
            let whole = vec![7u8; 3 * hofr::MAX_CHUNK];
            let sha256 = Sha256(sha2::Sha256::digest(&whole).into());
            for (i, piece) in whole.chunks(hofr::MAX_CHUNK).enumerate() {
                // the count is the owner thread's own
                let before = q.hand(|_, _, _| eitri::parts_read());
                let sent = Frame::Returned {
                    r: r.clone(),
                    what: "outputs".into(),
                    offset: (i * hofr::MAX_CHUNK) as u64,
                    total: whole.len() as u64,
                    sha256,
                    left: vec![],
                    kept: false,
                    bytes: piece.to_vec(),
                };
                frame(&q, "r1", sent, 101);
                let read = q.hand(|_, _, _| eitri::parts_read()) - before;
                assert!(read <= hofr::MAX_CHUNK as u64, "one turn read {read} bytes");
            }
            let file = super::super::returned_file(&dir.path().join("w1"), "outputs", "");
            assert_eq!(eitri::fs::read(b, file).unwrap(), whole);
        })
    })
    .unwrap();
}

/// The texts of `a.txt` and `b.txt` in TREE.
fn texts(b: &saman::Blocking, tree: &std::path::Path) -> [String; 2] {
    ["a.txt", "b.txt"].map(|f| eitri::fs::read_to_string(b, tree.join(f)).unwrap())
}

/// The bytes that the hub gave back as credit for returned pieces on LINES, one number for each frame, up to a mark sent
/// now.
async fn credit(q: &Queue, lines: &mut super::late_cancel::Heard, mark: u64) -> Vec<u64> {
    super::disk_pins::frames_heard(q, "r1", lines, mark, "returned-taken")
        .await
        .iter()
        .map(|f| f["bytes"].as_u64().expect("the bytes of a credit"))
        .collect()
}

// [D] tmpfs: the hub gives back the bytes of each returned piece that it took off its queue: a piece that it wrote, one that
// it refused (it does not follow on) and one of an attempt that it does not hold. A credit that is not given back stops the
// runner's return. A piece with no bytes gives none.
#[test]
fn each_returned_piece_gives_its_bytes_back_whatever_became_of_it() {
    use sha2::Digest;
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let _tree = patching(&q, b, dir.path());
            let r = current(&q, "w1");
            admitted(&q, "r1", &r, 256, 101);
            sync_done(&q, "r1", &r, 101);
            started(&q, "r1", &r, 101);
            let (mut lines, _answer) = super::late_cancel::up_heard(&q, "r1", &[&r], 102);
            let whole = vec![7u8; 300];
            let sha256 = Sha256(sha2::Sha256::digest(&whole).into());
            let piece = |r: &JobRef, from: usize, to: usize| Frame::Returned {
                r: r.clone(),
                what: "outputs".into(),
                offset: from as u64,
                total: whole.len() as u64,
                sha256,
                left: vec![],
                kept: false,
                bytes: whole[from..to].to_vec(),
            };
            let mut late = r.clone();
            late.attempt += 7;
            for f in [
                piece(&r, 0, 100),
                piece(&r, 200, 300),
                piece(&late, 0, 50),
                piece(&r, 0, 0),
            ] {
                frame(&q, "r1", f, 103);
            }
            assert_eq!(credit(&q, &mut lines, 9001).await, [100, 100, 50]);
        })
    })
    .unwrap();
}

// [D] tmpfs: the link is lost in the middle of a returned file: the runner's new link sends the file again from its start,
// and the file is whole. The new link gives the credit for its own pieces only.
#[test]
fn a_returned_file_whose_link_was_lost_in_the_middle_is_whole_after_the_next_link() {
    use sha2::Digest;
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let _tree = patching(&q, b, dir.path());
            let r = current(&q, "w1");
            admitted(&q, "r1", &r, 256, 101);
            sync_done(&q, "r1", &r, 101);
            started(&q, "r1", &r, 101);
            let whole: Vec<u8> = (0..300u32).map(|i| i as u8).collect();
            let sha256 = Sha256(sha2::Sha256::digest(&whole).into());
            let send = |from: usize| {
                let piece = Frame::Returned {
                    r: r.clone(),
                    what: "outputs".into(),
                    offset: from as u64,
                    total: whole.len() as u64,
                    sha256,
                    left: vec![],
                    kept: false,
                    bytes: whole[from..from + 100].to_vec(),
                };
                frame(&q, "r1", piece, 103);
            };
            send(0);
            send(100);
            lost(&q, "r1", 104);
            let (mut lines, _answer) = super::late_cancel::up_heard(&q, "r1", &[&r], 106);
            for from in [0, 100, 200] {
                send(from);
            }
            assert_eq!(credit(&q, &mut lines, 9001).await, [100, 100, 100]);
            let file = super::super::returned_file(&dir.path().join("w1"), "outputs", "");
            assert_eq!(eitri::fs::read(b, file).unwrap(), whole);
        })
    })
    .unwrap();
}

// [D] tmpfs: a piece that the old link sent is still in the hub's queue when the runner's new link is up: the new link gets
// no credit for it, and the piece does not spoil the file that the new link sends from its start
#[test]
fn a_returned_piece_of_a_replaced_link_gives_the_new_link_no_credit() {
    use sha2::Digest;
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let _tree = patching(&q, b, dir.path());
            let r = current(&q, "w1");
            admitted(&q, "r1", &r, 256, 101);
            sync_done(&q, "r1", &r, 101);
            started(&q, "r1", &r, 101);
            let whole: Vec<u8> = (0..200u32).map(|i| i as u8).collect();
            let sha256 = Sha256(sha2::Sha256::digest(&whole).into());
            let send = |link: u64, from: usize, len: usize| {
                let frame = Frame::Returned {
                    r: r.clone(),
                    what: "outputs".into(),
                    offset: from as u64,
                    total: whole.len() as u64,
                    sha256,
                    left: vec![],
                    kept: false,
                    bytes: whole[from..from + len].to_vec(),
                };
                let runner = "r1".to_string();
                q.on_link(
                    LinkEvent::Frame {
                        runner,
                        link,
                        frame,
                    },
                    107,
                );
            };
            let old = link_of(&q, "r1");
            lost(&q, "r1", 104);
            let (mut lines, _answer) = super::late_cancel::up_heard(&q, "r1", &[&r], 106);
            let new = link_of(&q, "r1");
            assert_ne!(old, new);
            send(new, 0, 100);
            send(old, 0, 70);
            send(new, 100, 100);
            assert_eq!(credit(&q, &mut lines, 9001).await, [100, 100]);
            let file = super::super::returned_file(&dir.path().join("w1"), "outputs", "");
            assert_eq!(eitri::fs::read(b, file).ok(), Some(whole));
        })
    })
    .unwrap();
}

// [D] tmpfs: an attempt that its runner shed goes back to the queue, so nothing it returned is written in the worktree. The
// next attempt's patch then meets the files it was made from, and all of it is applied.
#[test]
fn a_shed_attempt_writes_nothing_and_the_next_ones_patch_is_applied() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let tree = patching(&q, b, dir.path());
            attempt_ends(&q, b, &["a.txt"], "Shed", 101);
            assert_eq!(texts(b, &tree), ["old\n", "old\n"], "a half result");
            assert!(stored(&q, "w1").await.phase.ended().is_none());
            attempt_ends(&q, b, &["a.txt", "b.txt"], "Pass", 110);
            assert_eq!(texts(b, &tree), ["new\n", "new\n"]);
            assert!(stored(&q, "w1").await.phase.ended().is_some());
        })
    })
    .unwrap();
}

// [D] tmpfs: the next attempt returns nothing: what the shed one returned is not taken for its own.
#[test]
fn a_shed_attempts_patch_is_never_the_next_ones() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let tree = patching(&q, b, dir.path());
            attempt_ends(&q, b, &["a.txt"], "Shed", 101);
            attempt_ends(&q, b, &[], "Pass", 110);
            assert!(stored(&q, "w1").await.phase.ended().is_some());
            assert_eq!(texts(b, &tree), ["old\n", "old\n"]);
        })
    })
    .unwrap();
}

// [D] tmpfs: a job that ends red puts its patch back, as one that passes: `fix` needs it.
#[test]
fn a_red_end_puts_its_patch_back() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let tree = patching(&q, b, dir.path());
            attempt_ends(&q, b, &["a.txt"], "Red", 101);
            assert!(stored(&q, "w1").await.phase.ended().is_some());
            assert_eq!(texts(b, &tree), ["new\n", "old\n"]);
        })
    })
    .unwrap();
}

// [D] pure: a reconnect (`hello-ok`) is the one event that ends, as lost with its typed reason, the attempts the runner
// does not name; an attempt it names stays
#[test]
fn a_reconnect_that_does_not_name_an_attempt_ends_it_lost() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            fetch_on_r1(&q);
            // the runner's new link names nothing
            hello(&q, "r1", true, 120);
            let job = stored(&q, &fetch_id()).await;
            let end = job
                .phase
                .ended()
                .cloned()
                .expect("the runner did not name it");
            assert!(
                matches!(end.how, crate::runners::job::How::Lost(_)),
                "{end:?}"
            );
        })
    })
    .unwrap();
}

// [D] pure (the artifact job of 2026-12-11, after the hub's restart: its job row ended cancelled at the stop wait, its attempt
// stayed `running`): a job ended at its stop wait keeps its attempt open while a `ready` lacks it, and the reconnect that
// does not name the attempt closes it; the job's end stays the stop's
#[test]
fn a_reconnect_closes_the_attempt_of_a_job_that_ended_at_its_stop_wait() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            fetch_on_r1(&q);
            let open = |q: &Queue| {
                q.core(|st| {
                    st.attempts
                        .attempts()
                        // the artifact job's attempts: the link's health check offers its own canary there too
                        .filter(|((job, _), a)| {
                            *job == fetch_id() && a.runner == "r1" && a.state.open()
                        })
                        .count()
                })
            };
            q.stop_on_owner(&fetch_id(), "you", 102).unwrap();
            let late = 102 + jb::STOP_WAIT_S + 1;
            q.tick(late);
            let job = stored(&q, &fetch_id()).await;
            assert!(job.phase.ended().is_some(), "the stop wait ended it");
            assert_eq!(open(&q), 1, "its attempt is still held open");
            ready_listing(&q, "r1", 8000, &[], &[], late + 2, Some(vec![]));
            assert_eq!(open(&q), 1, "a ready that lacks it closes nothing");
            hello(&q, "r1", true, late + 4);
            assert_eq!(open(&q), 0, "the reconnect names nothing: no open attempt");
            let job = stored(&q, &fetch_id()).await;
            assert!(
                matches!(
                    job.phase.ended().map(|e| &e.how),
                    Some(crate::runners::job::How::Cancelled(_))
                ),
                "its end stays the stop's: {:?}",
                job.phase
            );
        })
    })
    .unwrap();
}

// [D] pure (D7): a runner's `finished` frame whose result carries the compiler cache's hits and misses gives the job's end
// its cache; the wire says it with the rate in whole percent. A result with none, and one with zero of both, give none.
#[test]
fn a_stage_end_keeps_its_cache_hits() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let r = fetch_on_r1(&q);
            frame(
                &q,
                "r1",
                Frame::Finished {
                    r,
                    result: json!({
                        "verdict": "Red",
                        "cache": { "hits": 812, "misses": 40 },
                    }),
                },
                102,
            );
            let end = stored(&q, &fetch_id())
                .await
                .phase
                .ended()
                .cloned()
                .expect("ended");
            assert_eq!(
                end.cache,
                Some(crate::runners::job::CacheStats {
                    hits: 812,
                    misses: 40
                })
            );
            assert_eq!(
                cache_hits(&end),
                Some(CacheHits {
                    hits: 812,
                    misses: 40,
                    rate_pct: 95
                })
            );
            // an end with none, and one with zero of both, say nothing
            let mut none = end.clone();
            none.cache = None;
            assert_eq!(cache_hits(&none), None);
            none.cache = Some(crate::runners::job::CacheStats::default());
            assert_eq!(cache_hits(&none), None);
        })
    })
    .unwrap();
}

// [D] pure (phase times): a runner's `finished` frame whose result carries its phase rows gives the job's end those rows, a
// row whose name this hub does not know included, and a broken row in the list is dropped; `jobs why` shows them as
// `phase` lines after the hub's own rows. An older runner's result (no rows) gives none.
#[test]
fn a_stage_end_keeps_the_phase_rows_of_its_runner_and_why_shows_them() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let r = fetch_on_r1(&q);
            frame(
                &q,
                "r1",
                Frame::Finished {
                    r,
                    result: json!({
                        "verdict": "Pass",
                        "phases": [
                            {"phase": "command", "start": 100, "secs": 2.5},
                            {"phase": "a-phase-of-a-newer-runner", "start": 103, "secs": 0.5},
                            {"phase": 7},
                        ],
                    }),
                },
                102,
            );
            let end = stored(&q, &fetch_id())
                .await
                .phase
                .ended()
                .cloned()
                .expect("ended");
            let kept: Vec<(String, u64)> = end
                .phases
                .iter()
                .map(|p| (p.phase.clone(), p.start))
                .collect();
            assert_eq!(
                kept,
                vec![
                    ("command".to_string(), 100),
                    ("a-phase-of-a-newer-runner".to_string(), 103)
                ]
            );
            let lines = q.wait_lines_on_owner(&fetch_id(), 200);
            assert!(
                lines.contains(&"phase command start=100 secs=2.5".to_string()),
                "{lines:?}"
            );
            assert!(
                lines.contains(&"phase a-phase-of-a-newer-runner start=103 secs=0.5".to_string()),
                "{lines:?}"
            );
            assert!(
                lines.iter().any(|l| l.starts_with("phase running start=")),
                "the hub's own row: {lines:?}"
            );
        })
    })
    .unwrap();
}

// [D] pure (the proof run of 2026-12-13: `jobs why` showed no `outputs:` line for any proof job, though each runner's
// result named one): the lend fact of a runner's `finished` frame is the job's own record, kept in the transaction of the
// attempt's end, so `jobs why` of an ended job names the folders its attempt got after the attempts' map forgot it
#[test]
fn jobs_why_of_an_ended_job_names_the_folders_its_runner_lent_it() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let r = fetch_on_r1(&q);
            frame(
                &q,
                "r1",
                Frame::Finished {
                    r,
                    result: json!({
                        "verdict": "Pass",
                        "lend": {"outcome": "lent", "folders": [
                            {"output": "target", "folder": "o5", "warm": false, "pick": "new"}]},
                    }),
                },
                102,
            );
            let job = stored(&q, &fetch_id()).await;
            assert!(job.phase.ended().is_some(), "it ended");
            assert!(
                q.core(|st| st.attempts.of(&fetch_id()).is_empty()),
                "its attempt is forgotten"
            );
            let lines = q.wait_lines_on_owner(&fetch_id(), 200);
            assert!(
                lines.contains(&"attempt 1 outputs: target o5 (cold; a new folder)".to_string()),
                "{lines:?}"
            );
        })
    })
    .unwrap();
}

// [D] pure (D1): a runner's red with no step in its result (an older runner) still has a failure, from the verdict; a
// red whose rows name failing tests says tests
#[test]
fn a_finished_frame_always_gives_a_ran_job_that_did_not_pass_its_failure() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let r = fetch_on_r1(&q);
            frame(
                &q,
                "r1",
                Frame::Finished {
                    r,
                    result: json!({ "verdict": { "Infra": "setup" } }),
                },
                102,
            );
            let end = stored(&q, &fetch_id())
                .await
                .phase
                .ended()
                .cloned()
                .expect("ended");
            assert_eq!(
                end.failure,
                Some(Failure::Infra {
                    class: "setup".into(),
                    detail: "setup".into()
                }),
                "{end:?}"
            );
        })
    })
    .unwrap();
}

// [D] pure (D2, Review focus 2): a job on a runner whose link is lost is detached in the store with the time it was lost,
// and when the grace ends with no word it ends `runner-lost`. (The row's `unreachable` mark is read from this phase by
// `exec::tests::job_ends::a_detached_job_row_says_its_runner_is_unreachable`.)
#[test]
fn a_detached_runner_job_is_detached_in_the_store_and_ends_runner_lost() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            fetch_on_r1(&q);
            lost(&q, "r1", 110);
            let j = stored(&q, &fetch_id()).await;
            assert!(
                matches!(&j.phase, Phase::Detached { runner, since: 110, .. } if runner == "r1"),
                "{:?}",
                j.phase
            );
            // case B: nothing within the grace
            q.tick(110 + 601);
            let j = stored(&q, &fetch_id()).await;
            let end = j
                .phase
                .ended()
                .cloned()
                .unwrap_or_else(|| panic!("it ended after the grace: {:?}", j.phase));
            assert_eq!(
                end_reason(&end),
                EndReason::RunnerLost {
                    runner: "r1".into()
                }
            );
        })
    })
    .unwrap();
}

// [D] pure (D2): the jobs store's cursor names the store, and moves with each commit
#[test]
fn jobs_status_carries_the_jobs_cursor() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let first = q.jobs_cursor().await.unwrap();
            assert_eq!(first.store, straumr::StoreId::from("jobs"));
            fetch_on_r1(&q);
            let next = q.jobs_cursor().await.unwrap();
            assert!(next.version > first.version, "{first:?} then {next:?}");
            assert_eq!(next.instance_id, first.instance_id);
        })
    })
    .unwrap();
}
