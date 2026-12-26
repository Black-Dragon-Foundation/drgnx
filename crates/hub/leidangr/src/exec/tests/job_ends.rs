//! One job list, and every job readable (jobs panel, D1 and D2): the rows are the job store's, an ended job is never
//! listed as running, and an input job (an artifact's build) has a row, a log and an end like any other.
//!
//! test-pattern: [D] pure: a runner over a temporary folder; the store's end is made by hand, the job layer's record is not.

use super::*;
use crate::runners::attempts::{Attempt, AttemptState};
use crate::runners::job::{Failure, Phase};
use runstav::methods::runners::EndReason;

/// A task's job that did not run because its tree does not compile is no evidence: it is no red of its own. A job that a
/// person stopped is still the task's `red`.
#[test]
fn a_job_not_run_because_the_tree_does_not_compile_is_no_evidence() {
    saman::entry(|b2| {
        saman::block_on_current(async move {
            use crate::runners::job::phase::By;
            let d = tempfile::tempdir().unwrap();
            let w = d.path().join("w");
            repo_with_a_commit(b2, &w);
            let r = open(b2, d.path());
            let first = spec(Starter::User, &w, "sleep 60", Duration::from_secs(60));
            let first = r.start(first).await.unwrap();
            let mut kinds = vec![];
            for person in [true, false] {
                // it waits for the first job, so its stop ends it at once
                let mut s = spec(Starter::User, &w, "true", Duration::from_secs(30));
                s.place.needs = vec![first.clone()];
                let id = r.start(s).await.unwrap();
                if person {
                    r.stop(&id).await.unwrap();
                } else {
                    let inner = r.inner.get().unwrap();
                    let by = By::DoesNotCompile {
                        stage: "clippy".into(),
                        job: "x1".into(),
                    };
                    let now = crate::clock::wall_secs() as u64;
                    inner.queue.stop_by_hub_on_owner(&id, by, now).unwrap();
                    // the owner's next pass gives the end to the job layer, which records it
                    inner.pump();
                }
                assert_eq!(ended(&r, &id).await.status, ExecStatus::Stopped);
                let ev = crate::exec::ends::of_job(&r, &id, "task:J#1")
                    .await
                    .unwrap();
                kinds.push(ev.map(|e| e.kind));
            }
            assert_eq!(kinds, [Some("red".to_string()), None]);
            r.stop(&first).await.unwrap();
        })
    })
    .unwrap();
}

/// A job that runs `sleep` for the test, ended in the store with VERDICT and its record not written (the job layer's
/// `finish` is held off): what a hub that stopped between the store's end and its record leaves.
async fn ended_unrecorded(r: &Runner, d: &Path, verdict: forseti::Verdict) -> String {
    let id = r
        .start(spec(Starter::User, d, "sleep 30", Duration::from_secs(30)))
        .await
        .unwrap();
    let inner = r.inner.get().unwrap().clone();
    // nothing records the end while the id is marked
    saman::lock(&inner.finishing).insert(id.clone());
    let q = r.queue().unwrap();
    q.ended(
        &id,
        crate::runners::queue::Exited::new(verdict, 1.0),
        now() as u64,
    )
    .await
    .unwrap();
    q.release(&id).await.unwrap();
    id
}

/// [D] (D2, the spec's red) A job the store ended is never a running row, whether or not the job layer recorded its end:
/// the list takes its status from the store's phase, and `get` says how it ended.
#[test]
fn ghost_rows_do_not_survive_a_hub_restart() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let d = tempfile::tempdir().unwrap();
            let r = open(b, d.path());
            let id = ended_unrecorded(&r, d.path(), forseti::Verdict::Red).await;
            let running = r.list(None, true).await.unwrap();
            assert!(
                running.iter().all(|row| row.id != id),
                "the ended job is no running row: {running:?}"
            );
            let row = r.get(&id).await.unwrap().expect("the job");
            assert!(
                !matches!(row.status, ExecStatus::Running | ExecStatus::Queued),
                "{row:?}"
            );
            assert!(
                matches!(row.end_reason, Some(EndReason::StepFailed { .. })),
                "{row:?}"
            );
        })
    })
    .unwrap();
}

