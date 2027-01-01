//! The results that jobs start from (docs/develop/forseti.md, "Results of builds"): what the hub tells a runner to keep,
//! where it places a job that names a result, and the build that runs again when a result is lost.
//!
//! test-pattern: [D] pure, the queue fed by hand; frames as a runner would send them.

use super::disk_pins::frames_heard;
use super::*;
use forseti::results::{Gone, HeldResult, Name};

const KEY: &str = "k1";

fn target() -> forseti::OutputDecl {
    forseti::OutputDecl {
        name: "target".into(),
        path: "target".into(),
        point: forseti::Point::Env("OUT_DIR".into()),
        mtime: true,
        reuse: forseti::Reuse::Always,
        trim: forseti::TrimDecl::default(),
    }
}

/// The build ID, a stage with one pooled output.
fn build(id: &str) -> Submit {
    let mut s = stage_job(id, Priority::P3, 64);
    s.spec.derived.outputs = vec![target()];
    s.spec.derived.result_key = KEY.into();
    s
}

/// Job ID, which starts from the result of build FROM; ON: the runner that has it already.
fn dependent(id: &str, from: &str, on: Option<&str>) -> Submit {
    let of = build(from);
    let mut s = stage_job(id, Priority::P3, 64);
    s.spec.derived.outputs = vec![target()];
    s.spec.derived.start_from = Some(forseti::StartFrom {
        job: from.into(),
        key: KEY.into(),
        may_build: false,
        fresh_only: None,
    });
    if on.is_none() {
        s.spec.needs = vec![forseti::JobId(from.into())];
        s.place.needs = vec![from.into()];
    }
    s.place.start_on = Some(super::super::StartOn {
        on: on.map(String::from),
        lost: vec![],
        build: Arc::new(super::super::BuildJob {
            session: of.session,
            own: of.own,
            spec: of.spec,
            place: of.place,
            pending: of.pending,
        }),
    });
    s
}

/// Runs TEST on a queue whose runners RUNNERS are ready at 100.
fn with_runners(runners: &[&str], test: impl FnOnce(&saman::Blocking, &Arc<Queue>)) {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            for r in runners {
                add(&q, r, 600);
                hello(&q, r, true, 100);
                ready(&q, r, 8000, &[], &[], 100);
            }
            test(b, &q);
        })
    })
    .unwrap();
}

fn machine_of(q: &Queue, id: &str) -> Option<String> {
    q.row_on_owner(id).and_then(|r| r.machine)
}

/// Runner RUNNER pulls until job ID is placed there, at NOW.
fn place_on(q: &Queue, runner: &str, id: &str, now: u64) {
    for _ in 0..4 {
        ready(q, runner, 8000, &[], &[], now);
        pull_now(q, runner, now);
        q.tick(now);
        if machine_of(q, id).as_deref() == Some(runner) {
            return;
        }
    }
    panic!(
        "{id} is not placed on {runner}: {:?}, {:?}",
        q.job_on_owner(id).map(|j| j.phase),
        q.wait_lines_on_owner(id, now)
    );
}

/// Build ID runs on RUNNER and passes.
fn built_on(q: &Queue, runner: &str, id: &str, now: u64) {
    place_on(q, runner, id, now);
    finished_on(q, runner, id, "Pass", now + 1);
    q.tick(now + 1);
}

fn refused(q: &Queue, runner: &str, id: &str, reason: WaitReason, now: u64) {
    let f = Frame::Refuse {
        r: current(q, id),
        why: format!("{reason:?}"),
        reason: Some(reason),
    };
    frame(q, runner, f, now);
    q.tick(now);
}

fn gone(build: &str) -> WaitReason {
    WaitReason::ResultGone {
        name: Name::new(build, "target"),
        why: Gone::PowerLoss,
    }
}

fn starts_from(q: &Queue, id: &str) -> String {
    let job = q.job_on_owner(id).expect("the job is in the store");
    job.spec.derived.start_from.expect("it names a result").job
}

fn waits_for(q: &Queue, id: &str) -> Vec<String> {
    match q.job_on_owner(id).expect("the job is in the store").phase {
        jb::Phase::Held(h) => h.needs().to_vec(),
        _ => vec![],
    }
}

