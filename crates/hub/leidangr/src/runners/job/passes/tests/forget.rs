//! `jobs records forget`: the passes and manifests of the stages of one name go, in one transaction, and no other
//! stage's record is touched.

use super::*;
use crate::runners::job::Forgotten;
use crate::runners::job::recorded::{RecordedEvidence, UnitManifest};
use forseti::ProjectId;
use forseti::recorded::{Entry, Fact};

fn named(name: &str) -> StageId {
    StageId {
        stage: name.into(),
        ..stage(Role::Gate)
    }
}

/// Job J of stage NAME in PROJECT (identity ID) ends with EV.
fn ended(s: &mut Store, j: &str, (name, project): (&str, &str), id: &StageId, ev: Evidence) {
    let mut job = job(j, &[]);
    job.spec.name = name.into();
    job.spec.project = ProjectId(project.into());
    job.stage = Some(StageRef {
        digest: id.digest(),
        tree: "t1".into(),
    });
    s.submit(job, &ctx(200)).unwrap();
    s.apply(j, placed(Site::Local, 1, 200), &ctx(200)).unwrap();
    s.put_listing(j, &units()).unwrap();
    s.apply_ended(j, Verdict::Pass, &ev, None, &ctx(200))
        .unwrap();
}

/// The evidence of a declared pass of unit `a` at the keys of ID over FILES.
fn passed(id: &StageId, f: &[forseti::passkey::TreeFile]) -> Evidence {
    let keys = id.unit_keys(&units(), f);
    Evidence {
        units: vec![UnitResult {
            unit: "a".into(),
            key: keys["a"].clone(),
            passed: true,
            tests: 3,
            empty: false,
        }],
        ..Evidence::default()
    }
}

fn has_pass(s: &Store, id: &StageId, f: &[forseti::passkey::TreeFile]) -> bool {
    let keys = id.unit_keys(&units(), f);
    s.pass(&id.digest(), "a", &keys["a"]).is_some()
}

// [D] pure (a file): the stage that is named loses its passes; another stage's stay
#[test]
fn forgetting_a_stage_leaves_the_others_passes() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(b, dir.path());
        let f = files("a1", "b1");
        let (clippy, test) = (named("clippy"), named("test"));
        ended(
            &mut s,
            "xj0",
            ("clippy", "p1"),
            &clippy,
            passed(&clippy, &f),
        );
        ended(&mut s, "xj1", ("test", "p1"), &test, passed(&test, &f));
        let gone = s
            .forget(
                b,
                "clippy",
                None,
                forseti::sizing::StoreBounds::default().ask_bound(),
            )
            .unwrap();
        assert_eq!(
            gone,
            [Forgotten {
                project: "p1".into(),
                passes: 1,
                manifests: 0
            }]
        );
        assert!(!has_pass(&s, &clippy, &f), "the named stage's pass is gone");
        assert!(has_pass(&s, &test, &f), "the other stage's pass stays");
    })
    .unwrap();
}

// [D] pure (a file): a name that no job carries answers nothing, and no row goes
#[test]
fn a_name_with_no_stage_forgets_nothing() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(b, dir.path());
        let f = files("a1", "b1");
        let test = named("test");
        ended(&mut s, "xj0", ("test", "p1"), &test, passed(&test, &f));
        assert_eq!(
            s.forget(
                b,
                "nope",
                None,
                forseti::sizing::StoreBounds::default().ask_bound()
            )
            .unwrap(),
            []
        );
        assert!(has_pass(&s, &test, &f));
    })
    .unwrap();
}

// [D] pure (a file): `--project` limits it; the count is for each project
#[test]
fn a_project_limits_what_is_forgotten() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(b, dir.path());
        let f = files("a1", "b1");
        let (one, two) = (
            StageId {
                project: "p1".into(),
                ..named("test")
            },
            StageId {
                project: "p2".into(),
                ..named("test")
            },
        );
        ended(&mut s, "xj0", ("test", "p1"), &one, passed(&one, &f));
        ended(&mut s, "xj1", ("test", "p2"), &two, passed(&two, &f));
        let gone = s
            .forget(
                b,
                "test",
                Some("p2"),
                forseti::sizing::StoreBounds::default().ask_bound(),
            )
            .unwrap();
        assert_eq!(gone.len(), 1);
        assert_eq!((gone[0].project.as_str(), gone[0].passes), ("p2", 1));
        assert!(has_pass(&s, &one, &f), "p1 keeps its pass");
        assert!(!has_pass(&s, &two, &f));
        let all = s
            .forget(
                b,
                "test",
                None,
                forseti::sizing::StoreBounds::default().ask_bound(),
            )
            .unwrap();
        let counts: Vec<_> = all.iter().map(|r| (r.project.as_str(), r.passes)).collect();
        assert_eq!(counts, [("p1", 1), ("p2", 0)], "one row for each project");
    })
    .unwrap();
}

// [D] pure (a file): a traced stage's manifests go with its passes, so no recorded key outlives the forget
#[test]
fn the_recorded_manifests_go_with_the_passes() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(b, dir.path());
        let id = StageId {
            recorded: Some(vec![Fact::Kernel]),
            ..named("clippy")
        };
        let rec = RecordedEvidence {
            keep: 4,
            manifests: vec![UnitManifest {
                unit: "a".into(),
                fixed: "f1".into(),
                entries: vec![Entry::File {
                    path: "crates/a/lib.rs".into(),
                    mode: 0o100644,
                    blob: "a1".into(),
                }],
                needs: vec![],
                tests: 3,
            }],
            ..RecordedEvidence::default()
        };
        let ev = Evidence {
            recorded: rec,
            ..Evidence::default()
        };
        ended(&mut s, "xj0", ("clippy", "p1"), &id, ev);
        let f = files("a1", "b1");
        assert!(s.manifest_hit(&id.digest(), "a", "f1", &f, 4).is_some());
        let gone = s
            .forget(
                b,
                "clippy",
                None,
                forseti::sizing::StoreBounds::default().ask_bound(),
            )
            .unwrap();
        assert_eq!(gone[0].manifests, 1, "{gone:?}");
        assert_eq!(s.manifest_hit(&id.digest(), "a", "f1", &f, 4), None);
    })
    .unwrap();
}
