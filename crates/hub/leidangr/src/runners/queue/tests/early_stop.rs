//! A stage whose tree does not compile stops the other stages of its check that compile the same tree
//! (docs/guide/job-packs.md, "Stop at a compile error"). test-pattern: [D] pure, the queue fed by hand.

use super::*;
use runstav::methods::runners::CheckRole;

/// What the last line of a job says when the tree does not compile.
const WORDS: &str = "this tree does not compile";

/// Job ID, for runner r1, of the stages that compile what COMPILES names.
fn compiling(id: &str, compiles: &str) -> Submit {
    let mut s = job(id, Priority::P3, 64);
    s.place.machine = Machine::Runner("r1".into());
    s.place.pack = Some(crate::runners::check::PackJob {
        stage: id.trim_start_matches('x').into(),
        compiles: compiles.into(),
        compile_errors: vec![WORDS.into()],
        ..Default::default()
    });
    s
}

/// Check CHECK of ROLE over JOBS; the stage of job `xNAME` is `NAME`.
fn check(q: &Queue, check: &str, role: CheckRole, jobs: &[&str]) {
    let stages = jobs
        .iter()
        .map(|j| super::super::checks::StageRec {
            stage: j.trim_start_matches('x').into(),
            job: j.to_string(),
            command: None,
            filter: None,
            needs: vec![],
        })
        .collect();
    q.open_check_on_owner(
        super::super::checks::CheckRec {
            check: check.into(),
            project: "p".into(),
            tree: "t".into(),
            commit: None,
            worktree: None,
            tag: None,
            role,
            stages,
            artifacts: vec![],
            submitter: "user".into(),
            pipeline: vec![],
            refused: None,
        },
        BTreeMap::new(),
    );
}

/// Job `xlint` runs on r1 at T and ends red with LAST as the last line of its output.
fn red(q: &Queue, last: &str, t: u64) {
    let r = current(q, "xlint");
    admitted(q, "r1", &r, 64, t + 1);
    started(q, "r1", &r, t + 1);
    let step = json!({"index": 1, "of": 1, "exit": 101, "signal": null, "tail": ["words", last]});
    let result = json!({"verdict": "Red", "step": step});
    frame(q, "r1", Frame::Finished { r, result }, t + 2);
}

/// The stage and the job that job ID was stopped for; none while it goes on or when it ended in another way.
fn stopped_for(q: &Queue, id: &str) -> Option<(String, String)> {
    let by = match q.job_on_owner(id)?.phase {
        jb::Phase::Stopping { stop, .. } => stop.by,
        jb::Phase::Ended(jb::End {
            how: jb::How::Cancelled(stop),
            ..
        }) => stop.by,
        _ => return None,
    };
    match by {
        jb::By::DoesNotCompile { stage, job } => Some((stage, job)),
        jb::By::Named(_) => None,
    }
}

/// Runner r1 of Q holds `xlint`, submitted first at T; the JOBS after it wait or run.
fn with_jobs(q: &Arc<Queue>, jobs: Vec<Submit>, t: u64) {
    add(q, "r1", 600);
    hello(q, "r1", true, t);
    q.submit_on_owner(compiling("xlint", "linux"), t);
    ready(q, "r1", 8000, &[], &[], t);
    q.tick(t);
    for j in jobs {
        q.submit_on_owner(j, t);
    }
}

/// Check c1 of ROLE holds `xlint` and OTHERS, each `(job, compiles)`; when SHARED, check c2 waits for them too. `xlint` ends
/// red with LAST as its last line: the jobs that were stopped for it, and the phase of each of OTHERS.
fn after(
    role: CheckRole,
    others: &[(&str, &str)],
    last: &str,
    shared: bool,
) -> (Vec<String>, String) {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let jobs = others.iter().map(|(j, c)| compiling(j, c)).collect();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            with_jobs(&q, jobs, 100);
            let ids: Vec<&str> = others.iter().map(|(j, _)| *j).collect();
            check(&q, "c1", role, &[&["xlint"], &ids[..]].concat());
            if shared {
                check(&q, "c2", CheckRole::Author, &ids);
            }
            red(&q, last, 100);
            // the commit of that end names the jobs to stop. The first turn is answered after the commit, so the second
            // one has them, and "nothing stopped" after it is evidence
            let mut told = q.tick(103).outcomes;
            told.extend(q.tick(104).outcomes);
            let by = Some(("lint".to_string(), "xlint".to_string()));
            let stopped = ids.iter().filter(|j| stopped_for(&q, j) == by);
            // the job layer hears the end of each that waited (one that a runner holds ends when the runner says so): else
            // no record says that it ended
            let ended = |j: &&&str| q.job_on_owner(j).is_some_and(|x| x.phase.ended().is_some());
            for j in stopped.clone().filter(ended) {
                let heard = |o: &Outcome| matches!(o, Outcome::Done { id, .. } if id == j);
                assert!(
                    told.iter().any(heard),
                    "the job layer hears the end of {j}: {told:?}"
                );
            }
            let phase = |j: &&str| format!("{j}: {:?}\n", q.job_on_owner(j).map(|x| x.phase));
            (
                stopped.map(|j| j.to_string()).collect(),
                ids.iter().map(phase).collect(),
            )
        })
    })
    .unwrap()
}

