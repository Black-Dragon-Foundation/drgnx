//! The recording of what each attempt did on its machine's disk (`rq_disk`): it decides nothing, and an attempt whose
//! result never comes leaves a row that says so. test-pattern: [D] pure, the queue fed by hand.

use super::busy_hold::{of_project, offered_beside};
use super::*;
use forseti::disk_learn::{self, Rule, Run, Would};
use hofr::{AttemptInfo, AttemptState};

/// The recorded runs on r1.
async fn runs(q: &Queue) -> Vec<Run> {
    // the report reads the file beside the writer: what was sent to it is there first
    q.flush().await;
    q.disk_runs(0)
        .await
        .unwrap()
        .of
        .remove("r1")
        .unwrap_or_default()
}

/// OP on the rows of the recording, by the store's writer.
pub(super) async fn change(q: &Queue, sql: &'static str) {
    q.core(move |st| {
        Queue::persist(
            st,
            Box::new(move |c| {
                c.execute_batch(sql)?;
                Ok(())
            }),
        );
    });
    q.flush().await;
}

/// The attempt of job ID on r1 is admitted and starts at NOW.
fn starts(q: &Queue, id: &str, now: u64) {
    let r = current(q, id);
    admitted(q, "r1", &r, 256, now);
    started(q, "r1", &r, now);
}

/// r1 says hello at NOW and names ATTEMPTS.
fn names(q: &Queue, attempts: Vec<AttemptInfo>, now: u64) {
    let f = Frame::HelloOk {
        version: PROTO_VERSION,
        bundle: String::new(),
        hub_id: "h".into(),
        runner_id: String::new(),
        boot_id: String::new(),
        linger: true,
        attempts,
        missing: vec![],
        ceiling_mib: 0,
    };
    frame(q, "r1", f, now);
}

/// TEST with a queue that has runner r1 and job x1 offered to it, beside a running job for each of HOLDERS.
fn with_x1<F: Future<Output = ()>>(
    holders: &'static [(&'static str, &'static str)],
    test: impl FnOnce(TestQueue) -> F,
) {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            offered_beside(&q, holders, true);
            test(q).await;
        })
    })
    .unwrap();
}

// [D] the report's shadow rule, which looks at each start, names a fourth disk job as one that the rule would hold
#[test]
fn the_shadow_says_wait_for_a_fourth_disk_job() {
    with_x1(&[("x2", "p2"), ("x3", "p3")], |q| async move {
        starts(&q, "x1", 102);
        // a fourth, which the record says ran beside the three: the limit holds a real one before its start
        change(
            &q,
            "insert into rq_disk(job, attempt, machine, priority, started, disk_job, late) \
             values ('x4', 1, 'r1', 3, 103, 1, 0)",
        )
        .await;
        let runs = runs(&q).await;
        // a rule of three, whatever the lowest number is
        let rule = Rule {
            start: 3,
            floor: 3,
            ..Rule::default()
        };
        let shadows = disk_learn::shadows(&runs, &disk_learn::looks(&runs, &rule), &rule);
        let x4 = shadows.iter().find(|s| s.job == "x4").unwrap();
        assert_eq!(
            x4.would,
            Would::Full {
                running: 3,
                limit: 3
            }
        );
    });
}

// [D] the runner's minutes and its read and written MiB are in the row, and its end is the command's
#[test]
fn a_result_gives_the_row_its_facts() {
    with_x1(&[], |q| async move {
        starts(&q, "x1", 102);
        let r = current(&q, "x1");
        let result = json!({
            "verdict": "Pass", "wall_s": 20.0, "io_mib": 1500, "written_mib": 400,
            "disk_minutes": [[120, 18_000, 9_000, 1100, 400, 1600, 0, 0, 0]],
        });
        finished(&q, &r, result);
        let runs = runs(&q).await;
        assert_eq!(runs.len(), 1);
        assert_eq!((runs[0].started, runs[0].ended), (102, Some(122)));
        assert_eq!(runs[0].io_mib, Some((1100, 400)));
        let minutes = runs[0].minutes.as_ref().unwrap();
        assert_eq!((minutes[0].wait_ms, minutes[0].machine_mib), (9_000, 1600));
        assert!(runs[0].has_facts() && !runs[0].by_hand);
    });
}