fn ended(q: &Queue, id: &str) -> Option<jb::End> {
    q.job_on_owner(id)?.phase.ended().cloned()
}

// [D] the runner hears a result as needed as soon as a job names it, before its build started, and hears it go when the
// job ended; a set that did not change is not sent again
#[test]
fn a_needed_result_is_told_before_its_build_starts_and_until_its_job_ends() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut heard, _answer) = add_heard(&q, "r1");
            hello(&q, "r1", true, 100);
            let first = frames_heard(&q, "r1", &mut heard, 1, "results").await;
            assert_eq!(first.len(), 1, "a new link is told the set, also empty");
            assert_eq!(first[0]["needed"], json!([]));
            q.submit_on_owner(build("b1"), 100);
            q.submit_on_owner(dependent("x1", "b1", None), 100);
            let named = frames_heard(&q, "r1", &mut heard, 2, "results").await;
            assert_eq!(named.len(), 1, "told once: {named:?}");
            assert_eq!(
                named[0]["needed"],
                json!([Name::new("b1", "target")]),
                "the build did not start"
            );
            q.stop_on_owner("x1", "test", 101).unwrap();
            let after = frames_heard(&q, "r1", &mut heard, 3, "results").await;
            assert_eq!(after.last().expect("told at the end")["needed"], json!([]));
        })
    })
    .unwrap();
}

// [D] the same after a restart of the hub, when the record of a job that ended is only the packed entry of the store: its
// result stays needed for the job that did not end, the last end takes it out of the set, and the build's record still
// says that it passed
#[test]
fn an_ended_job_needs_no_result_after_a_restart_of_the_hub() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            q.submit_on_owner(build("b1"), 100);
            q.submit_on_owner(dependent("x1", "b1", None), 100);
            q.submit_on_owner(dependent("x2", "b1", None), 100);
            built_on(&q, "r1", "b1", 101);
            q.stop_on_owner("x1", "test", 103).unwrap();
            // the end waits for the store's writer: a queue that is only dropped may still have the file
            assert!(q.end(b).is_some(), "the queue gave its file's end");
            let (q, _rx) = test_queue_unrestored(b, dir.path(), None, false);
            q.restore_owned(Kept::default(), Default::default())
                .await
                .unwrap();
            let (mut heard, _answer) = add_heard(&q, "r1");
            hello(&q, "r1", true, 200);
            let first = frames_heard(&q, "r1", &mut heard, 1, "results").await;
            assert_eq!(
                first.last().expect("told on the new link")["needed"],
                json!([Name::new("b1", "target")]),
                "x2 did not end"
            );
            let results = vec![HeldResult {
                name: Name::new("b1", "target"),
                key: KEY.into(),
            }];
            frame(&q, "r1", Frame::Held { results }, 201);
            let built = q.hand(move |_, q, st| q.built_in(st, KEY));
            assert_eq!(built.map(|b| b.job).as_deref(), Some("b1"));
            // a new job over the build goes where the build's record says that the result is
            q.submit_on_owner(dependent("x3", "b1", None), 202);
            let x3 = q.job_on_owner("x3").expect("x3 is in the store");
            assert_eq!(x3.place.start_on.unwrap().on.as_deref(), Some("r1"));
            for id in ["x2", "x3"] {
                q.stop_on_owner(id, "test", 203).unwrap();
            }
            let after = frames_heard(&q, "r1", &mut heard, 2, "results").await;
            assert_eq!(after.last().expect("told at the end")["needed"], json!([]));
        })
    })
    .unwrap();
}

// [D] the result is on the runner that built it, so the job goes there and nowhere else, also when that runner is full
// and another one is free
#[test]
fn a_job_is_placed_only_where_its_builds_result_is() {
    with_runners(&["r1", "r2"], |_, q| {
        let mut b1 = build("b1");
        b1.place.machine = Machine::Runner("r1".into());
        q.submit_on_owner(b1, 100);
        q.submit_on_owner(dependent("x1", "b1", None), 100);
        place_on(q, "r1", "b1", 101);
        ready(q, "r1", 0, &[], &[], 102);
        finished_on(q, "r1", "b1", "Pass", 102);
        ready(q, "r2", 8000, &[], &[], 103);
        q.tick(103);
        assert_eq!(machine_of(q, "x1"), None, "r2 does not have the result");
        place_on(q, "r1", "x1", 104);
    });
}

