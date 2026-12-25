//! Which attempts the hub stops when their runner is heard from again: only one that is `requeued` in the attempt's own
//! record, whose rows the next attempt reruns. An attempt number that a refused offer used is used again by the next
//! offer, so nothing beside the record may say it. test-pattern: [D] pure, the queue fed by hand.

use super::*;
use hofr::{AttemptInfo, AttemptState};

pub(super) type Heard = tokio::io::Lines<tokio::io::BufReader<tokio::io::DuplexStream>>;

/// Job x1 of three listed rows, whose command takes the rows still to run.
pub(super) fn rows_job() -> Submit {
    let mut s = job("x1", Priority::P3, 64);
    s.spec.command = vec!["run".into(), ROWS.into()];
    s.place.suite = Some(Suite {
        parser: "tap".into(),
        dialect: Some("args:{name}".into()),
        listed: ["t1", "t2", "t3"].map(String::from).to_vec(),
        classes: Default::default(),
    });
    s
}

/// Runner NAME up at NOW, its hello listing ATTEMPTS as running: the frames it is sent, and the end it would answer on.
pub(super) fn up_heard(
    q: &Arc<Queue>,
    name: &str,
    attempts: &[&JobRef],
    now: u64,
) -> (Heard, tokio::io::DuplexStream) {
    let link = add_heard(q, name);
    frame(
        q,
        name,
        Frame::HelloOk {
            version: PROTO_VERSION,
            bundle: String::new(),
            hub_id: "h".into(),
            runner_id: String::new(),
            boot_id: String::new(),
            linger: true,
            attempts: attempts
                .iter()
                .map(|r| AttemptInfo {
                    r: (*r).clone(),
                    state: AttemptState::Running,
                    log_offset: 0,
                    frozen: None,
                })
                .collect(),
            missing: vec![],
            ceiling_mib: 0,
        },
        now,
    );
    settle_room(q, name, 8000, now);
    link
}

/// RUNNER refuses R at NOW, as its output folder waits for a merge; the hub has read the attempt's log after it.
fn refused(b: &saman::Blocking, q: &Queue, runner: &str, r: &JobRef, now: u64) -> Vec<Outcome> {
    let mut outs = q.take_out().expect("the queue's output");
    let reason = forseti::WaitReason::MergeWaiting {
        output: "target".into(),
        folders: vec!["output:p/private/author/t/target/o1".into()],
    };
    let mut out = frame(
        q,
        runner,
        Frame::Refuse {
            r: r.clone(),
            why: format!("{reason:?}"),
            reason: Some(reason),
        },
        now,
    );
    q.settle(b);
    while let Ok(o) = outs.try_recv() {
        out.extend(o.fx.outcomes);
    }
    out
}

/// Job x1's attempt on RUNNER, placed, admitted and started at NOW.
pub(super) fn runs_on(q: &Queue, runner: &str, now: u64) -> JobRef {
    assert_eq!(
        placed(q, now).as_deref(),
        Some(runner),
        "x1's place at {now}"
    );
    let r = current(q, "x1");
    admitted(q, runner, &r, 64, now);
    started(q, runner, &r, now);
    r
}

/// The attempts the `cancel` frames on LINES name, up to a mark sent now. A frame about a job waits for the ack of the
/// store's writer and the mark does not: the queue settles first, or the mark could pass a `cancel`.
async fn cancelled(
    b: &saman::Blocking,
    q: &Queue,
    runner: &str,
    lines: &mut Heard,
    mark: u64,
) -> Vec<u64> {
    q.settle(b);
    super::disk_pins::frames_heard(q, runner, lines, mark, "cancel")
        .await
        .iter()
        .map(|f| f["r"]["attempt"].as_u64().expect("the attempt of a cancel"))
        .collect()
}

