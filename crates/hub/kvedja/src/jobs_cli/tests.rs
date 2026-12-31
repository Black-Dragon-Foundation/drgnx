//! The tests of `ratatoskr jobs …` (`jobs_cli`): the parse, the requests, the frames and the followed checks.

use super::*;
use runstav::methods::exec::{ExecKind, ExecRow, ExecStatus};
use runstav::methods::runners::{MachineLine, StageState, WhyStep};

fn p(args: &[&str]) -> villa::Result<JobsCommand> {
    parse(args.iter().map(OsString::from))
}

fn row(id: &str, status: ExecStatus, machine: Option<&str>, waiting: Option<&str>) -> ExecRow {
    ExecRow {
        id: id.into(),
        session: None,
        task: None,
        kind: ExecKind::Container,
        argv: vec!["true".into()],
        cwd: "/w".into(),
        image: None,
        name: Some(format!("stage-{id}")),
        status,
        started: 0.0,
        ended: None,
        timebox_s: None,
        unit: None,
        summary: None,
        machine: machine.map(String::from),
        attempt: None,
        waiting: waiting.map(String::from),
        priority: Some(3),
        worktree: None,
        tag: None,
        placed_why: None,
        end_reason: None,
        artifact: None,
        unreachable: None,
        tests: None,
        quiet_since: None,
        paused: None,
        cache: None,
    }
}

fn machine(name: &str, island: Option<&str>) -> MachineLine {
    MachineLine {
        name: name.into(),
        free_mib: 12288,
        need_mib: 2048,
        running: 1,
        control: Some(runstav::methods::runners::MachineControl {
            role: "dedicated".into(),
            mode: "away".into(),
            state: "filling".into(),
        }),
        terms: Some(runstav::methods::runners::FreeTermsLine {
            avail_mib: 16_384,
            floor_mib: 2048,
            reserve_mib: 0,
            owed_mib: 2048,
        }),
        psi: Some((1.0, 12.0, 3.0)),
        island: island.map(String::from),
        disk: vec![("job-folder".into(), 3 << 30), ("cache".into(), 5 << 29)],
        notes: vec![],
        jobs_off: false,
    }
}

/// The jobs store's place, as `jobs/status` gives it.
fn at() -> straumr::Cursor {
    straumr::Cursor::start(straumr::StoreId::from("jobs"))
}

/// [D] pure
#[test]
fn the_empty_frame_says_no_jobs_and_shows_the_machines() {
    let s = JobsStatus {
        jobs: vec![],
        machines: vec![machine("local", None)],
        waiters: vec![],
        at: at(),
        next: None,
        remaining: None,
    };
    assert_eq!(
        render_status(&s),
        "no jobs\n\
             machines\n  \
             local: dedicated · away · filling, 1 running · need 2.0 GiB · free for jobs 12.0 GiB, \
             pressure mem 1 cpu 12 io 3 %, island free, disk job-folder 3.0 GiB, cache 2.5 GiB\n"
    );
}

/// [D] pure (the allocator design, 5.6): `jobs --wide` adds each machine's terms of free for jobs; the plain frame has
/// none
#[test]
fn the_wide_frame_shows_the_terms_of_free_for_jobs() {
    let s = JobsStatus {
        jobs: vec![],
        machines: vec![machine("local", None)],
        waiters: vec![],
        at: at(),
        next: None,
        remaining: None,
    };
    let terms = "    free for jobs = available 16384 − floor 2048 − reserve 0 − owed 2048 MiB\n";
    assert!(render_status_with(&s, true).contains(terms));
    assert!(!render_status(&s).contains("owed"));
    assert!(matches!(
        p(&["--wide"]).unwrap().sub,
        Sub::Status {
            once: false,
            wide: true
        }
    ));
}

/// [D] pure
#[test]
fn a_machine_whose_jobs_are_switched_off_says_so() {
    let mut m = machine("local", None);
    m.jobs_off = true;
    let s = JobsStatus {
        jobs: vec![],
        machines: vec![m],
        waiters: vec![],
        at: at(),
        next: None,
        remaining: None,
    };
    let text = render_status(&s);
    assert!(
            text.contains("free for jobs 12.0 GiB, pressure mem 1 cpu 12 io 3 %, island free, disk job-folder 3.0 GiB, cache 2.5 GiB, jobs off\n"),
            "{text}"
        );
}

/// [D] pure
#[test]
fn a_frame_shows_what_each_waiting_job_waits_for() {
    let s = JobsStatus {
        jobs: vec![
            row("j1", ExecStatus::Running, Some("r1"), None),
            row("j2", ExecStatus::Queued, None, Some("waits for job j1")),
            row(
                "j3",
                ExecStatus::Queued,
                None,
                Some("r1: needs 4096 MiB of memory; 512 MiB is free for jobs"),
            ),
            row(
                "j4",
                ExecStatus::Queued,
                None,
                Some("the timing island is busy"),
            ),
        ],
        machines: vec![machine("r1", Some("j9"))],
        waiters: vec![],
        at: at(),
        next: None,
        remaining: None,
    };
    assert_eq!(
        render_status(&s),
        "jobs\n  \
             j1  running  stage-j1  on r1  [author]\n  \
             j2  waiting  stage-j2  waits for job j1  [author]\n  \
             j3  waiting  stage-j3  r1: needs 4096 MiB of memory; 512 MiB is free for jobs  [author]\n  \
             j4  waiting  stage-j4  the timing island is busy  [author]\n\
             machines\n  \
             r1: dedicated · away · filling, 1 running · need 2.0 GiB · free for jobs 12.0 GiB, \
             pressure mem 1 cpu 12 io 3 %, island held by j9, disk job-folder 3.0 GiB, cache 2.5 GiB\n"
    );
}

/// [D] pure: a job that stands still on its machine is shown as paused with the reason, never as running
#[test]
fn a_paused_job_is_shown_as_paused_with_the_reason() {
    let mut j = row("j1", ExecStatus::Running, Some("r1"), None);
    j.paused = Some("paused by user".into());
    let s = JobsStatus {
        jobs: vec![j],
        machines: vec![],
        waiters: vec![],
        at: at(),
        next: None,
        remaining: None,
    };
    assert_eq!(
        render_status(&s),
        "jobs\n  \
             j1  paused  stage-j1  on r1: paused by user  [author]\n\
             machines\n"
    );
}

/// [D] pure (runners repair batch 1, F17): a job's row says its priority, the worktree and the tag of its check
#[test]
fn a_row_names_the_priority_the_worktree_and_the_tag() {
    let mut j = row("j1", ExecStatus::Queued, None, Some("needs 8000 MiB"));
    j.priority = Some(2);
    j.worktree = Some("/w/wt/runners2".into());
    j.tag = Some("ad-gate".into());
    let s = JobsStatus {
        jobs: vec![j],
        machines: vec![],
        waiters: vec![],
        at: at(),
        next: None,
        remaining: None,
    };
    assert_eq!(
        render_status(&s),
        "jobs\n  \
             j1  waiting  stage-j1  needs 8000 MiB  [gate, runners2, tag ad-gate]\n\
             machines\n"
    );
}

/// [D] pure: `--priority` names one of the four words; a stage word `STAGE@PRIORITY` goes to the hub as it is
#[test]
fn check_takes_a_priority_word_and_a_flag() {
    saman::entry(|b| {
        let c = p(&[
            "check",
            "wt",
            "conformance@urgent",
            "fmt",
            "--priority",
            "gate",
        ])
        .unwrap();
        assert!(matches!(
            &c.sub,
            Sub::Check {
                priority: Some(CheckPriority::Gate),
                ..
            }
        ));
        assert_eq!(
            c.request(b, Path::new("/w")).unwrap().1,
            json!({"worktree": "/w/wt", "stages": ["conformance@urgent", "fmt"], "priority": "gate"})
        );
        let e = p(&["check", "wt", "--priority", "soon"]).unwrap_err();
        assert!(
            e.message().contains("urgent, gate, author or background"),
            "{}",
            e.message()
        );
    })
    .unwrap();
}

/// [D] pure (Task 33, golden): a waiter's place line, and a machine's note under its line.
#[test]
fn a_frame_shows_each_waiters_place_and_a_machines_note() {
    use runstav::methods::runners::WaiterLine;
    let mut m = machine("desk", None);
    m.notes = vec!["btrfs: 2.5 GiB unallocated".into()];
    let s = JobsStatus {
        jobs: vec![
            row("j2", ExecStatus::Queued, None, Some("needs 8000 MiB")),
            row("j3", ExecStatus::Queued, None, Some("needs 4000 MiB")),
        ],
        machines: vec![m],
        waiters: vec![
            WaiterLine {
                job: "j2".into(),
                place: 1,
                total: 2,
                head_need_mib: Some(8000),
                priority: 2,
                head: Some("j2".into()),
            },
            WaiterLine {
                job: "j3".into(),
                place: 2,
                total: 2,
                head_need_mib: Some(8000),
                priority: 3,
                head: Some("j2".into()),
            },
        ],
        at: at(),
        next: None,
        remaining: None,
    };
    assert_eq!(
        render_status(&s),
        "jobs\n  \
             j2  waiting  stage-j2  needs 8000 MiB  [author]\n      \
             1st of 2 (priority gate, then shortest first)\n  \
             j3  waiting  stage-j3  needs 4000 MiB  [author]\n      \
             2nd of 2 (priority author, then shortest first); the head is j2, it needs 8000 MiB\n\
             machines\n  \
             desk: dedicated · away · filling, 1 running · need 2.0 GiB · free for jobs 12.0 GiB, \
             pressure mem 1 cpu 12 io 3 %, island free, disk job-folder 3.0 GiB, cache 2.5 GiB\n    \
             btrfs: 2.5 GiB unallocated\n"
    );
}