// [D] F14, its second half: a loss at the offer is one new build for every job that waits for that result, each job names
// the new build, and both run after it
#[test]
fn a_lost_result_is_built_again_once_for_all_its_jobs() {
    with_runners(&["r1"], |_, q| {
        q.submit_on_owner(build("b1"), 100);
        q.submit_on_owner(dependent("x1", "b1", None), 100);
        q.submit_on_owner(dependent("x2", "b1", None), 100);
        built_on(q, "r1", "b1", 101);
        place_on(q, "r1", "x1", 103);
        if machine_of(q, "x2").is_some() {
            refused(q, "r1", "x2", gone("b1"), 104);
        }
        refused(q, "r1", "x1", gone("b1"), 104);
        for id in ["x1", "x2"] {
            assert_eq!(starts_from(q, id), "b1b", "{id}");
            assert_eq!(waits_for(q, id), ["b1b"], "{id}");
        }
        assert!(q.job_on_owner("b1bb").is_none(), "one new build, not two");
        built_on(q, "r1", "b1b", 105);
        place_on(q, "r1", "x1", 107);
        place_on(q, "r1", "x2", 107);
    });
}

// [D] a job that runs has its files: a loss that another job meets changes nothing for it
#[test]
fn a_job_that_runs_keeps_its_result_when_another_job_loses_it() {
    with_runners(&["r1"], |_, q| {
        q.submit_on_owner(build("b1"), 100);
        q.submit_on_owner(dependent("x1", "b1", None), 100);
        built_on(q, "r1", "b1", 101);
        place_on(q, "r1", "x1", 103);
        let r = current(q, "x1");
        admitted(q, "r1", &r, 256, 103);
        started(q, "r1", &r, 103);
        q.submit_on_owner(dependent("x2", "b1", None), 104);
        place_on(q, "r1", "x2", 104);
        refused(q, "r1", "x2", gone("b1"), 105);
        assert_eq!(starts_from(q, "x1"), "b1");
        assert_eq!(starts_from(q, "x2"), "b1b");
        assert!(matches!(
            q.job_on_owner("x1").unwrap().phase,
            jb::Phase::Running { .. }
        ));
    });
}

// [D] the third loss ends the job as infra with each reason, never as red
#[test]
fn a_result_lost_too_often_ends_its_job_as_infra() {
    with_runners(&["r1"], |_, q| {
        q.submit_on_owner(build("b1"), 100);
        q.submit_on_owner(dependent("x1", "b1", None), 100);
        for (n, id) in ["b1", "b1b", "b1bb"].iter().enumerate() {
            let now = 101 + 10 * n as u64;
            built_on(q, "r1", id, now);
            place_on(q, "r1", "x1", now + 2);
            assert_eq!(ended(q, "x1").map(|e| e.verdict), None, "loss {n}");
            refused(q, "r1", "x1", gone(id), now + 3);
        }
        let end = ended(q, "x1").expect("it ended");
        let forseti::Verdict::Infra(why) = &end.verdict else {
            panic!("{:?}", end.verdict);
        };
        assert!(why.contains("lost 3 times"), "{why}");
        assert_eq!(why.matches(Gone::PowerLoss.text()).count(), 3, "{why}");
        assert!(q.job_on_owner("b1bbb").is_none(), "no build after the end");
    });
}

