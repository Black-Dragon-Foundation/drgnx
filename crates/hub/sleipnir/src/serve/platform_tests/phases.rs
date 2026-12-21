//! The phases of an attempt whose stage has output keys (unit keys, batch 5): the build first when the hub's plan asks
//! for it, the programs listed and hashed, the second `units`, the view table, the run.
//!
//! test-pattern: [D] `serve` driven by hand with the fake platform.

use super::*;
use crate::proto::{OutputSpec, ProgramDigest, Then, UnitsPhase};
use crate::viewtable::{ExeEntry, MOUNTS_FILE, MountClasses, entry_name};
use forseti::unitkey::{ProgramKind, UnitView, Unkeyed};

const SHA: &str = "ab";
const EXE: &str = "/work/target/debug/deps/a-1";

fn sha() -> String {
    SHA.repeat(32)
}

fn output() -> OutputSpec {
    OutputSpec {
        build: vec!["b".into()],
        executables: vec!["exes".into()],
        view_hook_env: Some("RUNNER_VAR".into()),
        view_skip_args: vec!["--list".into()],
    }
}

fn classes() -> MountClasses {
    MountClasses {
        tree: "/work".into(),
        out_root: "/work/target".into(),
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
        argv: Some(vec!["run".into(), "a".into()]),
        skip: false,
        then: None,
        views,
    }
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
        assert_eq!(c.built, vec![vec!["b".to_string()]], "the build ran once");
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
        assert_eq!(mounts.out_root, "/work/target");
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
        assert_eq!(c.built.len(), 1, "no second build");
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

/// [D] A runner that makes no views (M5) never builds first, whatever the plan says: the job runs whole.
#[test]
fn a_runner_without_views_never_builds_first() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls) = runner(b, d.path());
        saman::lock(&calls).view = false;
        s.handle(b, plan_build());
        let frames = out.take();
        assert!(
            !frames.iter().any(|f| matches!(f, Frame::Units { .. })),
            "{frames:?}"
        );
        assert!(
            matches!(frames.first(), Some(Frame::Started { .. })),
            "{frames:?}"
        );
        let c = saman::lock(&calls);
        assert!(c.built.is_empty(), "it built");
        assert_eq!(c.commands, vec![super::super::tests_spec().command]);
    })
    .unwrap();
}
