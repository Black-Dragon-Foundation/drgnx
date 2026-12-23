//! The phases of an attempt whose stage has output keys (unit keys, batch 5): the build first when the hub's plan asks
//! for it, the programs listed and hashed, the second `units`, the view table, the run.
//!
//! test-pattern: [D] `serve` driven by hand with the fake platform.

use super::*;
use crate::proto::{OutputSpec, ProgramDigest, Then, UnitsPhase};
use crate::viewtable::{ExeEntry, MOUNTS_FILE, MountClasses, entry_name};
use forseti::unitkey::{ProgramKind, UnitView, Unkeyed};

const SHA: &str = "ab";
const EXE: &str = "/work/out/debug/deps/a-1";

fn sha() -> String {
    SHA.repeat(32)
}

fn output() -> OutputSpec {
    OutputSpec {
        build: vec!["b".into()],
        executables: vec!["exes".into()],
        view_hook_env: Some("RUNNER_VAR".into()),
        view_skip_args: vec!["--list".into()],
        lists: Some("/work/out/lists".into()),
    }
}

/// What the runner runs in the build phase: the lists of an earlier attempt go, then the stage's build.
fn build_phase() -> Vec<Vec<String>> {
    [&["rm", "-rf", "--", "/work/out/lists"][..], &["b"][..]]
        .iter()
        .map(|argv| argv.iter().map(|a| a.to_string()).collect())
        .collect()
}

fn the_log(b: &saman::Blocking, d: &Path) -> String {
    let dir = attempts::dir(&d.join("root"), "j1", 1);
    eitri::read_string(b, &dir.join(attempts::LOG), eitri::SMALL_FILE).unwrap()
}

fn verdict(b: &saman::Blocking, d: &Path) -> Verdict {
    let dir = attempts::dir(&d.join("root"), "j1", 1);
    crate::linux::result::ResultJson::read(b, &dir)
        .unwrap()
        .verdict
}

fn classes() -> MountClasses {
    MountClasses {
        tree: "/work".into(),
        out_root: "/work/out".into(),
        git: vec![],
        hidden: vec![],
        scratch: vec!["/tmp".into()],
        skip_args: vec!["--list".into()],
    }
}

/// A runner that makes views, with the listing of unit `a` and its one test program EXE.
fn runner(b: &saman::Blocking, d: &Path) -> (Serve<Out>, Out, Shared<Calls>) {
    let (mut s, out, calls, _) = serve(b, d);
    {
        let mut c = saman::lock(&calls);
        c.view = true;
        c.output_keys = true;
        c.units = Some("a crates/a\n".into());
        c.answers = vec![
            ("exes".into(), format!("a\ttest\t{EXE}\n")),
            ("sha256sum".into(), format!("{}  {EXE}\n", sha())),
        ];
        c.classes = Some(classes());
    }
    offered_with_output(b, &mut s, &out, Some(vec!["list".into()]), Some(output()));
    let frames = out.take();
    assert!(
        matches!(
            frames.as_slice(),
            [Frame::Units {
                phase: UnitsPhase::Listed,
                err: None,
                ..
            }]
        ),
        "{frames:?}"
    );
    (s, out, calls)
}

fn plan_build() -> Frame {
    Frame::UnitsPlan {
        r: jr(),
        why: None,
        argv: None,
        skip: false,
        then: Some(Then::Build),
        views: vec![],
    }
}

fn view_a() -> UnitView {
    UnitView {
        unit: "a".into(),
        tree: vec!["crates/a".into()],
        git: false,
        outputs: vec![],
        exes: vec![("debug/deps/a-1".into(), sha())],
    }
}

fn plan_run(views: Vec<UnitView>) -> Frame {
    Frame::UnitsPlan {
        r: jr(),
        why: None,
        argv: Some(vec!["run".into(), "a".into()]),
        skip: false,
        then: None,
        views,
    }
}

/// The plan that runs the job as it is, because of WHY.
fn plan_whole(why: &str, views: Vec<UnitView>) -> Frame {
    Frame::UnitsPlan {
        r: jr(),
        why: Some(why.into()),
        argv: None,
        skip: false,
        then: None,
        views,
    }
}