/// [D] (the artifact job of 2026-12-11) The user's stop of a job the queue made itself is taken when its runner holds it
/// (the phase is `stopping`: the end follows through the link, or at the stop wait), as when it ended at once; a job the
/// store refuses says the store's own reason, not "no job" for a job the list shows.
#[test]
fn the_stop_of_a_queue_made_job_a_runner_holds_is_taken() {
    use crate::exec::finish::queue_stop_answer;
    use crate::runners::job::{Site, Stop};
    let stopping = Phase::Stopping {
        stop: Stop {
            by: "you".into(),
            at: 5,
        },
        site: Site::Runner("r1".into()),
        attempt: 1,
        since: 5,
    };
    let row = queue_stop_answer("xin", Ok(stopping)).expect("the stop is taken");
    assert_eq!(row.id, "xin");
    let e = queue_stop_answer(
        "xin",
        Err(villa::Error::invalid("job xin has ended: cancelled")),
    )
    .expect_err("an ended job is refused");
    assert!(e.message.contains("has ended"), "{}", e.message);
}

/// [D] (a dead part shows a state) The list is the job store's. Runners that never opened run nothing, so the list is
/// empty and true; runners whose queue did not open, or whose store cannot be read, answer an error that names why, never
/// an empty list that says "no jobs", and the tree-busy question counts jobs it cannot read as busy.
#[test]
fn a_list_the_store_cannot_give_is_an_error_not_no_jobs() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let never = Runner::default();
            assert!(
                never.list(None, false).await.unwrap().is_empty(),
                "nothing ever ran"
            );
            // the queue does not open: a folder where the store's file belongs
            let d = tempfile::tempdir().unwrap();
            eitri::fs::create_dir_async(d.path().join("jobs.db"))
                .await
                .unwrap();
            let down = open(b, d.path());
            let e = down
                .list(None, false)
                .await
                .expect_err("the runners are down");
            assert!(e.message.contains("the jobs are down"), "{}", e.message);
            assert!(e.message.contains("the job store"), "{}", e.message);
            assert!(
                down.busy_in(d.path()).await,
                "jobs that cannot be read are not shown absent"
            );
        })
    })
    .unwrap();
}

/// Every way to ask R's runners is refused with a text that holds each of WORDS.
async fn each_refusal_says(r: &Runner, words: &[&str]) {
    let to = crate::runners::queue::Machine::Local;
    let said = [
        ("down", r.down().unwrap_or("nothing").to_string()),
        (
            "inner",
            r.inner().err().expect("inner is refused").message.clone(),
        ),
        (
            "list",
            r.list(None, false).await.expect_err("list").message.clone(),
        ),
        (
            "stop",
            r.stop("x1").await.expect_err("stop").message.clone(),
        ),
        ("pause", text(r.pause_job("x1", "user").await)),
        ("resume", text(r.resume_job("x1").await)),
        ("force", text(r.force_job("x1", "user").await)),
        ("move", text(r.move_job("x1", to.clone(), "user").await)),
        ("prefer", text(r.prefer("s1", to).await)),
    ];
    for (what, text) in &said {
        for word in words {
            assert!(text.contains(word), "{what}: {word:?} is not in {text:?}");
        }
    }
}

/// The words of the error R must be.
fn text<T>(r: villa::Result<T>) -> String {
    r.err().map_or("no error".into(), |e| e.message().into())
}

/// [D] (a dead part shows a state) A store that does not open: every call says why, none says only "not open yet".
#[test]
fn each_call_says_why_the_store_did_not_open() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let d = tempfile::tempdir().unwrap();
            eitri::fs::create_dir_async(d.path().join("jobs.db"))
                .await
                .unwrap();
            let r = open(b, d.path());
            each_refusal_says(&r, &["the job store at"]).await;
        })
    })
    .unwrap();
}

/// [D] (a dead part shows a state) The store's file is moved away while the runners are open: the write that finds it is
/// refused with the reason and the commands that help, and so is every call after it.
#[test]
fn each_call_says_why_the_store_ended() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let d = tempfile::tempdir().unwrap();
            let r = open(b, d.path());
            let q = r.queue().expect("the runners are open");
            stund::real::timeout(Duration::from_secs(10), r.restored())
                .await
                .expect("the restore ends");
            eitri::rename_file(b, &d.path().join("jobs.db"), &d.path().join("moved.db")).unwrap();
            let project = forseti::ProjectId::from("p");
            let asked = q.set_allow(&project, "host", "make-docs", true);
            let e = stund::real::timeout(Duration::from_secs(10), asked)
                .await
                .expect("the write is answered")
                .expect_err("nothing is written");
            let words = ["jobs.db", "moved", "drgnx stop", "drgnx ensure"];
            for word in words {
                assert!(e.message().contains(word), "{word:?} is not in {e:?}");
            }
            each_refusal_says(&r, &words).await;
        })
    })
    .unwrap();
}