/// [D] pure
#[test]
fn why_lines_indent_each_step_and_say_the_time() {
    let w = Why {
        steps: vec![
            WhyStep {
                job: "c".into(),
                text: "waits for job b".into(),
                eta_s: Some(90),
            },
            WhyStep {
                job: "b".into(),
                text: "joined job a (started by you at 13:46 UTC)".into(),
                eta_s: None,
            },
        ],
        end: None,
        quiet_since: None,
        lines: vec![
            "need: 512 MiB".into(),
            "phase queued start=1 secs=2.0".into(),
        ],
    };
    assert_eq!(
        render_why(&w),
        "c: waits for job b (about 2 min)\n  b: joined job a (started by you at 13:46 UTC)\n\
         need: 512 MiB\nphase queued start=1 secs=2.0\n"
    );
    assert_eq!(
        render_why(&Why {
            steps: vec![],
            end: None,
            quiet_since: None,
            lines: vec![],
        }),
        "no such job, or it has ended\n"
    );
}

/// [D] pure: `jobs reads` names the rule that makes each unit green: a manifest, or the whole-tree pass of a unit that can
/// never be recorded.
#[test]
fn reads_names_the_rule_that_makes_a_unit_green() {
    use runstav::methods::runners::{Reads, UnitReadsRow};
    let row = |unit: &str, recorded: bool, green_by: Option<&str>| UnitReadsRow {
        unit: unit.into(),
        recorded,
        entries: u64::from(recorded),
        losses: vec![],
        aborted: 0,
        green_by: green_by.map(str::to_string),
    };
    let text = render_reads(&Reads {
        outcome: Some("complete".into()),
        units: vec![
            row("a", true, Some("manifest")),
            row("b", false, Some("tree-pass")),
            row("c", false, None),
        ],
        counts: vec![],
        answer_ns: vec![],
    });
    assert!(
        text.contains("a: recorded, 1 entries, green by its manifest"),
        "{text}"
    );
    assert!(
        text.contains("b: not recorded, green by the whole-tree pass (it can never be recorded)"),
        "{text}"
    );
    assert!(text.contains("c: not recorded, it runs again"), "{text}");
}

/// [D] pure (D1): an ended job's reason and the last lines of its log, never "no such job".
#[test]
fn render_why_prints_an_ended_jobs_reason_and_tail() {
    use runstav::methods::runners::{EndReason, JobEnd};
    let w = Why {
        steps: vec![],
        end: Some(JobEnd {
            reason: EndReason::FetchFailed {
                hosts: vec!["github.com:443".into()],
                step: 1,
                steps: 1,
                exit: Some(6),
            },
            at: 100,
            log_tail: vec!["curl: (6) could not resolve host".into()],
            cache: None,
        }),
        quiet_since: None,
        lines: vec![],
    };
    let text = render_why(&w);
    assert!(
        text.contains("ended red: fetch failed (step 1 of 1, exit 6; hosts github.com:443)"),
        "{text}"
    );
    assert!(text.contains("curl: (6) could not resolve host"), "{text}");
    assert!(!text.contains("no such job"), "{text}");
    assert!(!text.contains("compiler cache"), "{text}");
}

/// [D] pure (D7): `jobs why` of a stage that ended names what its compiler cache did, with the rate in percent.
#[test]
fn why_prints_the_cache_hits_of_an_ended_stage() {
    use runstav::methods::runners::{CacheHits, EndReason, JobEnd};
    let w = Why {
        steps: vec![],
        end: Some(JobEnd {
            reason: EndReason::Passed,
            at: 100,
            log_tail: vec![],
            cache: Some(CacheHits {
                hits: 812,
                misses: 40,
                rate_pct: 95,
            }),
        }),
        quiet_since: None,
        lines: vec![],
    };
    let text = render_why(&w);
    assert!(
        text.contains("compiler cache: 812 hits, 40 misses (95%)"),
        "{text}"
    );
}

/// [D] pure (D8): `jobs checks` asks for the list (`--limit N` bounds the ended ones) and prints one row per check:
/// who asked, its stages with their words, the percent of a running stage, and `*` on the critical path.
#[test]
fn jobs_checks_prints_one_row_per_check() {
    saman::entry(|b| {
        use runstav::methods::runners::{CheckLine, Checks, StageCell, StageWord};
        let cwd = Path::new("/w");
        assert_eq!(
            p(&["checks"]).unwrap().request(b, cwd),
            Some(("jobs/checks", json!({})))
        );
        assert_eq!(
            p(&["checks", "--limit", "5"]).unwrap().request(b, cwd),
            Some(("jobs/checks", json!({"limit": 5})))
        );
        assert!(p(&["checks", "--limit", "many"]).is_err());
        assert!(p(&["checks", "extra"]).is_err());
        let cell = |stage: &str, word, percent, secs, critical| StageCell {
            stage: stage.into(),
            job: Some(format!("j-{stage}")),
            word,
            percent,
            secs,
            critical,
        };
        let line = |check: &str, ended, stages| CheckLine {
            check: check.into(),
            submitter: "s7".into(),
            project: "p".into(),
            started: 100,
            ended,
            stages,
        };
        let c = Checks {
            at: at(),
            checks: vec![
                line(
                    "c2",
                    None,
                    vec![
                        cell("build", StageWord::Pass, None, Some(60), true),
                        cell("nextest", StageWord::Running, Some(25), Some(30), true),
                        cell("fmt", StageWord::Cached, None, None, false),
                    ],
                ),
                line(
                    "c1",
                    Some(160),
                    vec![cell("fmt", StageWord::RedInfra, None, Some(3), false)],
                ),
            ],
        };
        let text = render_checks(&c);
        assert_eq!(text.lines().count(), 2, "one row per check: {text}");
        let first = text.lines().next().unwrap();
        assert!(first.contains("c2") && first.contains("s7"), "{first}");
        assert!(first.contains("nextest running 25% 30s *"), "{first}");
        assert!(first.contains("build pass 60s *"), "{first}");
        assert!(first.contains("fmt cached"), "{first}");
        assert!(!first.contains("fmt cached *"), "{first}");
        let second = text.lines().nth(1).unwrap();
        assert!(second.contains("fmt red-infra 3s"), "{second}");
        assert_eq!(
            render_checks(&Checks {
                at: at(),
                checks: vec![]
            }),
            "no checks\n"
        );
    })
    .unwrap();
}

/// [D] pure (D2): a job whose runner is not heard is marked, with since when.
#[test]
fn the_frame_marks_an_unreachable_runners_job() {
    use runstav::methods::exec::Unreachable;
    let mut r = row("j1", ExecStatus::Running, Some("r1"), None);
    r.unreachable = Some(Unreachable {
        runner: "r1".into(),
        since: 3600,
    });
    let s = JobsStatus {
        jobs: vec![r],
        machines: vec![],
        waiters: vec![],
        at: at(),
        next: None,
        remaining: None,
    };
    let text = render_status(&s);
    assert!(text.contains("runner unreachable since"), "{text}");
}

/// [D] pure (D4): a running job with test counts shows them in its frame line.
#[test]
fn the_frame_shows_test_progress() {
    use runstav::methods::runners::TestCounts;
    let mut r = row("j1", ExecStatus::Running, Some("r1"), None);
    r.tests = Some(TestCounts {
        ran: 120,
        total: Some(400),
        failed: 2,
        skipped: 1,
    });
    let s = JobsStatus {
        jobs: vec![r],
        machines: vec![],
        waiters: vec![],
        at: at(),
        next: None,
        remaining: None,
    };
    let text = render_status(&s);
    assert!(text.contains("120/400 tests, 2 failed"), "{text}");
}

/// [D] pure (D4): `jobs why` lists the running tests, with `slow` and `retry N`.
#[test]
fn why_lists_the_running_tests_with_slow_and_retry() {
    use runstav::methods::runners::{RunningTest, TestProgress};
    let p = TestProgress {
        ran: 5,
        total: Some(9),
        failed: 0,
        skipped: 0,
        running: vec![
            RunningTest {
                name: "b t::slow_one".into(),
                since_ms: 75_000,
                slow: true,
                retry: None,
            },
            RunningTest {
                name: "b t::flaky".into(),
                since_ms: 2_000,
                slow: false,
                retry: Some(2),
            },
        ],
    };
    let text = render_tests(&p);
    assert!(text.contains("5/9 tests"), "{text}");
    assert!(text.contains("b t::slow_one"), "{text}");
    let slow = text.lines().find(|l| l.contains("slow_one")).unwrap();
    assert!(slow.contains("slow"), "{slow}");
    let flaky = text.lines().find(|l| l.contains("flaky")).unwrap();
    assert!(flaky.contains("retry 2"), "{flaky}");
    assert!(!flaky.contains("slow"), "{flaky}");
}