// [D] the same loss for a job of listed rows: its refused offer never ran, so it is in the queue when the loss is read,
// it waits for the new build and it is not offered over the lost result again
#[test]
fn a_job_of_rows_refused_for_a_lost_result_waits_for_the_new_build() {
    with_runners(&["r1"], |b, q| {
        q.submit_on_owner(build("b1"), 100);
        let mut x1 = dependent("x1", "b1", None);
        x1.spec.command = vec!["run".into(), ROWS.into()];
        x1.place.suite = Some(Suite {
            parser: "tap".into(),
            dialect: Some("args:{name}".into()),
            listed: vec!["t1".into()],
            classes: Default::default(),
        });
        q.submit_on_owner(x1, 100);
        built_on(q, "r1", "b1", 101);
        place_on(q, "r1", "x1", 103);
        refused(q, "r1", "x1", gone("b1"), 104);
        q.settle(b);
        assert_eq!(starts_from(q, "x1"), "b1b");
        assert_eq!(waits_for(q, "x1"), ["b1b"]);
    });
}

// [D] a result of other files is no loss: no other build of the same files helps, so the job ends as infra at once
#[test]
fn a_result_of_other_files_ends_the_job_without_a_build() {
    with_runners(&["r1"], |_, q| {
        q.submit_on_owner(build("b1"), 100);
        q.submit_on_owner(dependent("x1", "b1", None), 100);
        built_on(q, "r1", "b1", 101);
        place_on(q, "r1", "x1", 103);
        let name = Name::new("b1", "target");
        refused(q, "r1", "x1", WaitReason::ResultOfOtherTree { name }, 104);
        let end = ended(q, "x1").expect("it ended");
        assert!(
            matches!(end.verdict, forseti::Verdict::Infra(_)),
            "{:?}",
            end.verdict
        );
        assert!(q.job_on_owner("b1b").is_none());
    });
}

// [D] the runner with the result leaves the fleet: the build runs again on another one, and the job follows it
#[test]
fn a_removed_runner_loses_its_results() {
    with_runners(&["r1", "r2"], |_, q| {
        let mut x1 = dependent("x1", "b1", Some("r1"));
        x1.place.needs = vec![];
        ready(q, "r1", 0, &[], &[], 100);
        q.submit_on_owner(x1, 100);
        q.tick(100);
        assert_eq!(machine_of(q, "x1"), None);
        q.remove_runner_on_owner("r1").unwrap();
        assert_eq!(starts_from(q, "x1"), "b1b");
        built_on(q, "r2", "b1b", 102);
        place_on(q, "r2", "x1", 104);
    });
}

// [D] a disk with needed results alone: `jobs why` of the build that waits says how many stay and for how many jobs
#[test]
fn a_build_that_waits_for_the_disk_names_the_results_that_stay() {
    with_runners(&["r1"], |_, q| {
        q.submit_on_owner(build("b1"), 100);
        built_on(q, "r1", "b1", 101);
        let results = vec![HeldResult {
            name: Name::new("b1", "target"),
            key: KEY.into(),
        }];
        frame(q, "r1", Frame::Held { results }, 102);
        q.submit_on_owner(build("b2"), 103);
        place_on(q, "r1", "b2", 103);
        // no room, so that the two jobs over the result wait
        ready(q, "r1", 0, &[], &[], 104);
        for id in ["x1", "x2"] {
            q.submit_on_owner(dependent(id, "b1", Some("r1")), 104);
        }
        let full = WaitReason::DiskFloorStop {
            free_mib: 1024,
            stop_mib: 4096,
        };
        refused(q, "r1", "b2", full, 105);
        let lines = q.wait_lines_on_owner("b2", 106);
        let want = "no disk on r1: the results of builds that jobs need stay (1 for 2 jobs)";
        assert!(lines.iter().any(|l| l == want), "{lines:#?}");
    });
}