// [D] (the two test runs of 2026-12-23, ended by a signal 9 at the first hello after the laptop slept): a job is refused
// for a merge, offered again with the same attempt number, and runs; its link is lost and comes back in its grace. The
// attempt runs on: no `cancel`, and the job ends with its own result
#[test]
fn a_refused_offer_marks_no_stop_for_the_attempt_that_takes_its_number() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (_heard, _answer) = up_heard(&q, "r1", &[], 100);
            q.submit_on_owner(rows_job(), 100);
            assert_eq!(placed(&q, 100).as_deref(), Some("r1"));
            let first = current(&q, "x1");
            refused(b, &q, "r1", &first, 101);
            frame(
                &q,
                "r1",
                Frame::OutputsFree {
                    folders: vec!["output:p/private/author/t/target/o1".into()],
                },
                102,
            );
            pull_now(&q, "r1", 103);
            let r = runs_on(&q, "r1", 103);
            assert_eq!(r.attempt, first.attempt, "a refused offer was no start");
            assert_ne!(r.nonce, first.nonce, "another offer");
            lost(&q, "r1", 110);
            let (mut heard, _answer) = up_heard(&q, "r1", &[&r], 120);
            assert_eq!(
                cancelled(b, &q,"r1", &mut heard, 1).await,
                Vec::<u64>::new(),
                "the running attempt was told to stop"
            );
            let out = frame(
                &q,
                "r1",
                Frame::Finished {
                    r,
                    result: json!({ "verdict": "Pass" }),
                },
                130,
            );
            assert!(
                matches!(&out[..], [Outcome::Done { id, result, .. }] if id == "x1" && result["verdict"] == "Pass"),
                "{out:?}"
            );
        })
    })
    .unwrap();
}

// [D] a refused offer that goes to another runner with the same number: the first runner's hello stops nothing, also
// when it still lists the offer it refused
#[test]
fn the_hello_of_a_runner_that_refused_stops_no_attempt_on_another() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (_h1, _a1) = up_heard(&q, "r1", &[], 100);
            q.submit_on_owner(rows_job(), 100);
            assert_eq!(placed(&q, 100).as_deref(), Some("r1"));
            let first = current(&q, "x1");
            refused(b, &q, "r1", &first, 101);
            let (mut h2, _a2) = up_heard(&q, "r2", &[], 102);
            let r = runs_on(&q, "r2", 103);
            assert_eq!(r.attempt, first.attempt);
            lost(&q, "r1", 110);
            let (mut h1, _a1) = up_heard(&q, "r1", &[&first], 120);
            assert_eq!(cancelled(b, &q, "r1", &mut h1, 1).await, Vec::<u64>::new());
            assert_eq!(cancelled(b, &q, "r2", &mut h2, 2).await, Vec::<u64>::new());
            // r2's own link comes back too: its attempt runs on
            lost(&q, "r2", 121);
            let (mut h2, _a2) = up_heard(&q, "r2", &[&r], 122);
            assert_eq!(
                cancelled(b, &q, "r2", &mut h2, 3).await,
                Vec::<u64>::new(),
                "the running attempt was told to stop"
            );
        })
    })
    .unwrap();
}

/// Job x1 runs as attempt 1 on r1, whose link is lost past its grace: the job is back in the queue. Attempt 1.
async fn lost_past_grace(b: &saman::Blocking, q: &TestQueue) -> JobRef {
    let (_heard, _answer) = up_heard(q, "r1", &[], 100);
    q.submit_on_owner(rows_job(), 100);
    let r = runs_on(q, "r1", 100);
    lost(q, "r1", 110);
    q.tick(711);
    q.settle(b);
    r
}

// [D] an attempt that is really late (its job went back to the queue, and the next attempt reruns its rows) is stopped
// when its runner is heard from again, and at each hello that still lists it
#[test]
fn a_late_attempt_is_stopped_at_each_hello_that_lists_it() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let r = lost_past_grace(b, &q).await;
            for (at, mark) in [(720, 1), (740, 2)] {
                let (mut heard, _answer) = up_heard(&q, "r1", &[&r], at);
                assert_eq!(
                    cancelled(b, &q, "r1", &mut heard, mark).await,
                    [u64::from(r.attempt)],
                    "at {at}"
                );
                lost(&q, "r1", at + 5);
            }
        })
    })
    .unwrap();
}