/// [D] pure (D5): a quiet job's line says since when it was quiet, and `jobs why` says the same.
#[test]
fn the_frame_shows_quiet_minutes() {
    let mut r = row("j1", ExecStatus::Running, Some("r1"), None);
    r.quiet_since = Some(3600);
    let s = JobsStatus {
        jobs: vec![r],
        machines: vec![],
        waiters: vec![],
        at: at(),
        next: None,
        remaining: None,
    };
    let text = render_status(&s);
    assert!(text.contains("quiet since 01:00Z"), "{text}");
    let w = Why {
        steps: vec![WhyStep {
            job: "j1".into(),
            text: "runs on r1".into(),
            eta_s: None,
        }],
        end: None,
        quiet_since: Some(3600),
        lines: vec![],
    };
    let text = render_why(&w);
    assert!(text.contains("quiet since 01:00Z"), "{text}");
}

fn state(stages: &[(&str, &str, Option<&str>)]) -> CheckState {
    CheckState {
        check: "c1".into(),
        done: true,
        stages: stages
            .iter()
            .map(|(s, st, rc)| StageState {
                stage: (*s).into(),
                job: format!("j-{s}"),
                state: (*st).into(),
                rc: rc.map(String::from),
                log: None,
                outputs: None,
                needs_user: vec![],
                warnings: vec![],
                phases: vec![],
            })
            .collect(),
        ended: None,
    }
}

/// [D] (phase times) the rows of a check's stages are in `summary.txt` after the `rc=` lines: the check's own row, then for
/// each stage its row and its job's rows, with the start as a time of day and the length in seconds; a name that this client
/// does not know is shown as it is; a stage with no rows has no line; a summary with no rows at all is the old one.
#[test]
fn the_summary_has_the_phase_rows_after_the_rc_lines() {
    let mut s = state(&[
        ("build", "pass", Some("0")),
        ("lint", "pass", Some("0")),
        ("doc", "pass", Some("0")),
    ]);
    s.stages[0].phases = vec![
        "queued start=100 secs=30.0".into(),
        "running start=130 secs=70.0".into(),
    ];
    s.stages[1].phases = vec!["a-phase-of-a-newer-runner start=105 secs=10.0".into()];
    let (text, code) = summary_of(&s);
    assert_eq!(code, 0);
    assert_eq!(
        text,
        "build rc=0\nlint rc=0\ndoc rc=0\n\
         phase check check start=100 secs=100.0\n\
         phase build stage start=100 secs=100.0\n\
         phase build queued start=100 secs=30.0\n\
         phase build running start=130 secs=70.0\n\
         phase lint stage start=105 secs=10.0\n\
         phase lint a-phase-of-a-newer-runner start=105 secs=10.0\n"
    );
    let plain = state(&[("build", "pass", Some("0"))]);
    assert_eq!(summary_of(&plain).0, "build rc=0\n");
}

/// [D] A check with no stage ran nothing: it has no result (exit 75) and the summary says why, never an empty pass.
#[test]
fn a_check_with_no_stage_has_no_result() {
    assert_eq!(
        summary_of(&state(&[])),
        ("the check has no stage: nothing ran\n".to_string(), 75)
    );
}

/// [D] What the hub says of a stage (its listing failed, its report has a unit that the listing lacks, no test matched the
/// filter) is in `summary.txt`, each line once, after the `rc=` lines and before the phase rows.
#[test]
fn the_summary_has_what_the_hub_says_of_a_stage() {
    let mut s = state(&[("build", "pass", Some("0")), ("nextest", "fail", Some("1"))]);
    let line = "nextest: listing failed: exit 101: error: no Cargo.toml";
    s.stages[1].warnings = vec![line.into()];
    s.stages[0].phases = vec!["running start=50 secs=5.0".into()];
    let (text, code) = summary_of(&s);
    assert_eq!(code, 1);
    assert!(
        text.starts_with(&format!(
            "build rc=0\nnextest rc=1\n{line}\nphase check check"
        )),
        "{text}"
    );
}

/// [D] A row that is no row is left out; the check's row still spans the rows that read.
#[test]
fn a_phase_line_that_does_not_read_is_left_out_of_the_summary() {
    let mut s = state(&[("build", "pass", Some("0"))]);
    s.stages[0].phases = vec!["garbage".into(), "running start=50 secs=5.0".into()];
    let text = summary_of(&s).0;
    assert!(
        text.contains("phase check check start=50 secs=5.0\n"),
        "{text}"
    );
    assert!(!text.contains("garbage"), "{text}");
}

/// A stage of STATE that waits for the user: its allow command is COMMAND.
fn needing(mut s: CheckState, stage: &str, command: &str) -> CheckState {
    let st = s.stages.iter_mut().find(|x| x.stage == stage).unwrap();
    st.needs_user = vec![runstav::methods::runners::NeedsUser::Allow {
        entry: "net crates.io:443".into(),
        command: command.into(),
    }];
    s
}

/// [D] (the flip: a stage that makes files reaches the caller's OUT; the write-back stages `scenes` and `xtask-bin` are
/// these) an ended stage's outputs folder is copied to `OUT/<stage>/`, with its subfolders, next to its log; a stage
/// with none, and a stage still running, leave no folder
#[test]
fn an_ended_stages_outputs_are_in_out_next_to_its_log() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let outputs = d.path().join("job").join("outputs");
        eitri::fs::create_dir_all(b, outputs.join("shots")).unwrap();
        eitri::fs::write(b, outputs.join("shots").join("a-s1.png"), "png").unwrap();
        eitri::fs::write(b, outputs.join("facts.json"), "{}").unwrap();
        let mut s = state(&[
            ("scenes", "pass", Some("0")),
            ("lock", "pass", Some("0")),
            ("fix", "running on local", None),
        ]);
        s.done = false;
        s.stages[0].outputs = Some(outputs.display().to_string());
        s.stages[2].outputs = Some(outputs.display().to_string());
        let out = d.path().join("out");
        let mut written = vec![];
        write_ended_logs(b, &s, &out, &mut written).unwrap();
        let png = eitri::fs::read_to_string(b, out.join("scenes").join("shots").join("a-s1.png"));
        assert_eq!(png.unwrap_or_default(), "png", "the nested output");
        let facts = eitri::fs::read_to_string(b, out.join("scenes").join("facts.json"));
        assert_eq!(facts.unwrap_or_default(), "{}", "the top output");
        assert!(
            !eitri::fs::present(b, out.join("lock")),
            "a stage with no outputs has no folder"
        );
        assert!(
            !eitri::fs::present(b, out.join("fix")),
            "a running stage has none yet"
        );
    })
    .unwrap();
}

/// [D] (the org hub's step 9: the rust build was red in 27 s while the lint waited, and `--out` stayed empty) a stage's
/// log reaches OUT once the stage ends, before the check does; a stage still queued or running has none yet
#[test]
fn a_red_stages_log_is_in_out_while_the_check_goes_on() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let log = d.path().join("build-log");
        eitri::fs::write(b, &log, "error: failed to write /work/Cargo.lock\n").unwrap();
        let mut s = state(&[("build", "fail", Some("101")), ("lint", "queued", None)]);
        s.done = false;
        s.stages[0].log = Some(log.display().to_string());
        s.stages[1].log = Some(log.display().to_string());
        let out = d.path().join("out");
        let mut written = vec![];
        write_ended_logs(b, &s, &out, &mut written).unwrap();
        let got = eitri::fs::read_to_string(b, out.join("build.log")).unwrap_or_default();
        assert!(got.contains("Cargo.lock"), "the red stage's log: {got:?}");
        assert!(
            !eitri::fs::present(b, out.join("lint.log")),
            "a queued stage has no log yet"
        );
    })
    .unwrap();
}

/// [D] pure
#[test]
fn the_summary_is_stage_rc_lines_and_the_exit_follows_the_worst() {
    let (text, code) = summary_of(&state(&[
        ("fmt", "pass", Some("0")),
        ("clippy", "pass", Some("0")),
    ]));
    assert_eq!((text.as_str(), code), ("fmt rc=0\nclippy rc=0\n", 0));
    let (text, code) = summary_of(&state(&[
        ("fmt", "pass", Some("0")),
        ("nextest", "fail", Some("100")),
    ]));
    assert_eq!((text.as_str(), code), ("fmt rc=0\nnextest rc=100\n", 1));
    // a stage that never reported is no-result, and the check's exit is 75, not 1
    let (text, code) = summary_of(&state(&[
        ("build", "infra: disk", None),
        ("nextest", "fail", Some("100")),
    ]));
    assert_eq!(
        (text.as_str(), code),
        ("build rc=no-result\nnextest rc=100\n", 75)
    );
}