/// [D] An output-keyed stage that names no listing command gets an error for its listing, never an empty list; a stage with
/// declared keys and no units has the one unit, the project, so its empty listing is right.
#[test]
fn an_output_keyed_stage_with_no_listing_command_is_an_error() {
    saman::entry(|b| {
        for (output, fails) in [(Some(output()), true), (None, false)] {
            let d = tempfile::tempdir().unwrap();
            let (mut s, out, calls, _) = serve(b, d.path());
            saman::lock(&calls).output_keys = true;
            offered_with_output(b, &mut s, &out, Some(vec![]), output);
            match out.take().as_slice() {
                [Frame::Units { text, err, .. }] => {
                    assert_eq!(text, "");
                    assert_eq!(err.is_some(), fails, "{err:?}");
                }
                other => panic!("{other:?}"),
            }
            assert!(saman::lock(&calls).listed.is_empty(), "nothing to run");
        }
    })
    .unwrap();
}

/// [D] A plan that asks for the build runs the stage's build, lists the programs, hashes them and answers `units` with
/// `phase: built`: each program with its sha256 and its path relative to the output folder. The attempt then waits.
#[test]
fn a_then_build_runs_the_build_then_sends_the_digests() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls) = runner(b, d.path());
        s.handle(b, plan_build());
        let frames = out.take();
        match frames.as_slice() {
            [
                Frame::Units {
                    phase: UnitsPhase::Built,
                    programs,
                    no_key,
                    err: None,
                    ..
                },
            ] => {
                assert_eq!(
                    programs,
                    &vec![ProgramDigest {
                        unit: "a".into(),
                        kind: ProgramKind::Test,
                        path: "debug/deps/a-1".into(),
                        sha256: sha(),
                    }]
                );
                assert!(no_key.is_empty(), "{no_key:?}");
            }
            other => panic!("no second units: {other:?}"),
        }
        let c = saman::lock(&calls);
        assert_eq!(c.built, build_phase(), "the build ran once");
        assert!(c.launched.is_empty(), "it waits for the second plan");
    })
    .unwrap();
}

/// [D] A build that exits with a code that is not zero ends the attempt red with the build's log, sends no second
/// `units` and never launches the job.
#[test]
fn a_red_build_ends_the_attempt_red_and_sends_no_second_units() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls) = runner(b, d.path());
        saman::lock(&calls).build_fails = true;
        s.handle(b, plan_build());
        assert!(
            !out.take().iter().any(|f| matches!(f, Frame::Units { .. })),
            "a second units after a red build"
        );
        assert!(saman::lock(&calls).launched.is_empty());
        let dir = attempts::dir(&d.path().join("root"), "j1", 1);
        let result = crate::linux::result::ResultJson::read(b, &dir).unwrap();
        assert_eq!(result.verdict, Verdict::Red);
        let log = eitri::read_string(b, &dir.join(attempts::LOG), eitri::SMALL_FILE).unwrap();
        assert!(log.contains("the fake's build log"), "{log}");
    })
    .unwrap();
}

/// [D] A listed path that is outside the output folder, or that the hash did not name, is no key for its unit
/// (`ProgramUnknown(path)`): the digests carry no program of it.
#[test]
fn a_path_outside_the_outputs_is_program_unknown() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls) = runner(b, d.path());
        saman::lock(&calls).answers[0].1 = "a\ttest\t/elsewhere/a-1\n".into();
        s.handle(b, plan_build());
        match out.take().as_slice() {
            [
                Frame::Units {
                    phase: UnitsPhase::Built,
                    programs,
                    no_key,
                    ..
                },
            ] => {
                assert!(programs.is_empty(), "{programs:?}");
                assert_eq!(
                    no_key,
                    &vec![(
                        "a".to_string(),
                        Unkeyed::ProgramUnknown("/elsewhere/a-1".into())
                    )]
                );
            }
            other => panic!("{other:?}"),
        }
    })
    .unwrap();
}

/// [D] The files that the runner writes into the view table hold the `UnitView`s of the plan unchanged (the runner adds
/// and drops no entry), and the launch of phase B mounts that folder.
#[test]
fn the_table_holds_exactly_the_plans_views() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls) = runner(b, d.path());
        s.handle(b, plan_build());
        out.take();
        s.handle(b, plan_run(vec![view_a()]));
        let table = saman::lock(&calls)
            .view_tables
            .last()
            .cloned()
            .flatten()
            .expect("phase B has a view table");
        let bytes = eitri::fs::read(b, table.join(entry_name(Path::new(EXE)))).unwrap();
        let entry: ExeEntry = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(entry.sha256, sha());
        assert_eq!(entry.view, view_a(), "the plan's view, unchanged");
        let mounts: MountClasses =
            serde_json::from_slice(&eitri::fs::read(b, table.join(MOUNTS_FILE)).unwrap()).unwrap();
        assert_eq!(mounts.out_root, "/work/out");
        assert_eq!(eitri::fs::read_dir(b, &table).unwrap().count(), 2);
    })
    .unwrap();
}