// [D] the same with a restart of the hub between the requeue and the hello: the record in the store says it
#[test]
fn a_late_attempt_is_stopped_after_a_restart_of_the_hub() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let r = lost_past_grace(b, &q).await;
            assert!(q.end(b).is_some(), "the queue gave its file's end");
            let (q, _rx) = test_queue_unrestored(b, dir.path(), None, true);
            let alive = ["xbusy".to_string()].into_iter().collect();
            assert!(super::super::hand::block(q.restore_owned(Kept::default(), alive)).is_ok());
            let (mut heard, _answer) = up_heard(&q, "r1", &[&r], 720);
            assert_eq!(
                cancelled(b, &q, "r1", &mut heard, 1).await,
                [u64::from(r.attempt)]
            );
        })
    })
    .unwrap();
}

/// Job S runs as attempt 1 on r1, whose link is lost past its grace, then as attempt 2 on r2, where it passes: the job has
/// ended, and r1 was not heard from. Attempt 1.
pub(super) async fn ended_on_r2(b: &saman::Blocking, q: &TestQueue, s: Submit) -> JobRef {
    let (_h1, _a1) = up_heard(q, "r1", &[], 100);
    q.submit_on_owner(s, 100);
    let r = runs_on(q, "r1", 100);
    lost(q, "r1", 110);
    q.tick(711);
    q.settle(b);
    let (_h2, _a2) = up_heard(q, "r2", &[], 712);
    let second = runs_on(q, "r2", 713);
    let result = json!({ "verdict": "Pass" });
    let out = frame(q, "r2", Frame::Finished { r: second, result }, 717);
    assert!(
        matches!(&out[..], [Outcome::Done { id, .. }] if id == "x1"),
        "x1 did not end: {out:?}"
    );
    q.settle(b);
    r
}

// [D] (the fleet row `a_dropped_link_at_row_150_of_240_reruns_only_the_rest`, 2026-12-23): the job ended on r2 before r1 is
// heard from. Its attempt 1 still runs there for a result nobody uses: r1's hello stops it, with one `cancel`, and once
// the attempt ended there is nothing to stop
#[test]
fn a_late_attempt_is_stopped_after_its_job_has_ended() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let r = ended_on_r2(b, &q, rows_job()).await;
            let (mut heard, _answer) = up_heard(&q, "r1", &[&r], 720);
            assert_eq!(
                cancelled(b, &q, "r1", &mut heard, 1).await,
                [u64::from(r.attempt)],
                "the late attempt of an ended job runs on"
            );
            let result = json!({ "verdict": "Cancelled" });
            let out = frame(&q, "r1", Frame::Finished { r, result }, 721);
            assert!(
                matches!(&out[..], [Outcome::Late { id, attempt: 1, .. }] if id == "x1"),
                "{out:?}"
            );
            lost(&q, "r1", 725);
            let (mut heard, _answer) = up_heard(&q, "r1", &[], 730);
            assert_eq!(
                cancelled(b, &q, "r1", &mut heard, 2).await,
                Vec::<u64>::new()
            );
        })
    })
    .unwrap();
}

// [D] the hub starts again between the job's end on r2 and r1's hello: the store's row of attempt 1 comes back too, so the
// first hello stops it. Without the row the hub's list does not name the attempt, and it runs until r1's own limit
#[test]
fn a_late_attempt_of_an_ended_job_is_stopped_after_a_restart_of_the_hub() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let r = ended_on_r2(b, &q, rows_job()).await;
            assert!(q.end(b).is_some(), "the queue gave its file's end");
            let (q, _rx) = test_queue_unrestored(b, dir.path(), None, true);
            let alive = ["xbusy".to_string()].into_iter().collect();
            assert!(super::super::hand::block(q.restore_owned(Kept::default(), alive)).is_ok());
            let kept: Vec<(u32, &str)> = q.core(|st| {
                st.attempts
                    .of("x1")
                    .iter()
                    .map(|(n, a)| (*n, a.state.word()))
                    .collect()
            });
            assert_eq!(kept, [(1, "requeued")], "only the late attempt comes back");
            let (mut heard, _answer) = up_heard(&q, "r1", &[&r], 720);
            assert_eq!(
                cancelled(b, &q, "r1", &mut heard, 1).await,
                [u64::from(r.attempt)]
            );
        })
    })
    .unwrap();
}