/// [D] pure: a tree that does not compile is a red check (exit 1), also when the hub stopped its other stages for that, and
/// each of them says that it did not run and why; a machine's fault or a person's stop beside it is still no result.
#[test]
fn a_stage_not_run_because_the_tree_does_not_compile_is_a_red_check() {
    let not_run = "stopped: not run: the tree does not compile (stage `clippy`)";
    let red = ("clippy", "fail", Some("1"));
    let build = ("build", not_run, Some("no-result"));
    let (text, code) = summary_of(&state(&[red, build]));
    let want = "clippy rc=1\nbuild rc=no-result\n\
                build: not run: the tree does not compile (stage `clippy`)\n";
    assert_eq!((text.as_str(), code), (want, 1));
    for other in ["infra: disk", "infra: needed job j-x failed", "stopped"] {
        let (text, code) = summary_of(&state(&[red, build, ("deny", other, None)]));
        assert_eq!(code, 75, "{other}: {text}");
    }
}

/// `jobs/status` with nothing in it.
fn no_jobs() -> JobsStatus {
    JobsStatus {
        jobs: vec![],
        machines: vec![],
        waiters: vec![],
        at: straumr::Cursor::start("jobs".into()),
        next: None,
        remaining: None,
    }
}

/// A hub that answers `jobs/check-state` with each of STATES in turn (the last one for good) and says a change
/// after each; after GONE_AFTER calls every call ends as unavailable (the hub went away).
struct FakeHub {
    states: std::collections::VecDeque<CheckState>,
    gone_after: usize,
    calls: usize,
    /// Some: a hub serves again once the client asks to reconnect; none: none ever does.
    back_after: Option<()>,
    reconnects: usize,
    /// The jobs service is down, with this reason, from this reconnect on, though the hub is there.
    down: Option<(usize, &'static str)>,
    /// The calls that are answered after a reconnect.
    then: usize,
    /// The service's process stays the same one: it runs and refuses.
    same: bool,
    pauses: usize,
    /// The methods called, in order (`bus/subscribe` again after a reconnect).
    log: Vec<String>,
}

impl FakeHub {
    fn new(states: std::collections::VecDeque<CheckState>, gone_after: usize) -> FakeHub {
        FakeHub {
            states,
            gone_after,
            calls: 0,
            back_after: None,
            reconnects: 0,
            down: None,
            then: usize::MAX,
            same: false,
            pauses: 0,
            log: vec![],
        }
    }
}

impl CheckHub for FakeHub {
    fn call(&mut self, method: &str, _: Value) -> villa::Result<Value> {
        self.log.push(method.to_string());
        self.calls += 1;
        if self.calls > self.gone_after {
            return Err(villa::Error::unavailable("the hub closed the connection"));
        }
        if method == "jobs/status" {
            return Ok(serde_json::to_value(no_jobs()).unwrap());
        }
        if method != "jobs/check-state" {
            return Ok(json!({}));
        }
        let s = if self.states.len() > 1 {
            self.states.pop_front().unwrap()
        } else {
            self.states[0].clone()
        };
        Ok(serde_json::to_value(s).unwrap())
    }

    fn changed(&mut self) -> villa::Result<()> {
        Ok(())
    }

    fn reconnect(&mut self) -> villa::Result<()> {
        self.reconnects += 1;
        match self.back_after {
            // a hub that came back: its connection answers again, and a subscription is asked for again
            Some(_) => {
                self.calls = 0;
                self.gone_after = self.then;
                Ok(())
            }
            None => Err(villa::Error::unavailable("no hub came back")),
        }
    }

    fn follow(&mut self) -> villa::Result<bool> {
        match self.down {
            Some((from, why)) if self.reconnects >= from => Err(villa::Error::unavailable(why)),
            _ => {
                self.call("bus/subscribe", json!({}))?;
                Ok(self.same && self.reconnects > 0)
            }
        }
    }

    fn pause(&mut self) {
        self.pauses += 1;
    }
}

fn started() -> CheckStarted {
    CheckStarted {
        check: "c1".into(),
        project: "p".into(),
        stages: vec![],
    }
}

/// A hub for `green --run --wait`: `jobs/green` answers each of GREENS in turn, `jobs/check` starts check `c9` of
/// the stages it is given and `jobs/check-state` says it ended with every stage passed. Every call is kept.
struct GreenHub {
    greens: std::collections::VecDeque<Value>,
    calls: Vec<(String, Value)>,
}

impl CheckHub for GreenHub {
    fn call(&mut self, method: &str, params: Value) -> villa::Result<Value> {
        self.calls.push((method.to_string(), params.clone()));
        Ok(match method {
            "jobs/green" => self.greens.pop_front().expect("a jobs/green answer"),
            "jobs/check" => {
                let stages: Vec<Value> = params["stages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|s| json!({"stage": s, "job": format!("j-{}", s.as_str().unwrap())}))
                    .collect();
                json!({"check": "c9", "project": "p", "stages": stages})
            }
            "jobs/check-state" => {
                let mut s = state(&[("clippy", "pass", Some("0"))]);
                s.check = "c9".into();
                serde_json::to_value(s).unwrap()
            }
            _ => json!({}),
        })
    }

    fn changed(&mut self) -> villa::Result<()> {
        Ok(())
    }

    fn reconnect(&mut self) -> villa::Result<()> {
        Err(villa::Error::unavailable("no hub"))
    }

    fn follow(&mut self) -> villa::Result<bool> {
        self.call("bus/subscribe", json!({})).map(|_| false)
    }

    fn pause(&mut self) {}
}

/// [D] `--wait` needs `--run`; with both, the gate is asked without `run` (the client starts and follows the check)
#[test]
fn green_wait_needs_run_and_asks_without_run() {
    saman::entry(|b| {
        assert!(p(&["green", "wt", "--wait"]).is_err());
        let c = p(&["green", "wt", "--run", "--wait", "--tag", "g1"]).unwrap();
        assert_eq!(
            c.request(b, Path::new("/w")),
            Some(("jobs/green", json!({"worktree": "/w/wt", "tag": "g1"})))
        );
    })
    .unwrap();
}

/// [D] (the flip, 2026-12-14: `jobs green --run` started the stages and exited 1 at once) `--run --wait` starts a
/// check of only the missing stages in the gate's role, follows it to its end and asks the gate again: the exit is
/// that last answer's
#[test]
fn green_wait_runs_the_missing_stages_then_asks_again() {
    saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let ask = json!({"worktree": "/w/wt", "tag": "g1"});
            let missing = json!({"missing": [{"stage": "clippy", "unit": ""}, {"stage": "deny", "unit": "."}]});
            let green = json!({"missing": []});
            // something missing: one check of those stages, then green
            let mut hub = GreenHub {
                greens: [missing.clone(), green.clone()].into(),
                calls: vec![],
            };
            let rc = green_wait(b, &mut hub, &ask, Some("g1"), CheckRole::Gate, d.path()).unwrap();
            assert_eq!(rc, 0);
            let checks: Vec<&Value> = hub
                .calls
                .iter()
                .filter(|(m, _)| m == "jobs/check")
                .map(|(_, p)| p)
                .collect();
            assert_eq!(
                checks,
                [&json!({"worktree": "/w/wt", "stages": ["clippy", "deny"], "tag": "g1", "role": "gate"})]
            );
            let greens: Vec<&Value> = hub
                .calls
                .iter()
                .filter(|(m, _)| m == "jobs/green")
                .map(|(_, p)| p)
                .collect();
            assert_eq!(greens, [&ask, &ask], "asked twice, never with run");
            assert!(
                eitri::fs::present(b, d.path().join("g1/summary.txt")),
                "the check's summary is in OUT/TAG"
            );
            // still missing after the check: 1
            let mut hub = GreenHub {
                greens: [missing.clone(), missing.clone()].into(),
                calls: vec![],
            };
            let rc = green_wait(b, &mut hub, &ask, Some("g1"), CheckRole::Gate, d.path()).unwrap();
            assert_eq!(rc, 1);
            // green at once: no check is started
            let mut hub = GreenHub {
                greens: [green].into(),
                calls: vec![],
            };
            let rc = green_wait(b, &mut hub, &ask, None, CheckRole::Gate, d.path()).unwrap();
            assert_eq!(rc, 0);
            assert!(!hub.calls.iter().any(|(m, _)| m == "jobs/check"));
        })
        .unwrap();
}

/// [D] a check that takes many polls to end (longer than any deadline the old client had) ends with its own result:
/// the exit is 0 when every stage passed and not 0 when one failed, however long it ran
#[test]
fn a_followed_check_ends_with_its_own_result_after_many_polls() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        for (last, code) in [
            (state(&[("fmt", "pass", Some("0"))]), 0),
            (
                state(&[("fmt", "pass", Some("0")), ("nextest", "fail", Some("100"))]),
                1,
            ),
        ] {
            let mut running = state(&[("fmt", "queued: waits for artifact", None)]);
            running.done = false;
            let mut states: std::collections::VecDeque<CheckState> =
                std::iter::repeat_n(running, 50).collect();
            states.push_back(last);
            let mut hub = FakeHub::new(states, usize::MAX);
            let got = follow_check(b, &mut hub, &started(), "t", &d.path().join("out"));
            assert_eq!(got.unwrap(), code);
        }
    })
    .unwrap();
}