// [D] (the fleet's full disk row: the stage over the result was never offered, so nothing freed the disk) A disk between
// half of its stop floor and the floor: a build is held off, and a job over a result is given to the runner. One that the
// runner refused under half goes again when the disk is over half, not at the whole floor
#[test]
fn a_job_over_a_result_is_offered_on_a_disk_that_holds_a_build() {
    with_runners(&["r1"], |_, q| {
        q.submit_on_owner(build("b1"), 100);
        built_on(q, "r1", "b1", 101);
        let results = vec![HeldResult {
            name: Name::new("b1", "target"),
            key: KEY.into(),
        }];
        frame(q, "r1", Frame::Held { results }, 102);
        let disk = |free_gib: u64, now: u64| {
            set_disk("r1", free_gib * 1024, 20 * 1024);
            ready(q, "r1", 8000, &[], &[], now);
        };
        disk(15, 103);
        q.submit_on_owner(build("b2"), 103);
        q.tick(103);
        assert_eq!(machine_of(q, "b2"), None);
        q.submit_on_owner(dependent("x1", "b1", Some("r1")), 104);
        place_on(q, "r1", "x1", 104);
        assert_eq!(machine_of(q, "b2"), None, "the build waits");
        let under_half = WaitReason::DiskFloorStop {
            free_mib: 9 * 1024,
            stop_mib: 10 * 1024,
        };
        refused(q, "r1", "x1", under_half, 105);
        disk(9, 106);
        q.tick(106);
        assert_eq!(machine_of(q, "x1"), None);
        disk(12, 107);
        place_on(q, "r1", "x1", 107);
    });
}

/// Job ID over the build FROM (on the runner ON), for a machine with the feature `lab`.
fn lab_job(id: &str, from: &str, on: Option<&str>) -> Submit {
    let mut s = dependent(id, from, on);
    s.spec.features = vec!["lab".into()];
    s
}

// [D] the tests need a feature that one of two machines has: the build goes to that one, also when the other is free first.
// When no machine has it, the build still runs, since other jobs of the check may need it
#[test]
fn a_build_runs_where_the_jobs_over_its_result_can_run() {
    with_runners(&["r1", "r2"], |_, q| {
        q.set_features_on_owner("r1", vec![]);
        q.set_features_on_owner("r2", vec!["lab".into()]);
        q.submit_on_owner(build("b1"), 100);
        q.submit_on_owner(lab_job("x1", "b1", None), 100);
        for now in 101..104 {
            ready(q, "r1", 8000, &[], &[], now);
            pull_now(q, "r1", now);
            q.tick(now);
            assert_ne!(machine_of(q, "b1").as_deref(), Some("r1"));
        }
        built_on(q, "r2", "b1", 105);
        place_on(q, "r2", "x1", 107);
        q.set_features_on_owner("r2", vec![]);
        q.submit_on_owner(build("b2"), 110);
        q.submit_on_owner(lab_job("x2", "b2", None), 110);
        built_on(q, "r1", "b2", 111);
        q.tick(113);
        assert_eq!(starts_from(q, "x2"), "b2", "no machine helps: it waits");
        assert!(q.job_on_owner("b2b").is_none());
    });
}

// [D] an earlier build is on a machine that can never run the tests: they do not wait there for good, the build runs again on
// the machine that can run both
#[test]
fn a_result_on_a_machine_that_cannot_run_the_job_is_built_again_on_one_that_can() {
    with_runners(&["r1", "r2"], |_, q| {
        q.set_features_on_owner("r1", vec![]);
        q.set_features_on_owner("r2", vec!["lab".into()]);
        q.submit_on_owner(lab_job("x1", "b1", Some("r1")), 100);
        q.tick(101);
        assert_eq!(starts_from(q, "x1"), "b1b");
        built_on(q, "r2", "b1b", 102);
        place_on(q, "r2", "x1", 104);
    });
}

// [D] a check uses an earlier build only by its whole key, only when it passed, and only while a runner says that it has
// the result
#[test]
fn an_earlier_build_is_used_only_when_a_runner_says_that_it_has_it() {
    with_runners(&["r1"], |_, q| {
        let built = |key: &'static str| q.hand(move |_, q, st| q.built_in(st, key));
        let held = |jobs: &[&str]| Frame::Held {
            results: jobs
                .iter()
                .map(|j| HeldResult {
                    name: Name::new(j, "target"),
                    key: KEY.into(),
                })
                .collect(),
        };
        q.submit_on_owner(build("b1"), 100);
        built_on(q, "r1", "b1", 101);
        assert_eq!(built(KEY), None, "no runner said that it has it");
        frame(q, "r1", held(&["b1"]), 103);
        let hit = built(KEY).expect("the runner has it");
        assert_eq!((hit.job.as_str(), hit.on.as_str()), ("b1", "r1"));
        assert_eq!(built("k2"), None, "another tree");
        q.submit_on_owner(build("b2"), 104);
        place_on(q, "r1", "b2", 104);
        finished_on(q, "r1", "b2", "Red", 105);
        frame(q, "r1", held(&["b1", "b2"]), 106);
        assert_eq!(
            built(KEY).map(|b| b.job).as_deref(),
            Some("b1"),
            "b2 is red"
        );
        lost(q, "r1", 107);
        assert_eq!(built(KEY), None, "the link is lost");
    });
}