// [D] a result that no `done` answered comes again: the attempt has one row with its minutes once. One that comes again
// without them (its runner could not keep them) takes nothing away
#[test]
fn a_result_that_comes_again_counts_once() {
    with_x1(&[], |q| async move {
        starts(&q, "x1", 102);
        let r = current(&q, "x1");
        let whole = json!({
            "verdict": "Pass", "wall_s": 20.0, "launched_at": 102, "io_mib": 1500, "written_mib": 400,
            "disk_minutes": [[120, 18_000, 9_000, 1100, 400, 1600, 0, 0, 0]],
        });
        let bare = json!({"verdict": "Pass", "wall_s": 20.0, "io_mib": 1500, "written_mib": 400});
        for (result, now) in [(whole.clone(), 130), (whole, 140), (bare, 150)] {
            let r = r.clone();
            frame(&q, "r1", Frame::Finished { r, result }, now);
            let runs = runs(&q).await;
            assert_eq!(runs.len(), 1);
            assert_eq!((runs[0].started, runs[0].ended), (102, Some(122)));
            assert_eq!(runs[0].io_mib, Some((1100, 400)));
            assert_eq!(runs[0].minutes.as_ref().map(Vec::len), Some(1), "{now}");
        }
    });
}

// [D] a runner of an older version sends no minutes: the row has its times and says that the facts are missing
#[test]
fn a_result_of_an_older_runner_leaves_the_facts_missing() {
    with_x1(&[], |q| async move {
        starts(&q, "x1", 102);
        let r = current(&q, "x1");
        finished(
            &q,
            &r,
            json!({"verdict": "Pass", "wall_s": 20.0, "io_mib": 1500}),
        );
        let runs = runs(&q).await;
        assert_eq!(runs[0].ended, Some(122));
        assert_eq!((runs[0].io_mib, &runs[0].minutes), (Some((1500, 0)), &None));
        assert_eq!(runs[0].missing(), Some(disk_learn::Missing::NotMeasured));
    });
}

// [D] an attempt that is lost with its runner has a row with its times, never a gap: lost by its grace, or stopped by the
// user while the link is dead, where the job ends by the stop's own wait and no word of the attempt comes
#[test]
fn a_lost_attempt_leaves_a_row_with_facts_missing() {
    for stopped in [false, true] {
        with_x1(&[], move |q| async move {
            starts(&q, "x1", 102);
            lost(&q, "r1", 110);
            assert_eq!(runs(&q).await[0].ended, None, "its grace runs");
            let over = if stopped {
                q.stop_on_owner("x1", "you", 120).unwrap();
                120 + jb::STOP_WAIT_S + 1
            } else {
                800
            };
            q.tick(over);
            let open = q
                .core(|st| st.attempts.current("x1").map(|(_, a)| a.state.open()))
                .unwrap_or(false);
            assert_eq!(open, stopped, "the attempt of a stopped job is held open");
            change(&q, "update rq_disk set by_hand = 1 where ended is null").await;
            let runs = runs(&q).await;
            assert_eq!((runs[0].started, runs[0].ended), (102, Some(over)));
            assert!(!runs[0].has_facts() && !runs[0].by_hand, "it was open");
        });
    }
}

// [D] the hub's end came between the end of the job and the end of its row: no attempt of the queue has the row, so it is no
// run that runs now. Its facts are missing, its end is the last that the hub knows, and the looks after it count again
#[test]
fn an_open_row_with_no_attempt_is_a_run_with_facts_missing() {
    with_x1(&[], |q| async move {
        starts(&q, "x1", 102);
        assert_eq!(runs(&q).await[0].ended, None, "it runs");
        let r = current(&q, "x1");
        frame(
            &q,
            "r1",
            Frame::Finished {
                r,
                result: json!({ "verdict": "Pass" }),
            },
            300,
        );
        q.flush().await;
        change(&q, "update rq_disk set ended = null").await;
        let runs = runs(&q).await;
        assert_eq!(runs[0].ended, Some(300));
        assert!(!runs[0].has_facts());
    });
}