/// [D] the order of dbg-test2 (2026-12-29: the tag was used again, the tree did not compile, and the first check's
/// `nextest.log` was read as a second failure of a test that had been repaired): the logs and the summary of an earlier check
/// in the same OUT are gone from the start of the next one, also for a stage that does not run or is not asked for; a file
/// that no check made stays
#[test]
fn a_check_in_the_same_out_leaves_no_log_of_the_earlier_one() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let out = d.path().join("out");
        let log = d.path().join("job-log");
        eitri::fs::write(b, &log, "the first check").unwrap();
        let mut first = state(&[
            ("clippy", "pass", Some("0")),
            ("nextest", "fail", Some("100")),
            ("deny", "pass", Some("0")),
        ]);
        for st in &mut first.stages {
            st.log = Some(log.display().to_string());
        }
        let mut hub = FakeHub::new([first].into(), usize::MAX);
        assert_eq!(follow_check(b, &mut hub, &started(), "t", &out).unwrap(), 1);
        for name in ["clippy.log", "nextest.log", "deny.log", "summary.txt"] {
            assert!(
                eitri::fs::present(b, out.join(name)),
                "{name}: the first check's"
            );
        }
        eitri::fs::write(b, out.join("notes.log"), "the caller's own").unwrap();

        let not_run = "stopped: not run: the tree does not compile (stage `clippy`)";
        let mut second = state(&[("clippy", "fail", Some("1")), ("nextest", not_run, None)]);
        eitri::fs::write(b, &log, "the second check").unwrap();
        second.stages[0].log = Some(log.display().to_string());
        let mut hub = FakeHub::new([second].into(), usize::MAX);
        assert_eq!(follow_check(b, &mut hub, &started(), "t", &out).unwrap(), 1);
        let clippy = eitri::fs::read_to_string(b, out.join("clippy.log")).unwrap();
        assert_eq!(clippy, "the second check");
        for name in ["nextest.log", "deny.log"] {
            assert!(
                !eitri::fs::present(b, out.join(name)),
                "{name}: an old log stays"
            );
        }
        assert!(
            eitri::fs::present(b, out.join("notes.log")),
            "no check made it"
        );
    })
    .unwrap();
}

/// [D] a hub that goes away while the check runs ends the follow as unavailable (never as a result), and the exit is
/// 75 with the command that follows
#[test]
fn a_followed_check_ends_as_unavailable_when_the_hub_goes_away() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let mut running = state(&[("fmt", "running on desktop", None)]);
        running.done = false;
        let mut hub = FakeHub::new([running].into(), 4);
        let e = follow_check(b, &mut hub, &started(), "t", &d.path().join("out")).unwrap_err();
        assert_eq!(e.kind(), villa::Kind::Unavailable, "{e:?}");
        assert_eq!(hub.reconnects, 1, "it asked once for a hub to come back");
        assert_eq!(fail_following("c1", e), 75);
    })
    .unwrap();
}

/// [D] (the user, 2026-12-14: an install restarts the hub and `jobs check --wait` exited) a hub that goes away and comes
/// back while the check runs: the follow reconnects, subscribes again and ends with the check's own result
#[test]
fn a_followed_check_follows_the_same_check_across_a_hub_restart() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let mut running = state(&[("fmt", "running on desktop", None)]);
        running.done = false;
        let mut states: std::collections::VecDeque<CheckState> =
            std::iter::repeat_n(running, 3).collect();
        states.push_back(state(&[("fmt", "pass", Some("0"))]));
        let mut hub = FakeHub::new(states, 4);
        hub.back_after = Some(());
        let got = follow_check(b, &mut hub, &started(), "t", &d.path().join("out"));
        assert_eq!(got.unwrap(), 0);
        assert_eq!(hub.reconnects, 1);
        // the check is the same one: its state is asked again by its id, after a new subscription
        let subs = hub.log.iter().filter(|m| *m == "bus/subscribe").count();
        assert_eq!(subs, 2, "{:?}", hub.log);
    })
    .unwrap();
}

/// [D] the jobs service ends too often and is down while the hub goes on: the follow ends, says what the user does and gives
/// the code of a check with no result. It does not ask the live hub again and again
#[test]
fn a_followed_check_ends_when_the_jobs_service_is_down() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let mut running = state(&[("fmt", "running on desktop", None)]);
        running.done = false;
        let done = state(&[("fmt", "pass", Some("0"))]);
        let mut hub = FakeHub::new([running, done].into(), 2);
        hub.back_after = Some(());
        hub.down = Some((1, "it stays down until `drgnx services restart runners`"));
        let got = follow_check(b, &mut hub, &started(), "t", &d.path().join("out"));
        let e = got.expect_err("nobody answers for the check");
        assert_eq!(e.kind(), villa::Kind::Unavailable, "{e:?}");
        assert!(e.message().contains("services restart runners"), "{e:?}");
        assert_eq!(fail_following("c1", e), 75);
        assert_eq!(hub.reconnects, 1);
    })
    .unwrap();
}

/// [D] the live view of the jobs while the jobs service ends, comes back and is then down: the view goes on, follows the
/// tests' progress in the new process too, and ends with the reason
#[test]
fn the_live_view_goes_on_when_the_service_comes_back_and_ends_when_it_is_down() {
    let mut hub = FakeHub::new([].into(), 3);
    hub.back_after = Some(());
    hub.then = 4;
    hub.down = Some((2, "it stays down until `drgnx services restart runners`"));
    let mut shown = 0;
    let e = live_status(&mut hub, "jobs/status", &json!({}), &mut |_| shown += 1);
    assert_eq!(e.kind(), villa::Kind::Unavailable, "{e:?}");
    assert!(e.message().contains("services restart runners"), "{e:?}");
    // two frames before the first end, two after it
    assert_eq!(shown, 4);
    let heard = hub.log.iter().filter(|m| *m == "jobs/tests/subscribe");
    assert_eq!(heard.count(), 2, "{:?}", hub.log);
    assert_eq!(fail_away(e), 75);
}

/// [D] the service is down already when a command starts: a view ends with 75 (no result), as it does later. Every other
/// error, and a single command, keeps its code
#[test]
fn a_view_that_cannot_start_has_no_result() {
    let down = || villa::Error::unavailable("the runners service is down");
    let log = |follow| Sub::Log {
        id: "j".into(),
        follow,
    };
    let status = |once| Sub::Status { once, wide: false };
    assert_eq!(not_started(&log(true), down()), 75);
    assert_eq!(not_started(&status(false), down()), 75);
    assert_eq!(not_started(&log(false), down()), 1);
    assert_eq!(not_started(&status(true), down()), 1);
    assert_eq!(
        not_started(&log(true), villa::Error::invalid("no such job")),
        1
    );
}

/// [D] a jobs service that runs and refuses the calls of a followed check (it has too many): the follow waits a little before
/// each next try, so it never asks without a pause
#[test]
fn a_followed_check_waits_before_it_asks_a_service_that_refuses_again() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let mut running = state(&[("fmt", "running on desktop", None)]);
        running.done = false;
        let done = state(&[("fmt", "pass", Some("0"))]);
        let mut hub = FakeHub::new([running, done].into(), 2);
        hub.back_after = Some(());
        hub.same = true;
        let got = follow_check(b, &mut hub, &started(), "t", &d.path().join("out"));
        assert_eq!(got.unwrap(), 0);
        assert_eq!((hub.reconnects, hub.pauses), (1, 1));
    })
    .unwrap();
}

/// [D] (the install proof, 2026-12-14: `jobs check --wait` waited 55 minutes for a `jobs allow` nobody was told of) a
/// followed check ends, exit 1, once every stage left waits only on the user: the summary names each stage and its command
#[test]
fn a_followed_check_ends_when_every_stage_left_waits_only_on_the_user() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let command = "drgnx jobs allow p net crates.io:443";
        let mut waiting = state(&[
            ("fmt", "pass", Some("0")),
            ("nextest", "queued: held", None),
        ]);
        waiting.stages[0].rc = Some("0".into());
        waiting.done = false;
        let waiting = needing(waiting, "nextest", command);
        // the same state for good: only a follow that ends by itself comes back (the hub goes away after 6 calls)
        let mut hub = FakeHub::new([waiting].into(), 6);
        let out = d.path().join("out");
        let got = follow_check(b, &mut hub, &started(), "t", &out);
        assert_eq!(got.unwrap(), 1);
        let summary =
            String::from_utf8(eitri::fs::read(b, out.join("summary.txt")).unwrap()).unwrap();
        assert!(summary.contains("nextest"), "{summary}");
        assert!(summary.contains(command), "{summary}");
    })
    .unwrap();
}

/// [D] a check with one stage that waits on the user and another that runs goes on: the running one may end it
#[test]
fn a_followed_check_goes_on_while_a_stage_runs_though_another_needs_the_user() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let mut both = state(&[
            ("fmt", "running on desktop", None),
            ("nextest", "queued: held", None),
        ]);
        both.done = false;
        let both = needing(both, "nextest", "drgnx jobs allow p net crates.io:443");
        let mut states: std::collections::VecDeque<CheckState> =
            std::iter::repeat_n(both, 3).collect();
        states.push_back(state(&[
            ("fmt", "pass", Some("0")),
            ("nextest", "pass", Some("0")),
        ]));
        let mut hub = FakeHub::new(states, usize::MAX);
        let got = follow_check(b, &mut hub, &started(), "t", &d.path().join("out"));
        assert_eq!(got.unwrap(), 0);
    })
    .unwrap();
}