// [D] a stage whose tool compiled over its build's result runs one time more as a build, and not a second time
#[test]
fn a_stage_that_compiled_runs_once_more_as_a_build() {
    use forseti::classify::infra::NOT_FRESH;
    with_runners(&["r1"], |_, q| {
        q.submit_on_owner(build("b1"), 100);
        q.submit_on_owner(dependent("x1", "b1", None), 100);
        built_on(q, "r1", "b1", 101);
        place_on(q, "r1", "x1", 103);
        finished_with(q, "r1", "x1", json!({ "Infra": NOT_FRESH }), 104);
        assert!(ended(q, "x1").is_none(), "it goes back to the queue");
        let from = q.job_on_owner("x1").unwrap().spec.derived.start_from;
        assert_eq!(
            from.map(|f| (f.job, f.may_build)),
            Some(("b1".into(), true))
        );
        place_on(q, "r1", "x1", 105);
        finished_with(q, "r1", "x1", json!({ "Infra": NOT_FRESH }), 106);
        assert!(ended(q, "x1").is_some(), "one time only");
    });
}

// [D] a run that was stopped because it compiled leaves no row, so the memory that a test stage learns is that of runs
// that compiled nothing; those runs are warm by their nature
#[test]
fn a_run_that_compiled_teaches_nothing() {
    use forseti::classify::infra::NOT_FRESH;
    let row = |verdict: Value| {
        let spec = dependent("x1", "b1", None).spec;
        let result = json!({
            "verdict": verdict, "wall_s": 12.0, "cpu_s": 3.0, "mem_peak_mib": 24000, "in_place": false,
            "grant": {"cores": 4, "mem_cap_mib": 30000, "reserve_mib": 1000},
        });
        super::super::hist_row(&spec, "m", &result, 1000)
    };
    assert!(row(json!({ "Infra": NOT_FRESH })).is_none());
    let passed = row(json!("Pass")).expect("a pass leaves a row");
    assert_eq!(passed.sz.reuse, forseti::history::Reuse::SameEpoch);
}

// [D] a build that runs again is a stage of the check that waits for it: the check shows it and does not end before it
#[test]
fn the_check_shows_the_build_that_runs_again() {
    with_runners(&["r1"], |b, q| {
        q.submit_on_owner(build("b1"), 100);
        q.submit_on_owner(dependent("x1", "b1", None), 100);
        let stage = |name: &str, job: &str| super::super::checks::StageRec {
            stage: name.into(),
            job: job.into(),
            command: None,
            filter: None,
            needs: vec![],
        };
        let rec = super::super::checks::CheckRec {
            check: "c1".into(),
            project: "p".into(),
            tree: "t".into(),
            commit: None,
            worktree: None,
            tag: None,
            role: runstav::methods::runners::CheckRole::Author,
            stages: vec![stage("build", "b1"), stage("nextest", "x1")],
            artifacts: vec![],
            submitter: "user".into(),
            pipeline: vec![],
            refused: None,
        };
        q.open_check_on_owner(rec, BTreeMap::new());
        built_on(q, "r1", "b1", 101);
        place_on(q, "r1", "x1", 103);
        refused(q, "r1", "x1", gone("b1"), 104);
        let c = q.check_state_on_owner(b, "c1").expect("the check is open");
        let names: Vec<&str> = c.stages.iter().map(|s| s.stage.as_str()).collect();
        assert_eq!(names, ["build", "nextest", "build-again"]);
    });
}