// [D] the `started` of an attempt was lost with its link: the hello that names it makes the row, marked, and the result says
// the true start. One whose link comes back only with the result has its row from that
#[test]
fn a_lost_started_leaves_no_gap() {
    for hello in [false, true] {
        with_x1(&[], move |q| async move {
            let r = current(&q, "x1");
            admitted(&q, "r1", &r, 256, 102);
            if hello {
                lost(&q, "r1", 103);
                let info = AttemptInfo {
                    r: r.clone(),
                    state: AttemptState::Running,
                    log_offset: 0,
                    frozen: None,
                };
                names(&q, vec![info], 110);
                let runs = runs(&q).await;
                assert_eq!((runs[0].started, runs[0].ended), (110, None));
                assert!(runs[0].late);
            }
            let result = json!({
                "verdict": "Pass", "wall_s": 20.0, "launched_at": 102, "io_mib": 1500, "written_mib": 400,
                "disk_minutes": [[120, 18_000, 9_000, 1100, 400, 1600, 0, 0, 0]],
            });
            frame(&q, "r1", Frame::Finished { r, result }, 130);
            let runs = runs(&q).await;
            assert_eq!(runs.len(), 1);
            assert_eq!((runs[0].started, runs[0].ended), (102, Some(122)));
            assert!(runs[0].late && runs[0].has_facts());
        });
    }
}

// [D] a `started` that the runner sends again after the hello that named its attempt says the start, and the mark goes
#[test]
fn a_started_after_the_hello_takes_the_mark_away() {
    with_x1(&[], |q| async move {
        let r = current(&q, "x1");
        q.core(move |st| Queue::disk_run_started(st, "r1", &r, 110, true));
        starts(&q, "x1", 102);
        let runs = runs(&q).await;
        assert_eq!((runs.len(), runs[0].started, runs[0].late), (1, 102, false));
    });
}

// [D] the report reads the file beside the store's writer: it answers while the writer is held. A write made
// meanwhile is said to be on the file only when the writer has it (a flush with nothing to write has nothing to wait for)
#[test]
fn the_report_answers_while_the_stores_writer_is_held() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            offered_beside(&q, &[], true);
            starts(&q, "x1", 102);
            q.flush().await;
            let hold = q.pause_writer(b);
            let mut report = Box::pin(q.disk_runs(0));
            let read = skuld::wait_until("the report beside a held writer", 10, || {
                super::writer::polled(&mut report)
            });
            assert_eq!(read.unwrap().of["r1"][0].job, "x1");
            q.tell_owner(|_, _, st| {
                Queue::persist(
                    st,
                    Box::new(|c| {
                        c.execute_batch("update rq_disk set late = 1")?;
                        Ok(())
                    }),
                );
            });
            let mut write = Box::pin(q.flush());
            // the first look sends the ask; the owner has taken it and the write before it when it has settled
            assert!(super::writer::polled(&mut write).is_none());
            q.settle_owner(false);
            assert!(q.writer_seq() > q.writer_acked(), "a write waits");
            assert!(super::writer::polled(&mut write).is_none(), "it is held");
            hold.release();
            write.await;
            assert!(q.disk_runs(0).await.unwrap().of["r1"][0].late);
        })
    })
    .unwrap();
}

// [D] an error of the recording costs that fact only: the job store goes on, the job ends as it would, and the count of the
// lost facts is there for the report
#[test]
fn an_error_of_the_recording_never_ends_the_job_store() {
    with_x1(&[], |q| async move {
        change(&q, "alter table rq_disk rename to away").await;
        starts(&q, "x1", 102);
        let r = current(&q, "x1");
        finished(&q, &r, json!({"verdict": "Pass", "disk_minutes": []}));
        change(&q, "alter table away rename to rq_disk").await;
        let read = q.disk_runs(0).await.unwrap();
        assert!(read.of.is_empty());
        assert!(read.failed >= 2, "{} errors", read.failed);
        q.submit_on_owner(of_project("x9", "p1"), 120);
        q.flush().await;
        assert!(q.core(|st| st.job("x9").is_some()), "the store works");
    });
}

// [D] an offer that the runner never started has no row
#[test]
fn an_offer_that_never_started_has_no_row() {
    with_x1(&[], |q| async move {
        lost(&q, "r1", 110);
        q.tick(800);
        assert!(runs(&q).await.is_empty());
    });
}

// [D] a job that the user paused while it waited is marked: its time in the queue was not the disk's
#[test]
fn a_pause_while_the_job_waited_marks_its_row() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            q.submit_on_owner(of_project("x1", "p1"), 90);
            q.pause_on_owner("x1", "you", 91).unwrap();
            q.resume_on_owner("x1", 95).unwrap();
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            assert_eq!(placed(&q, 100).as_deref(), Some("r1"));
            starts(&q, "x1", 102);
            let r = current(&q, "x1");
            finished(&q, &r, json!({"verdict": "Pass", "disk_minutes": []}));
            assert!(runs(&q).await[0].by_hand);
        })
    })
    .unwrap();
}