// [D] the user stops the job while it waits in the queue after attempt 1's loss: r1's hello stops that attempt
#[test]
fn a_late_attempt_is_stopped_after_the_user_stopped_its_job() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let r = lost_past_grace(b, &q).await;
            let phase = q.stop("x1", "you", 712).await.unwrap();
            assert!(phase.ended().is_some(), "x1 did not end: {phase:?}");
            let (mut heard, _answer) = up_heard(&q, "r1", &[&r], 720);
            assert_eq!(
                cancelled(b, &q, "r1", &mut heard, 1).await,
                [u64::from(r.attempt)]
            );
        })
    })
    .unwrap();
}

// [D] the ended job's record is pruned before r1 is heard from: nothing can use the attempt, so r1's hello stops it and the
// hub forgets it. With no attach r1 sends no result, so the next hello's list, which does not name the attempt, is what
// lets its folder go there
#[test]
fn a_late_attempt_is_stopped_after_its_jobs_record_was_pruned() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let r = ended_on_r2(b, &q, rows_job()).await;
            q.core(|st| st.store.prune(1000).unwrap());
            q.settle(b);
            assert!(q.core(|st| st.store.get("x1").is_none()), "x1 is pruned");
            let (mut heard, _answer) = up_heard(&q, "r1", &[&r], 720);
            assert_eq!(
                cancelled(b, &q, "r1", &mut heard, 1).await,
                [u64::from(r.attempt)]
            );
            lost(&q, "r1", 725);
            let (mut heard, _answer) = up_heard(&q, "r1", &[&r], 730);
            q.settle(b);
            let named = super::disk_pins::frames_heard(&q, "r1", &mut heard, 2, "named").await;
            assert_eq!(named.len(), 1, "{named:?}");
            assert_eq!(
                named[0]["attempts"],
                json!([]),
                "r1 keeps the attempt's folder for a hub that has no record of its job"
            );
        })
    })
    .unwrap();
}

// [D] a job whose command selects no rows: its late attempt runs on to its end, before the job's end and after it
#[test]
fn a_late_attempt_of_a_job_without_rows_runs_on() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let r = ended_on_r2(b, &q, job("x1", Priority::P3, 64)).await;
            let (mut heard, _answer) = up_heard(&q, "r1", &[&r], 720);
            assert_eq!(
                cancelled(b, &q, "r1", &mut heard, 1).await,
                Vec::<u64>::new()
            );
        })
    })
    .unwrap();
}

// [D] the log of a late attempt of an ended job that has keys: its route still says that the log goes through the redactor
// (the job's end dropped that, so no byte is kept), never as it is into the hub's copy
#[test]
fn the_log_of_a_late_attempt_stays_keyed_after_its_job_has_ended() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let mut s = rows_job();
            s.spec.keys = vec!["TOKEN".into()];
            s.spec.trust = JobTrust::PrivateKeys;
            s.place.keys = vec!["TOKEN".into()];
            let r = ended_on_r2(b, &q, s).await;
            let route = q.routes.find("r1", &r).expect("attempt 1's route");
            assert!(route.late, "attempt 1 is a late one");
            assert!(route.keyed, "its log would be kept with the keys in it");
            // no key is held, and no user is asked for one: the attempt is stopped all the same
            let (mut heard, _answer) = up_heard(&q, "r1", &[&r], 720);
            assert_eq!(
                cancelled(b, &q, "r1", &mut heard, 1).await,
                [u64::from(r.attempt)]
            );
        })
    })
    .unwrap();
}