/// [D] Phase B runs the hub's planned command with the preset's variable set to the wrapper, and builds nothing.
#[test]
fn phase_b_has_the_view_hook_and_no_build() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls) = runner(b, d.path());
        s.handle(b, plan_build());
        out.take();
        s.handle(b, plan_run(vec![view_a()]));
        assert!(matches!(out.take().first(), Some(Frame::Started { .. })));
        let c = saman::lock(&calls);
        assert_eq!(c.commands, vec![vec!["run".to_string(), "a".to_string()]]);
        let env = c.envs.last().unwrap();
        assert!(
            env.contains(&("RUNNER_VAR".to_string(), "/run/drgnx/view".to_string())),
            "{env:?}"
        );
        assert_eq!(c.built, build_phase(), "no second build");
    })
    .unwrap();
}

/// [D] A built attempt that the hub never answers runs whole at the deadline, with no view.
#[test]
fn a_built_attempt_with_no_plan_runs_whole_at_the_deadline() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls) = runner(b, d.path());
        s.handle(b, plan_build());
        out.take();
        for p in s.parked.values_mut() {
            if let Some(since) = p.since_mut() {
                *since = 0;
            }
        }
        s.units_unparked();
        assert!(matches!(out.take().first(), Some(Frame::Started { .. })));
        let c = saman::lock(&calls);
        assert_eq!(c.commands, vec![super::super::tests_spec().command]);
        assert_eq!(
            c.view_tables,
            vec![None],
            "no view for a run that no plan made"
        );
    })
    .unwrap();
}

/// [D] A runner that makes no views (M5) builds and lists the programs as any other: the run step of an output-keyed stage
/// builds nothing. It answers that it has no digests and why, and the job runs with no view.
#[test]
fn a_runner_without_views_builds_and_has_no_digests() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls) = runner(b, d.path());
        {
            let mut c = saman::lock(&calls);
            c.view = false;
            c.classes = None;
        }
        s.handle(b, plan_build());
        match out.take().as_slice() {
            [
                Frame::Units {
                    phase: UnitsPhase::Built,
                    programs,
                    err: Some(e),
                    ..
                },
            ] => {
                assert!(programs.is_empty());
                assert!(e.contains("makes no view"), "{e}");
            }
            other => panic!("{other:?}"),
        }
        s.handle(b, plan_whole("the runner makes no view", vec![]));
        assert!(matches!(out.take().first(), Some(Frame::Started { .. })));
        let c = saman::lock(&calls);
        assert_eq!(c.built, build_phase());
        assert_eq!(c.commands, vec![super::super::tests_spec().command]);
        assert_eq!(c.view_tables, vec![None]);
    })
    .unwrap();
}

/// [D] An output-keyed stage runs only what this attempt built: a plan with no command, a plan with one, and no plan at all
/// each run the build and the listing of the programs (its lists are what the run step reads) before the job, and no
/// second `units` goes. The log says why the job makes no record.
#[test]
fn a_run_without_digests_builds_first() {
    let whole = || plan_whole("the runner's facts are not known", vec![]);
    let cases: [(Option<Frame>, Vec<String>, &str); 3] = [
        (
            Some(whole()),
            super::super::tests_spec().command,
            "no pass record for this run: the runner's facts are not known",
        ),
        (
            Some(plan_run(vec![])),
            vec!["run".into(), "a".into()],
            "the fake's build log",
        ),
        (
            None,
            super::super::tests_spec().command,
            "no pass record for this run: no plan from the hub in 60 s",
        ),
    ];
    saman::entry(|b| {
        for (plan, command, said) in cases {
            let d = tempfile::tempdir().unwrap();
            let (mut s, out, calls) = runner(b, d.path());
            match plan {
                Some(p) => {
                    s.handle(b, p);
                }
                None => {
                    for p in s.parked.values_mut() {
                        if let Some(since) = p.since_mut() {
                            *since = 0;
                        }
                    }
                    s.units_unparked();
                }
            }
            let frames = out.take();
            assert!(
                matches!(frames.first(), Some(Frame::Started { .. })),
                "{said}: {frames:?}"
            );
            {
                let c = saman::lock(&calls);
                assert_eq!(c.built, build_phase(), "{said}");
                assert_eq!(c.listed.last(), Some(&vec!["exes".to_string()]), "{said}");
                assert_eq!(c.commands, vec![command], "{said}");
            }
            let log = the_log(b, d.path());
            assert!(log.contains(said), "{said}: {log}");
        }
    })
    .unwrap();
}