/// [D] (the user, 2026-12-14) a check's summary and logs go to a folder the product owns (under the state folder), never
/// into the folder the command runs in; `--out DIR` is kept as given, relative to the working folder
#[test]
fn a_check_writes_to_the_state_folder_unless_out_is_given() {
    let env = Env::new(
        &[(stig::Xdg::State.var(), "/s"), (stig::HOME_VAR, "/h")],
        1000,
    );
    let cwd = Path::new("/w/tree");
    let got = check_out(&env, cwd, None, "t1");
    assert!(got.starts_with("/s/"), "{got:?}");
    assert!(got.ends_with("check/t1"), "{got:?}");
    assert!(!got.starts_with(cwd), "{got:?}");
    assert_eq!(
        check_out(&env, cwd, Some(Path::new("o")), "t1"),
        Path::new("/w/tree/o")
    );
    assert!(default_out_base(&env).starts_with("/s/"));
}

/// [D] pure
#[test]
fn an_infra_stage_is_never_printed_as_a_red_code() {
    // even when the hub sent a code with it
    let (text, _) = summary_of(&state(&[("build", "infra: stuck", Some("1"))]));
    assert_eq!(text, "build rc=no-result\n");
}

/// [D] pure
#[test]
fn bad_args_exit_2() {
    for bad in [
        &["frobnicate"][..],
        &["why"],
        &["why", "a", "b"],
        &["check"],
        &["check", "/w", "--role", "root"],
        &["check", "/w", "--wait", "--detach"],
        &["run"],
        &["run", "--mem", "x", "--", "true"],
        &["run", "--image", "i"],
        &["pin"],
        &["pin", "add"],
        &["pin", "frob", "x"],
        &["pack"],
        &["pack", "show", "a", "b"],
        &["pack", "lint"],
        &["retire"],
        &["artifacts", "--kind"],
    ] {
        assert!(p(bad).is_err(), "{bad:?} should not parse");
    }
}

/// [D] pure (R2): `jobs output WORKTREE STAGE [--path]` asks the hub for the output folder of the stage's pass at the
/// tree's key; it takes a worktree and one stage, and nothing else
#[test]
fn output_asks_for_a_stages_output_folder() {
    saman::entry(|b| {
        let c = p(&["output", "wt", "xtask-bin", "--path"]);
        assert!(c.is_ok(), "{c:?}");
        assert_eq!(
            c.unwrap().request(b, Path::new("/w")),
            Some((
                "jobs/output",
                json!({"worktree": "/w/wt", "stage": "xtask-bin"})
            ))
        );
        assert!(p(&["output", "wt"]).is_err(), "a stage is needed");
        assert!(p(&["output"]).is_err());
        assert!(p(&["output", "wt", "a", "b"]).is_err());
    })
    .unwrap();
}

/// [D] pure: a worktree folder and a commit are both asked of the hub; a commit is frozen from the repository
/// directly, with no worktree made
#[test]
fn a_commit_is_asked_without_a_worktree() {
    saman::entry(|b| {
        let cwd = Path::new("/w");
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let m = |a: &[&str]| p(a).unwrap().request(b, cwd);
        // a commit (hex, and no such folder under the working directory)
        assert_eq!(
            m(&["green", sha]),
            Some(("jobs/green", json!({"commit": sha})))
        );
        // a folder, relative to the working directory
        assert_eq!(
            m(&["green", "wt"]),
            Some(("jobs/green", json!({"worktree": "/w/wt"})))
        );
        // --run and --tag ride along
        assert_eq!(
            m(&["green", "wt", "--run", "--tag", "g1"]),
            Some((
                "jobs/green",
                json!({"worktree": "/w/wt", "run": true, "tag": "g1"})
            ))
        );
        // --role author asks the author's passes; the gate's is the default and is not sent
        assert_eq!(
            m(&["green", "wt", "--role", "author"]),
            Some(("jobs/green", json!({"worktree": "/w/wt", "role": "author"})))
        );
        assert_eq!(
            m(&["green", "wt", "--role", "gate"]),
            Some(("jobs/green", json!({"worktree": "/w/wt"})))
        );
        assert!(p(&["green", "wt", "--role", "x"]).is_err());
        assert!(p(&["green"]).is_err());
        assert!(p(&["green", "a", "b"]).is_err());
        assert!(p(&["green", "wt", "--wat"]).is_err());
    })
    .unwrap();
}

/// [D] pure
#[test]
fn check_takes_stage_words_tag_and_flags() {
    saman::entry(|b| {
        let c = p(&[
            "check",
            "wt",
            "tag=ra2",
            "fmt",
            "nextest=a,b",
            "--fresh",
            "--out",
            "o",
            "--detach",
        ])
        .unwrap();
        assert_eq!(
            c.sub,
            Sub::Check {
                worktree: "wt".into(),
                tag: Some("ra2".into()),
                stages: vec!["fmt".into(), "nextest=a,b".into()],
                wait: false,
                out: Some("o".into()),
                fresh: true,
                role: CheckRole::Author,
                image: None,
                priority: None,
            }
        );
        let (m, params) = c.request(b, Path::new("/w")).unwrap();
        assert_eq!(m, "jobs/check");
        assert_eq!(
            params,
            json!({"worktree": "/w/wt", "stages": ["fmt", "nextest=a,b"], "tag": "ra2", "fresh": true})
        );
        // waiting is the default; a gate is asked for by name
        let g = p(&["check", "/abs", "quick", "--role", "gate"]).unwrap();
        assert!(matches!(
            &g.sub,
            Sub::Check {
                wait: true,
                role: CheckRole::Gate,
                ..
            }
        ));
        assert_eq!(
            g.request(b, Path::new("/w")).unwrap().1,
            json!({"worktree": "/abs", "stages": ["quick"], "role": "gate"})
        );
    }).unwrap();
}

/// [D] pure
#[test]
fn run_is_a_container_job_capped_by_mem() {
    saman::entry(|b| {
        let c = p(&[
            "run",
            "--machine",
            "r1",
            "--mem",
            "2048",
            "--feature",
            "ptrace",
            "--feature",
            "x",
            "--image",
            "ci",
            "--",
            "make",
            "-j4",
        ])
        .unwrap();
        let (m, params) = c.request(b, Path::new("/w")).unwrap();
        assert_eq!(m, "exec/start");
        assert_eq!(
            params,
            json!({
                "argv": ["make", "-j4"], "cwd": "/w", "kind": "container", "image": "ci", "machine": "r1",
                "mem_mib": 2048, "features": ["ptrace", "x"], "heavy": true
            })
        );
        let light = p(&["run", "--light", "--image", "ci", "--", "true"]).unwrap();
        let (_, params) = light.request(b, Path::new("/w")).unwrap();
        assert_eq!(params["heavy"], json!(false));
        assert!(
            params.get("memory_max").is_none()
                && params.get("mem_mib").is_none()
                && params.get("machine").is_none()
        );
    }).unwrap();
}

/// [D] pure (Task 31): `--wall MIN` is the job's time box in seconds
#[test]
fn run_wall_is_the_time_box() {
    saman::entry(|b| {
        let c = p(&["run", "--image", "ci", "--wall", "90", "--", "true"]).unwrap();
        let (_, params) = c.request(b, Path::new("/w")).unwrap();
        assert_eq!(params["timebox_s"], json!(5400));
        assert!(p(&["run", "--image", "ci", "--wall", "x", "--", "true"]).is_err());
        assert!(p(&["run", "--image", "ci", "--wall", "0", "--", "true"]).is_err());
        let none = p(&["run", "--image", "ci", "--", "true"]).unwrap();
        assert!(
            none.request(b, Path::new("/w"))
                .unwrap()
                .1
                .get("timebox_s")
                .is_none()
        );
    })
    .unwrap();
}

/// [D] pure (Task 31): the shim's words are the CLI's: `full=1` is `--fresh`, `image=X` is `--image X`, `tag=T`
/// stays, and the stage words ride along
#[test]
fn the_shims_words_map_to_flags() {
    saman::entry(|b| {
        let c = p(&[
            "check",
            "wt",
            "tag=t1",
            "full=1",
            "image=ci-x",
            "fmt",
            "clippy",
        ])
        .unwrap();
        let (m, params) = c.request(b, Path::new("/w")).unwrap();
        assert_eq!(m, "jobs/check");
        assert_eq!(
            params,
            json!({
                "worktree": "/w/wt", "stages": ["fmt", "clippy"], "tag": "t1", "fresh": true, "image": "ci-x"
            })
        );
        // the option form is the same
        let o = p(&["check", "wt", "--image", "ci-x", "--fresh", "fmt"]).unwrap();
        assert_eq!(
            o.request(b, Path::new("/w")).unwrap().1,
            json!({"worktree": "/w/wt", "stages": ["fmt"], "fresh": true, "image": "ci-x"})
        );
        // `full=0` is not a fresh run, and a word that is not 0 or 1 is refused
        let z = p(&["check", "wt", "full=0", "fmt"]).unwrap();
        assert!(z.request(b, Path::new("/w")).unwrap().1.get("fresh").is_none());
        assert!(p(&["check", "wt", "full=2", "fmt"]).is_err());
        assert!(p(&["check", "wt", "image=", "fmt"]).is_err());
    }).unwrap();
}