/// The kinds of the frames about a job on LINES, in order, up to a mark sent now.
pub(super) async fn told(
    b: &saman::Blocking,
    q: &Queue,
    runner: &str,
    lines: &mut Heard,
    mark: u64,
) -> Vec<String> {
    q.settle(b);
    let name = runner.to_string();
    assert!(q.core(move |st| {
        let ping = Frame::Ping { at: mark, ms: 0 };
        st.runners[&name].session.send(ping)
    }));
    let mut kinds = vec![];
    while let Some(line) = lines.next_line().await.unwrap() {
        let Ok(f) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if f["t"] == "ping" && f["at"] == mark {
            return kinds;
        }
        if f["r"]["job"] == "x1" {
            kinds.push(f["t"].as_str().unwrap_or_default().to_string());
        }
    }
    panic!("the link to {runner} ended");
}

// [D] the record of an ended job that has keys is pruned: nothing says any more that the log of its late attempt may hold a
// key, so the hub takes nothing of it in. r1's hello stops the attempt and attaches to no log, the hub's list does not
// name it (its runner lets it go), and a chunk that comes all the same is not in the hub's copy
#[test]
fn the_log_of_a_late_attempt_with_no_record_is_not_taken_in() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let mut s = rows_job();
            s.spec.keys = vec!["TOKEN".into()];
            s.spec.trust = JobTrust::PrivateKeys;
            s.place.keys = vec!["TOKEN".into()];
            let r = ended_on_r2(b, &q, s).await;
            q.core(|st| st.store.prune(1000).unwrap());
            q.settle(b);
            assert!(q.core(|st| st.store.get("x1").is_none()), "x1 is pruned");
            let (mut heard, _answer) = up_heard(&q, "r1", &[&r], 720);
            assert_eq!(told(b, &q, "r1", &mut heard, 1).await, ["cancel"]);
            no_late_log(b, &q, &r);
        })
    })
    .unwrap();
}

// [D] the routes of a job are made again while its record is pruned and r1 is not heard from yet: no record is no word that
// the job has no keys, so a chunk of its late attempt goes through a redactor, and with none it is not kept
#[test]
fn a_route_made_with_no_record_says_that_the_log_may_hold_keys() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let r = ended_on_r2(b, &q, rows_job()).await;
            q.core(|st| st.store.prune(1000).unwrap());
            q.settle(b);
            q.core(|st| st.refresh_routes("x1"));
            assert!(q.routes.find("r1", &r).is_some(), "attempt 1's route");
            no_late_log(b, &q, &r);
        })
    })
    .unwrap();
}

/// A chunk of late attempt R's log from r1 is not taken into the hub's copy.
fn no_late_log(b: &saman::Blocking, q: &Arc<Queue>, r: &JobRef) {
    let wrote = q.route().write_log(b, "r1", r, 0, 0, b"a key in the log\n");
    assert!(wrote.is_none(), "{wrote:?}");
    assert!(
        !eitri::fs::present(b, log_file(&q.exec_root, r, true)),
        "the hub's copy holds a late log with no redaction"
    );
}

/// RUNNER gives a pass for each row of NAMES, as rows of attempt R, at NOW.
fn rows_from(q: &Queue, runner: &str, r: &JobRef, names: &[&str], now: u64) {
    for t in names {
        frame(
            q,
            runner,
            Frame::Row {
                r: r.clone(),
                name: (*t).into(),
                verdict: "pass".into(),
            },
            now,
        );
    }
}

/// The user's trust in runner NAME is TRUST from now on (none: the runner is removed).
pub(super) fn trusted(q: &Queue, name: &str, trust: Option<RunnerTrust>) {
    let name = name.to_string();
    q.core(move |st| match trust {
        Some(t) => st.runners.get_mut(&name).expect("the runner").r.trust = t,
        None => drop(st.runners.remove(&name)),
    });
}