/// [D] The views of a plan are the job's views when it has no command too (a filtered run is the job's own command).
#[test]
fn a_plan_with_views_and_no_command_runs_the_job_in_its_views() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls) = runner(b, d.path());
        s.handle(b, plan_build());
        out.take();
        s.handle(
            b,
            plan_whole("a filtered run records nothing", vec![view_a()]),
        );
        let c = saman::lock(&calls);
        assert_eq!(c.commands, vec![super::super::tests_spec().command]);
        assert!(
            matches!(c.view_tables.as_slice(), [Some(_)]),
            "{:?}",
            c.view_tables
        );
        assert!(
            c.envs
                .last()
                .unwrap()
                .iter()
                .any(|(k, _)| k == "RUNNER_VAR")
        );
    })
    .unwrap();
}

/// [D] A folder is lent warm, with the program lists of an earlier job of another tree: they go before the build. When they
/// can't go, no build and no run follow them: the attempt ends as infra, and its log names the folder.
#[test]
fn a_run_never_reads_the_lists_of_an_earlier_attempt() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls) = runner(b, d.path());
        saman::lock(&calls).rm_fails = true;
        s.handle(b, plan_build());
        assert!(
            !out.take()
                .iter()
                .any(|f| matches!(f, Frame::Units { .. } | Frame::Started { .. })),
            "it went on with old lists"
        );
        {
            let c = saman::lock(&calls);
            assert_eq!(c.built, build_phase()[..1], "no build");
            assert!(c.launched.is_empty(), "no run");
        }
        assert_eq!(verdict(b, d.path()), Verdict::Infra("setup".into()));
        let log = the_log(b, d.path());
        assert!(
            log.contains(
                "the program lists of an earlier attempt could not be removed (/work/out/lists)"
            ),
            "{log}"
        );
    })
    .unwrap();
}

/// [D] A listing that prints a line of another shape made no list to trust: the digests' answer says the line, and a run
/// that waits for no digests ends as infra with it.
#[test]
fn a_listing_with_a_bad_line_is_no_listing() {
    saman::entry(|b| {
        for digests in [true, false] {
            let d = tempfile::tempdir().unwrap();
            let (mut s, out, calls) = runner(b, d.path());
            saman::lock(&calls).answers[0].1 = format!("a\ttest\t{EXE}\nnoise\n");
            let plan = if digests {
                plan_build()
            } else {
                plan_run(vec![])
            };
            s.handle(b, plan);
            let frames = out.take();
            if digests {
                assert!(
                    matches!(frames.as_slice(), [Frame::Units { programs, err: Some(e), .. }]
                        if programs.is_empty() && e.contains("`noise`")),
                    "{frames:?}"
                );
            } else {
                assert_eq!(verdict(b, d.path()), Verdict::Infra("setup".into()));
                let log = the_log(b, d.path());
                assert!(log.contains("`noise`"), "{log}");
            }
            assert!(saman::lock(&calls).launched.is_empty());
        }
    })
    .unwrap();
}

/// [D] The job's time covers its build: a build that is not done when that time is used is killed, and the attempt ends as
/// a timeout that says so. A build that has a minute left goes on.
#[test]
fn a_build_that_takes_the_jobs_time_ends_as_a_timeout() {
    use super::super::phase::{After, Phase};
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls) = runner(b, d.path());
        let limit = super::super::tests_spec().timeout_s;
        // the fake's build ends at once, so the row puts the attempt into the build by hand
        let building = |s: &mut Serve<Out>, begun: u64| {
            let key = ("j1".to_string(), 1);
            let Some(Phase::ParkedListed { prep, .. } | Phase::Building { prep, .. }) =
                s.parked.remove(&key)
            else {
                panic!("the attempt waits");
            };
            let p = Phase::Building {
                prep,
                begun,
                output: output(),
                after: After::Digests,
            };
            s.parked.insert(key, p);
        };
        let now = super::super::now_s();
        building(&mut s, now + 60 - limit);
        s.units_unparked();
        assert!(saman::lock(&calls).killed.is_empty(), "it has time left");
        building(&mut s, now - limit);
        s.units_unparked();
        assert_eq!(saman::lock(&calls).killed.len(), 1);
        assert!(s.parked.is_empty());
        assert!(!out.take().iter().any(|f| matches!(f, Frame::Units { .. })));
        assert_eq!(verdict(b, d.path()), Verdict::Timeout);
        let log = the_log(b, d.path());
        assert!(
            log.contains(&format!("the build did not end in the job's {limit} s")),
            "{log}"
        );
    })
    .unwrap();
}