/// [D] pure (Task 31): no stage word is the project's default pipeline, which the hub expands
#[test]
fn check_with_no_words_is_the_default_pipeline() {
    saman::entry(|b| {
        let c = p(&["check", "wt", "tag=t"]).unwrap();
        let (_, params) = c.request(b, Path::new("/w")).unwrap();
        assert_eq!(params["stages"], json!([]));
        assert_eq!(params["tag"], json!("t"));
        assert!(p(&["check"]).is_err(), "a worktree is still needed");
    })
    .unwrap();
}

/// [D] pure (Task 31): `prune` alone prunes the records, and `wincheck` runs alone
#[test]
fn prune_and_wincheck_run_alone() {
    let prune = p(&["check", "wt", "prune"]).unwrap();
    assert_eq!(prune.sub, Sub::RecordsPrune);
    assert!(p(&["check", "wt", "prune", "fmt"]).is_err());
    assert!(p(&["check", "wt", "wincheck", "fmt"]).is_err());
    // wincheck alone is a stage like any other
    let w = p(&["check", "wt", "wincheck"]).unwrap();
    assert!(matches!(&w.sub, Sub::Check { stages, .. } if stages == &["wincheck".to_string()]));
}

/// [D] pure
#[test]
fn every_other_subcommand_maps_to_its_method() {
    saman::entry(|b| {
        let cwd = Path::new("/w");
        let m = |a: &[&str]| p(a).unwrap().request(b, cwd);
        let all = json!({"limit": runstav::methods::runners::JOBS_STATUS_MAX_LIMIT});
        assert_eq!(m(&[]), Some(("jobs/status", all.clone())));
        assert_eq!(m(&["--once"]), Some(("jobs/status", all)));
        assert_eq!(m(&["why", "j1"]), Some(("jobs/why", json!({"id": "j1"}))));
        assert_eq!(m(&["stop", "j1"]), Some(("exec/stop", json!({"id": "j1"}))));
        assert_eq!(
            m(&["log", "j1"]),
            Some(("exec/log", json!({"id": "j1", "tail_bytes": 65536})))
        );
        assert_eq!(
            m(&["history", "unit"]),
            Some(("jobs/history", json!({"job": "unit"})))
        );
        assert_eq!(
            m(&["--history", "unit"]),
            Some(("jobs/history", json!({"job": "unit"})))
        );
        assert_eq!(
            m(&["peaks", "j1", "--top", "5", "--over", "3G"]),
            Some((
                "jobs/peaks",
                json!({"job": "j1", "limit": 5, "over_mib": 3072})
            ))
        );
        assert_eq!(
            m(&["peaks", "--cursor", "7b7d"]),
            Some(("jobs/peaks", json!({"cursor": "7b7d"})))
        );
        assert_eq!(m(&["peaks"]), Some(("jobs/peaks", json!({}))));
        assert_eq!(m(&["disk"]), Some(("jobs/disk", json!({}))));
        assert_eq!(
            m(&["disk", "--days", "3"]),
            Some(("jobs/disk", json!({"days": 3})))
        );
        assert!(p(&["disk", "--days", "week"]).is_err());
        assert!(p(&["peaks", "--over", "lots"]).is_err());
        assert_eq!(
            m(&["pin", "add", "k1"]),
            Some(("jobs/pin", json!({"id": "k1", "on": true})))
        );
        assert_eq!(
            m(&["pin", "rm", "k1"]),
            Some(("jobs/pin", json!({"id": "k1", "on": false})))
        );
        assert_eq!(m(&["pin", "list"]), Some(("jobs/pin", json!({}))));
        assert_eq!(m(&["artifacts"]), Some(("jobs/artifacts", json!({}))));
        assert_eq!(
            m(&["artifacts", "--kind", "image"]),
            Some(("jobs/artifacts", json!({"kind": "image"})))
        );
        assert_eq!(
            m(&["artifacts", "--offset", "256"]),
            Some(("jobs/artifacts", json!({"offset": 256})))
        );
        // these work here, not by one hub call
        assert_eq!(m(&["pack", "show"]), None);
        assert_eq!(m(&["pack", "lint", "f.toml"]), None);
    })
    .unwrap();
}

/// [D] pure: `jobs allow` warns when it adds a `net` suffix of fewer than three labels, and for nothing else
#[test]
fn allow_warns_for_a_short_net_suffix_only() {
    assert!(allow_warning("net", Some("*.hf.co:443"), true).is_some());
    assert_eq!(allow_warning("net", Some("*.cdn.hf.co:443"), true), None);
    assert_eq!(allow_warning("net", Some("hf.co:443"), true), None);
    assert_eq!(allow_warning("net", Some("*.hf.co:443"), false), None);
    assert_eq!(allow_warning("host", Some("*.hf.co:443"), true), None);
    assert_eq!(allow_warning("net", None, true), None);
}

/// [D] pure: `jobs allow PROJECT image any` says what it opens and how to end it; a digest, a removal and a read say nothing
#[test]
fn allow_warns_what_image_any_opens() {
    let w = allow_warning("image", Some("any"), true).unwrap_or_default();
    for word in ["every image", "pack", "--rm"] {
        assert!(w.contains(word), "{word}: {w}");
    }
    assert_eq!(w.lines().count(), 1, "one warning: {w}");
    let digest = format!("sha256:{}", "a".repeat(64));
    assert_eq!(allow_warning("image", Some(&digest), true), None);
    assert_eq!(allow_warning("image", Some("any"), false), None);
    assert_eq!(allow_warning("image", None, true), None);
}

/// [D] pure (Task 23): the commands that register a project and allow what its jobs may pull or run, which the
/// user must run by hand (the hub's methods `jobs/project-add`, `jobs/project-list` and `jobs/allow`)
#[test]
fn a_project_is_added_listed_and_its_allow_list_changed() {
    saman::entry(|b| {
        let cwd = Path::new("/w");
        let m = |a: &[&str]| p(a).unwrap().request(b, cwd);
        assert_eq!(
            m(&["project", "add", "drgnx"]),
            Some(("jobs/project-add", json!({"path": "/w/drgnx"})))
        );
        assert_eq!(
            m(&["project", "add", "/r/x", "--name", "drgnx"]),
            Some(("jobs/project-add", json!({"path": "/r/x", "name": "drgnx"})))
        );
        assert_eq!(
            m(&["project", "list"]),
            Some(("jobs/project-list", json!({})))
        );
        assert_eq!(
            m(&["project", "remove", "p1"]),
            Some(("jobs/project-remove", json!({"id": "p1"})))
        );
        assert_eq!(
            m(&["allow", "p1", "image", "r/i@sha256:ab"]),
            Some((
                "jobs/allow",
                json!({"project": "p1", "class": "image", "value": "r/i@sha256:ab", "on": true})
            ))
        );
        assert_eq!(
            m(&["allow", "p1", "image", "r/i@sha256:ab", "--rm"]),
            Some((
                "jobs/allow",
                json!({"project": "p1", "class": "image", "value": "r/i@sha256:ab", "on": false})
            ))
        );
        // no value: the list is read
        assert_eq!(
            m(&["allow", "p1", "host"]),
            Some((
                "jobs/allow",
                json!({"project": "p1", "class": "host", "on": true})
            ))
        );
        for bad in [
            &["project"][..],
            &["project", "add"],
            &["project", "add", "a", "b"],
            &["project", "list", "x"],
            &["project", "drop"],
            &["project", "remove"],
            &["allow", "p1"],
            &["allow", "p1", "image", "a", "b"],
            &["allow", "p1", "image", "--rm"],
        ] {
            assert!(p(bad).is_err(), "{bad:?}");
        }
    })
    .unwrap();
}

/// [D] pure
#[test]
fn follow_and_json_are_flags() {
    assert!(matches!(
        p(&["log", "j1", "-f"]).unwrap().sub,
        Sub::Log { follow: true, .. }
    ));
    assert!(p(&["why", "j1", "--json"]).unwrap().json);
}

const PACK: &str = r#"jobs = 1
project = "hello"

[[stage]]
name = "lint"
run = ["true"]
host = true
"#;

/// [D] pure
#[test]
fn pack_lint_prints_file_and_line() {
    assert!(pack_lint(PACK, ".drgnx/jobs.toml").is_empty());
    let bad = PACK.replace("run = [\"true\"]", "run = [\"true\"]\nbogus = 1");
    let lines = pack_lint(&bad, ".drgnx/jobs.toml");
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].starts_with(".drgnx/jobs.toml:") && lines[0].contains("bogus"),
        "{}",
        lines[0]
    );
    // the line is the key's own
    assert!(lines[0].starts_with(".drgnx/jobs.toml:7:"), "{}", lines[0]);
}