/// The runner a job is labelled `shared` for: the late attempt 1 on r1 gave the row t1, attempt 2 on r2 (the user's own)
/// gives the rows LAST and passes. TRUST: r1's at the end.
async fn label_of(
    b: &saman::Blocking,
    trust: Option<RunnerTrust>,
    last: &[&str],
) -> Option<String> {
    let dir = tempfile::tempdir().unwrap();
    let (q, _rx) = test_queue(b, dir.path(), None, true);
    let r = lost_past_grace(b, &q).await;
    let (_h2, _a2) = up_heard(&q, "r2", &[], 712);
    let second = runs_on(&q, "r2", 713);
    let (_h1, _a1) = up_heard(&q, "r1", &[&r], 714);
    rows_from(&q, "r1", &r, &["t1"], 715);
    rows_from(&q, "r2", &second, last, 716);
    trusted(&q, "r1", trust);
    let result = json!({ "verdict": "Pass" });
    let out = frame(&q, "r2", Frame::Finished { r: second, result }, 717);
    match &out[..] {
        [Outcome::Done { shared, .. }] => shared.clone(),
        _ => panic!("the job did not end: {out:?}"),
    }
}

// [D] the label `shared` keeps a result out of a gate, so it comes from the machines of the rows that count, not from the
// last runner: one row of a shared runner gives it, also of a runner that is gone (its trust cannot be told); a row that a
// later attempt gave again does not count, and the user's own runners give none
#[test]
fn one_row_of_a_shared_runner_labels_the_job() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            use RunnerTrust::{Mine, MyCloud, Shared};
            let rest = ["t2", "t3"];
            let all = ["t1", "t2", "t3"];
            for (trust, last, label, what) in [
                (Some(Mine), &rest[..], None, "the user's own"),
                (Some(MyCloud), &rest[..], None, "the user's cloud"),
                (Some(Shared), &all[..], None, "t1 ran again on r2"),
                (Some(Shared), &rest[..], Some("r1"), "a shared runner"),
                (None, &rest[..], Some("r1"), "a removed runner"),
            ] {
                assert_eq!(label_of(b, trust, last).await.as_deref(), label, "{what}");
            }
        })
    })
    .unwrap();
}

// [D] a refused offer of a job whose rows are all done by then: attempt 1 is late on r1 and gives its last row while
// attempt 2 is offered to r2, which refuses. The job ends from the rows, each with the machine that ran it, and its end
// names the attempt that ran and never the one that was refused
#[test]
fn a_refusal_after_the_late_attempts_last_row_ends_the_job_from_the_rows() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let r = lost_past_grace(b, &q).await;
            let (_h2, _a2) = up_heard(&q, "r2", &[], 712);
            assert_eq!(placed(&q, 713).as_deref(), Some("r2"));
            let second = current(&q, "x1");
            assert_eq!(second.attempt, r.attempt + 1);
            let (_h1, _a1) = up_heard(&q, "r1", &[&r], 714);
            rows_from(&q, "r1", &r, &["t1", "t2", "t3"], 715);
            trusted(&q, "r1", Some(RunnerTrust::Shared));
            let out = refused(b, &q, "r2", &second, 716);
            let [
                Outcome::Done {
                    result,
                    attempt,
                    machine,
                    shared,
                    ..
                },
            ] = &out[..]
            else {
                panic!("the job did not end from its rows: {out:?}");
            };
            assert_eq!(
                (*attempt, machine.as_deref(), shared.as_deref()),
                (r.attempt, Some("r1"), Some("r1")),
                "the end is of the attempt that ran, and says that its runner is shared"
            );
            let j = q.job("x1").await.unwrap().expect("the job is in the store");
            assert!(
                matches!(
                    j.phase.ended().map(|e| &e.how),
                    Some(crate::runners::job::How::Ran(crate::runners::job::Site::Runner(m))) if m == "r1"
                ),
                "{:?}",
                j.phase
            );
            assert_eq!(result["verdict"], "Pass", "{result}");
            let ran_on: Vec<_> = result["rows"]
                .as_array()
                .expect("the rows")
                .iter()
                .map(|x| x["machine"].as_str().unwrap_or_default().to_string())
                .collect();
            assert_eq!(ran_on, ["r1", "r1", "r1"], "{result}");
        })
    })
    .unwrap();
}