const AUTHOR: CheckRole = CheckRole::Author;

// every stage of the same `compiles` stops with the stage and the job that said it: the one that waits for a machine, and
// those behind it
#[test]
fn a_compile_error_stops_the_stages_that_compile_the_same_tree() {
    let others = [("xbuild", "linux"), ("xtests", "linux"), ("xdocs", "linux")];
    let (stopped, phases) = after(AUTHOR, &others, WORDS, false);
    assert_eq!(stopped, ["xbuild", "xtests", "xdocs"], "{phases}");
}

// a stage that needs the red one did not run for the same reason, and so did a stage behind it: also in a gate, and when the
// red had ended before the submit. The check says so for each
#[test]
fn a_stage_that_needs_one_that_does_not_compile_is_not_run() {
    let needs = |id: &str, need: &str| {
        let mut s = compiling(id, "");
        s.spec.needs = vec![forseti::JobId(need.into())];
        s
    };
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let jobs = vec![needs("xtests", "xlint"), needs("xship", "xtests")];
            with_jobs(&q, jobs, 100);
            check(&q, "c1", CheckRole::Gate, &["xlint", "xtests", "xship"]);
            red(&q, WORDS, 100);
            q.tick(103);
            q.submit_on_owner(needs("xlate", "xlint"), 104);
            q.tick(104);
            for id in ["xtests", "xship", "xlate"] {
                let by = Some(("lint".to_string(), "xlint".to_string()));
                let phase = q.job_on_owner(id).map(|j| j.phase);
                assert_eq!(stopped_for(&q, id), by, "{id}: {phase:?}");
            }
            let c = q.check_state_on_owner(b, "c1").expect("the check");
            let not_run = "stopped: not run: the tree does not compile (stage `lint`)";
            let states: Vec<&str> = c.stages.iter().map(|s| s.state.as_str()).collect();
            assert_eq!(states, ["fail", not_run, not_run]);
        })
    })
    .unwrap();
}

// a red with other last words: a stage that needs it has no result, as before
#[test]
fn a_stage_that_needs_one_with_another_red_has_no_result() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let mut s = compiling("xtests", "");
            s.spec.needs = vec![forseti::JobId("xlint".into())];
            with_jobs(&q, vec![s], 100);
            red(&q, "1 lint failed", 100);
            q.tick(103);
            let phase = q.job_on_owner("xtests").map(|j| j.phase);
            let end = phase.as_ref().and_then(|p| p.ended());
            assert!(
                end.is_some_and(|e| matches!(e.how, jb::How::Need { .. })),
                "{phase:?}"
            );
        })
    })
    .unwrap();
}

// the hub's own loop: the commit of the red end wakes the owner, and the other stage stops with no other event
#[test]
fn the_commit_of_a_compile_error_wakes_the_owner() {
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (q, _out) = super::owner_tests::owned(b, &rt, dir.path(), true);
        rt.block_on(async {
            let t = crate::clock::wall_secs() as u64;
            with_jobs(&q, vec![compiling("xbuild", "linux")], t);
            check(&q, "c1", AUTHOR, &["xlint", "xbuild"]);
            let offered = super::owner_tests::reached("the runner has the first stage", || {
                q.row_on_owner("xlint").is_some_and(|r| r.machine.is_some())
            });
            assert!(offered);
            red(&q, WORDS, t);
        });
        assert!(super::owner_tests::reached("the build stops", || {
            stopped_for(&q, "xbuild").is_some()
        }));
    })
    .unwrap();
}

// a stage that compiles something else and one that names nothing go on
#[test]
fn a_compile_error_stops_no_stage_that_compiles_other_code() {
    let (stopped, phases) = after(AUTHOR, &[("xmac", "mac"), ("xdeny", "")], WORDS, false);
    assert!(stopped.is_empty(), "{phases}");
}

// a red with other last words: a lint, a test
#[test]
fn another_red_stops_no_stage() {
    let (stopped, phases) = after(AUTHOR, &[("xbuild", "linux")], "1 test failed", false);
    assert!(stopped.is_empty(), "{phases}");
}

// a gate shows everything in one run
#[test]
fn a_compile_error_stops_nothing_in_a_gate() {
    let (stopped, phases) = after(CheckRole::Gate, &[("xbuild", "linux")], WORDS, false);
    assert!(stopped.is_empty(), "{phases}");
}

// a job that another open check waits for goes on
#[test]
fn a_compile_error_stops_no_job_that_another_check_shares() {
    let (stopped, phases) = after(AUTHOR, &[("xbuild", "linux")], WORDS, true);
    assert!(stopped.is_empty(), "{phases}");
}