/// [D] pure: `pack schema` takes no argument and prints this binary's pack schema, the text of an install contract
#[test]
fn pack_schema_prints_the_readers_schema_as_the_contract_file_takes_it() {
    assert!(matches!(
        p(&["pack", "schema"]).unwrap().sub,
        Sub::PackSchema
    ));
    assert!(p(&["pack", "schema", "extra"]).is_err());
    let printed: vordr::contract::PackSchema = serde_json::from_str(&pack_schema()).unwrap();
    assert_eq!(printed, vordr::contract::schema());
    assert!(
        printed.version >= 1 && !printed.stage.is_empty(),
        "{printed:?}"
    );
}

/// [D] pure: a cache of the preset that a stage does not get is shown with why and the line to write, and a word that no
/// program reads with its line; a stage that names its caches shows neither
#[test]
fn pack_show_names_the_caches_a_stage_does_not_get_and_the_words_nobody_reads() {
    let text = format!(
        "{PACK}\n[[stage]]\nname = \"build\"\nrun = [\"cargo\", \"build\"]\nhost = true\npreset = \"cargo\"\n\
         split = \"units\"\nunits = {{ command = [\"l\"], reader = \"lines\", nme = \"x\" }}\n"
    );
    let show = |text: &str| {
        pack_show(&leidangr::runners::jobpack::Found {
            pack: vordr::jobs::load(text, ".drgnx/jobs.toml").unwrap(),
            from_overlay: Default::default(),
            base_net: Default::default(),
        })
    };
    let out = show(&text);
    assert!(
        out.contains(
            "the preset's cache sccache is not mounted: it needs sccache in the image (to use it: caches = [\"sccache\"])"
        ),
        "{out}"
    );
    assert!(
        out.contains("note: .drgnx/jobs.toml:15: `nme` of the units: no program reads it"),
        "{out}"
    );
    let quiet = text
        .replace("host = true\npreset", "host = true\ncaches = []\npreset")
        .replace(", nme = \"x\"", "");
    let out = show(&quiet);
    assert!(
        !out.contains("not mounted") && !out.contains("note:"),
        "{out}"
    );
}

/// [D] pure
#[test]
fn pack_show_marks_overlay_replacements() {
    saman::entry(|b2| {
        use forseti::Role;
        use leidangr::runners::jobpack::{self, Source};
        struct S(&'static str, &'static str);
        impl Source for S {
            fn tree(&self, _b: &saman::Blocking) -> villa::Result<Option<String>> {
                Ok(Some(self.0.into()))
            }
            fn base(&self, _b: &saman::Blocking) -> villa::Result<Option<String>> {
                Ok(Some(self.0.into()))
            }
            fn overlay(&self, _b: &saman::Blocking) -> villa::Result<Option<String>> {
                Ok(Some(self.1.into()))
            }
            fn presets(&self, _role: Role) -> villa::Result<Vec<(String, String)>> {
                Ok(vec![])
            }
            fn base_files(&self) -> &dyn leidangr::runners::netid::Files {
                &leidangr::runners::netid::NoFiles
            }
        }
        let overlay = r#"jobs = 1
project = "hello"

[[stage]]
name = "lint"
run = ["true", "--strict"]
host = true

[[stage]]
name = "island"
run = ["true"]
host = true
lane = "timing"
"#;
        let found = jobpack::discover(b2, Role::Author, &S(PACK, overlay))
            .unwrap()
            .unwrap();
        let text = pack_show(&found);
        let line = |name: &str| {
            text.lines()
                .find(|l| l.contains(name))
                .unwrap_or_default()
                .to_string()
        };
        assert!(
            line("stage lint").contains("replaced by the overlay"),
            "{text}"
        );
        assert!(
            line("stage island").contains("added by the overlay"),
            "{text}"
        );
        assert!(text.contains("project hello"), "{text}");
        // an entry nobody touched is unmarked
        let plain = jobpack::discover(
            b2,
            Role::Author,
            &S(PACK, "jobs = 1\nproject = \"hello\"\n"),
        )
        .unwrap()
        .unwrap();
        assert!(
            !pack_show(&plain).contains("overlay"),
            "{}",
            pack_show(&plain)
        );
    })
    .unwrap();
}

fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) {
    let out = stofn::proc::Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .output(b)
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// [D] pure (a temp repository)
#[test]
fn retire_refuses_a_dirty_worktree() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        eitri::fs::create_dir_all(b, &repo).unwrap();
        git(b, &repo, &["init", "-q", "-b", "main"]);
        eitri::fs::write(b, repo.join("a.txt"), "a").unwrap();
        git(b, &repo, &["add", "."]);
        git(b, &repo, &["commit", "-q", "-m", "one"]);
        let clean = dir.path().join("clean");
        let dirty = dir.path().join("dirty");
        git(
            b,
            &repo,
            &["worktree", "add", "-q", "-b", "c", clean.to_str().unwrap()],
        );
        git(
            b,
            &repo,
            &["worktree", "add", "-q", "-b", "d", dirty.to_str().unwrap()],
        );
        eitri::fs::write(b, dirty.join("new.txt"), "unsaved").unwrap();
        let e = remove_worktree(b, &dirty).unwrap_err().to_string();
        assert!(
            eitri::fs::present(b, dirty.join("new.txt")),
            "a dirty worktree is left alone: {e}"
        );
        assert!(
            e.contains("untracked") || e.contains("modified") || e.contains("changes"),
            "{e}"
        );
        remove_worktree(b, &clean).unwrap();
        assert!(!eitri::fs::present(b, &clean));
    })
    .unwrap();
}

/// [D] (the commit hook runs `OUT/xtask-bin/xtask-out/xtask`: the `--out` copy wrote it 0644 and the hook could not run
/// it) the files of a stage's outputs copied into `--out` keep their mode: an executable output stays executable, a plain
/// file stays plain, in folders too
#[test]
fn the_outputs_copied_into_out_keep_their_mode() {
    use std::os::unix::fs::PermissionsExt;
    saman::entry(|b| {
        let tmp = tempfile::tempdir().unwrap();
        let from = tmp.path().join("from");
        let to = tmp.path().join("to");
        eitri::fs::create_dir_all(b, from.join("xtask-out")).unwrap();
        for (name, mode) in [("xtask-out/xtask", 0o755), ("xtask-out/notes.txt", 0o644)] {
            let at = from.join(name);
            eitri::fs::write(b, &at, "x").unwrap();
            eitri::fs::set_permissions(b, &at, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        copy_tree(b, &from, &to).unwrap();
        let mode = |name: &str| {
            eitri::fs::metadata(b, to.join(name))
                .unwrap()
                .permissions()
                .mode()
                & 0o777
        };
        assert_eq!(mode("xtask-out/xtask"), 0o755);
        assert_eq!(mode("xtask-out/notes.txt"), 0o644);
    })
    .unwrap();
}

/// [D] pure (batch 10, item 4): `jobs move`, `jobs start --force` and `jobs project send` make their wire requests, and
/// refuse the arguments that name no machine, no force, or no send mode word of three
#[test]
fn a_job_is_moved_forced_and_a_project_sends_by_mode() {
    saman::entry(|b| {
        let cwd = Path::new("/w");
        let m = |a: &[&str]| p(a).unwrap().request(b, cwd);
        assert_eq!(
            m(&["move", "x1", "--machine", "desktop"]),
            Some(("jobs/move", json!({"job": "x1", "machine": "desktop"})))
        );
        assert_eq!(
            m(&["move", "x1", "--machine", "desktop", "--restart"]),
            Some((
                "jobs/move",
                json!({"job": "x1", "machine": "desktop", "restart": true})
            ))
        );
        assert_eq!(
            m(&["start", "x1", "--force"]),
            Some(("jobs/force", json!({"job": "x1"})))
        );
        assert_eq!(
            m(&["project", "send", "p1", "none"]),
            Some((
                "jobs/project-send",
                json!({"project": "p1", "mode": "none"})
            ))
        );
        for bad in [
            &["move", "x1"][..],
            &["move", "--machine", "local"],
            &["start", "x1"],
            &["start", "--force"],
            &["project", "send", "p1"],
            &["project", "send", "p1", "all", "x"],
        ] {
            assert!(p(bad).is_err(), "{bad:?}");
        }
    })
    .unwrap();
}

/// [D] pure: `jobs reads J [--unit U]` asks `jobs/reads` for the job, and for one unit when it names one
#[test]
fn jobs_reads_parses_its_unit() {
    saman::entry(|b| {
        let cwd = Path::new("/w");
        let m = |a: &[&str]| p(a).ok().and_then(|c| c.request(b, cwd));
        assert_eq!(
            m(&["reads", "j1", "--unit", "hrafn"]),
            Some(("jobs/reads", json!({"id": "j1", "unit": "hrafn"})))
        );
        assert_eq!(
            m(&["reads", "j1"]),
            Some(("jobs/reads", json!({"id": "j1"})))
        );
        assert!(p(&["reads"]).is_err(), "a job id is needed");
    })
    .unwrap();
}

/// [D] pure: compare mode is gone: `jobs compare` is no subcommand
#[test]
fn jobs_compare_is_an_unknown_subcommand() {
    assert!(p(&["compare", "j1"]).is_err());
}