// [D] the command never runs two times: a runner starts an attempt only at the hub's `start`. An offer that a hello did
// not list went back to the queue; its admission that comes later gets no `start`, and the next attempt's gets one
#[test]
fn a_late_admission_gets_no_start() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (_first_link, _first_answer) = up_heard(&q, "r1", &[], 100);
            q.submit_on_owner(rows_job(), 100);
            assert_eq!(placed(&q, 100).as_deref(), Some("r1"));
            let first = current(&q, "x1");
            lost(&q, "r1", 110);
            let (mut heard, _answer) = up_heard(&q, "r1", &[], 120);
            // the job selects rows: it goes back to the queue only after the file thread has read the lost attempt's log
            q.settle(b);
            let again = placed(&q, 121);
            assert_eq!(again.as_deref(), Some("r1"), "{:?}", q.row_on_owner("x1"));
            let second = current(&q, "x1");
            assert_eq!(
                second.attempt,
                first.attempt + 1,
                "the offer was not listed"
            );
            admitted(&q, "r1", &first, 64, 122);
            admitted(&q, "r1", &second, 64, 123);
            q.settle(b);
            let starts: Vec<u64> = super::disk_pins::frames_heard(&q, "r1", &mut heard, 1, "start")
                .await
                .iter()
                .map(|f| f["r"]["attempt"].as_u64().expect("the attempt of a start"))
                .collect();
            assert_eq!(starts, [u64::from(second.attempt)]);
        })
    })
    .unwrap();
}

// [D] a restart does not leave a job on a dead attempt: the hub ends between the hello that does not list the attempt and
// the file thread's read of its log, so the store holds the attempt `requeued` and the job on its runner. After the
// restart the job goes back to the queue and is placed again
#[test]
fn a_restart_before_the_requeue_of_a_rows_job_places_it_again() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let after = tempfile::tempdir().unwrap();
            {
                let (q, _rx) = test_queue(b, dir.path(), None, true);
                let (_first_link, _first_answer) = up_heard(&q, "r1", &[], 100);
                q.submit_on_owner(rows_job(), 100);
                assert_eq!(placed(&q, 100).as_deref(), Some("r1"));
                lost(&q, "r1", 110);
                // the file thread waits, so the log of the lost attempt is not read before the store is copied
                let (go, wait) = std::sync::mpsc::channel::<()>();
                q.files.run(Box::new(move |b| {
                    saman::recv_timeout(b, &wait, std::time::Duration::from_secs(20))
                        .expect("the test's word to the file thread");
                }));
                let (_heard, _answer) = add_heard(&q, "r1");
                let hello = Frame::HelloOk {
                    version: PROTO_VERSION,
                    bundle: String::new(),
                    hub_id: "h".into(),
                    runner_id: String::new(),
                    boot_id: String::new(),
                    linger: true,
                    attempts: vec![],
                    missing: vec![],
                    ceiling_mib: 0,
                };
                let link = link_of(&q, "r1");
                q.sync_clock(120);
                q.mail.tell(Msg::Link(Box::new(LinkEvent::Frame {
                    runner: "r1".into(),
                    link,
                    frame: hello,
                })));
                q.hand(|b, _, st| {
                    st.store
                        .flush(b, forseti::sizing::StoreBounds::default().ask_bound())
                });
                for file in ["jobs.db", "jobs.db-wal"] {
                    eitri::fs::copy(b, dir.path().join(file), after.path().join(file)).unwrap();
                }
                go.send(()).unwrap();
            }
            let (q, _rx) = test_queue_unrestored(b, after.path(), None, false);
            // the job that holds this machine's one slot lives on, so the job under test goes to the runner again
            let alive = std::iter::once("xbusy".to_string()).collect();
            q.restore_owned(Kept::default(), alive)
                .await
                .expect("the restore");
            let (_link, _answer) = up_heard(&q, "r1", &[], 200);
            q.settle(b);
            let row = {
                q.tick(201);
                q.settle(b);
                q.tick(202);
                q.row_on_owner("x1").expect("the job is in the store")
            };
            assert_eq!(
                (row.machine.as_deref(), row.attempt),
                (Some("r1"), Some(2)),
                "{row:?}"
            );
        })
    })
    .unwrap();
}