/// [D] (a dead part shows a state) The queue's owner is gone while the runners are open: the list is an error naming
/// the store, not an empty list.
#[test]
fn a_list_over_a_stopped_queue_is_an_error() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let d = tempfile::tempdir().unwrap();
            let r = open(b, d.path());
            // the owner's end blocks: off the runtime, as the hub's stop tree calls it
            let r = blocking(b, move |b2| {
                assert!(r.shutdown_queue(b2).is_some(), "the owner ended");
                r
            });
            let e = stund::real::timeout(Duration::from_secs(30), r.list(None, false))
                .await
                .expect("the list answers")
                .expect_err("the store cannot be read");
            assert!(
                e.message.contains("the job store could not be read"),
                "{}",
                e.message
            );
        })
    })
    .unwrap();
}

/// [D] (D2) The start settles what the last hub left: every job the store ended whose folder has no record gets its
/// record from `finish_unrecorded`, and a second call has nothing to do.
#[test]
fn ended_jobs_never_list_as_running_after_a_restart() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let d = tempfile::tempdir().unwrap();
            let r = open(b, d.path());
            let id = ended_unrecorded(&r, d.path(), forseti::Verdict::Pass).await;
            let inner = r.inner.get().unwrap().clone();
            saman::lock(&inner.finishing).remove(&id);
            let record = inner.dir(&id).join(RECORDED);
            assert!(!eitri::fs::present_async(&record).await, "no record yet");
            assert_eq!(inner.finish_unrecorded().await, 1);
            assert!(
                eitri::fs::present_async(&record).await,
                "the job layer recorded the end"
            );
            assert_eq!(inner.finish_unrecorded().await, 0, "a second call");
            let row = r.get(&id).await.unwrap().expect("the job");
            assert_eq!(row.status, ExecStatus::Done, "{row:?}");
            assert!(row.summary.is_some(), "the record gave its summary");
        })
    })
    .unwrap();
}

/// [D] (the restart row of 2026-12-11: the supervisor's `dead-wait` held a session whose job had just ended, and the job's
/// wake queued behind that hold for good) A job whose process is gone, and whose end the job layer is recording, is not a
/// dead wait; one that nothing records is.
#[test]
fn a_job_whose_end_is_being_recorded_is_not_a_dead_wait() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let d = tempfile::tempdir().unwrap();
            let r = open(b, d.path());
            let id = r
                .start(spec(
                    Starter::User,
                    d.path(),
                    "sleep 30",
                    Duration::from_secs(30),
                ))
                .await
                .unwrap();
            let inner = r.inner.get().unwrap().clone();
            let pid = inner
                .meta(&id)
                .await
                .unwrap()
                .unwrap()
                .pid
                .expect("a process");
            assert!(!r.process_gone(&id).await.unwrap(), "its process runs");
            // the end is being recorded (the job layer's `finish` holds the id), then the process ends
            saman::lock(&inner.finishing).insert(id.clone());
            draugr::kill_group(pid, Duration::from_secs(5), &draugr::RealSignaller).await;
            assert!(
                !r.process_gone(&id).await.unwrap(),
                "its end is being recorded: the process is gone, the job is not lost"
            );
            // the job's own watch sees the process end and returns (its record is held off by the mark): the order is the
            // watch's end, never a guess at when it comes (a watch still alive reads as "not lost")
            stund::real::timeout(Duration::from_secs(30), inner.watch_returned(&id))
                .await
                .expect("the watch returned");
            // nothing records it and nothing watches it: lost
            saman::lock(&inner.finishing).remove(&id);
            assert!(
                r.process_gone(&id).await.unwrap(),
                "nothing records its end"
            );
        })
    })
    .unwrap();
}

/// [D] (D1) An input job (a fetch artifact's download that failed on a runner) has a row of kind `input` naming the
/// artifact, its log reads, and `job_end` gives the typed reason with the last lines of the log.
#[test]
fn an_input_job_is_readable_after_it_failed() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let d = tempfile::tempdir().unwrap();
            let r = open(b, d.path());
            let q = r.queue().unwrap();
            let mut spec = crate::runners::queue::blank_spec("xin1");
            spec.derived.hosts = vec!["github.com:443".into()];
            spec.derived.build = Some(forseti::ArtifactBuild {
                kind: "fetch".into(),
                key: forseti::ArtifactKey("f".repeat(64)),
                name: "deny-data".into(),
                steps: vec![],
                keep: None,
                image: None,
            });
            q.submit_on_owner(
                crate::runners::queue::Submit {
                    id: "xin1".into(),
                    session: None,
                    own: forseti::Priority::P3,
                    spec,
                    place: Default::default(),
                    pending: None,
                    inputs: None,
                },
                now() as u64,
            );
            let dir = r.inner.get().unwrap().dir("xin1");
            eitri::fs::create_dir_all_async(&dir).await.unwrap();
            eitri::fs::write_async(dir.join("log"), "start\ncurl: (6) could not resolve host\n")
                .await
                .unwrap();
            let failure = Failure::Fetch {
                hosts: vec!["github.com:443".into()],
                step: 1,
                steps: 1,
                exit: Some(6),
                tail: vec!["curl: (6) could not resolve host".into()],
            };
            q.ended_on_runner_with(
                "xin1",
                "r1",
                forseti::Verdict::Red,
                Some(failure),
                now() as u64,
            );
            let row = r
                .get("xin1")
                .await
                .unwrap()
                .expect("an input job has a row");
            assert_eq!(row.kind, ExecKind::Input, "{row:?}");
            assert_eq!(row.artifact.as_deref(), Some("deny-data"), "{row:?}");
            assert!(
                !matches!(row.status, ExecStatus::Running | ExecStatus::Queued),
                "{row:?}"
            );
            assert_eq!(
                row.end_reason,
                Some(EndReason::FetchFailed {
                    hosts: vec!["github.com:443".into()],
                    step: 1,
                    steps: 1,
                    exit: Some(6),
                })
            );
            assert_eq!(
                r.log_tail(b, "xin1", 4096).last().map(String::as_str),
                Some("curl: (6) could not resolve host")
            );
            let end = r.job_end("xin1").await.expect("its end");
            assert_eq!(
                end.log_tail.last().map(String::as_str),
                Some("curl: (6) could not resolve host")
            );
            assert!(
                matches!(end.reason, EndReason::FetchFailed { .. }),
                "{end:?}"
            );
        })
    })
    .unwrap();
}

/// [D] (D2) A job whose runner is not heard (detached) says so on its row, with the runner and since when; any other
/// phase says nothing.
#[test]
fn a_detached_job_row_says_its_runner_is_unreachable() {
    let mut j = crate::runners::job::testkit::job("xa", &[]);
    j.phase = Phase::Detached {
        runner: "r1".into(),
        attempt: 1,
        since: 300,
        kept: None,
    };
    assert_eq!(
        queued::unreachable_of(&j),
        Some(runstav::methods::exec::Unreachable {
            runner: "r1".into(),
            since: 300
        })
    );
    j.phase = Phase::Running {
        site: crate::runners::job::Site::Runner("r1".into()),
        attempt: 1,
    };
    assert_eq!(queued::unreachable_of(&j), None);
}

/// [D] (D2) The row the runner gives for a job in the store's Detached phase carries the mark and still says running: a
/// hub that started again over a store whose job lost its runner lists the job with `unreachable`, not as a ghost and not
/// as ended (the grace has not ended: no runner is configured here to list it again).
#[test]
fn the_row_of_a_detached_job_carries_the_unreachable_mark() {
    saman::entry(|b| {
        use crate::runners::job::{Event, Site, testkit};
        saman::block_on_current(async move {
            let d = tempfile::tempdir().unwrap();
            {
                let mut s = testkit::store(b, d.path());
                let mut j = testkit::job("xin", &[]);
                j.kind = crate::runners::job::Kind::Build;
                s.submit(j, &testkit::ctx(100)).unwrap();
                s.apply(
                    "xin",
                    testkit::placed(Site::Runner("r1".into()), 1, 101),
                    &testkit::ctx(101),
                )
                .unwrap();
                // the link is lost at 300, and the grace of the attempt goes on
                s.apply("xin", Event::LinkLost { runs_on: true }, &testkit::ctx(300))
                    .unwrap();
                let attempt = Attempt {
                    runner: "r1".into(),
                    nonce: hofr::Nonce([1; 16]),
                    state: AttemptState::Detached {
                        since: 300,
                        grace_until: 900,
                    },
                    grace_s: 600,
                    log_offset: 0,
                    box_s: 0,
                    held: false,
                    why: None,
                    heard: 0,
                    asked: None,
                    stop: None,
                };
                s.put_attempts("xin", &[(1, attempt)]).unwrap();
            }
            let r = open(b, d.path());
            let row = r.get("xin").await.unwrap().expect("the job");
            assert_eq!(row.status, ExecStatus::Running, "{row:?}");
            assert_eq!(
                row.unreachable,
                Some(runstav::methods::exec::Unreachable {
                    runner: "r1".into(),
                    since: 300
                }),
                "{row:?}"
            );
        })
    })
    .unwrap();
}
