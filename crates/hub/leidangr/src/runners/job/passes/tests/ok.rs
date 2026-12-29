//! Output-keyed stages: `jobs green` finds a unit by the tree key of the runner's key facts, and a pass at any other key
//! (an output key, another runner's scheme) is not the green of the tree.

use super::*;
use forseti::unitkey::{OutputCfg, scheme, tree_key};

fn output_stage() -> StageId {
    StageId {
        output: Some(Box::new(OutputCfg::default())),
        ..stage(Role::Gate)
    }
}

/// The key facts of a runner that makes views, with the view program's digest VIEW.
fn facts(view: &str) -> BTreeMap<String, String> {
    BTreeMap::from([(
        forseti::unitkey::VIEW_DIGEST_FACT.to_string(),
        view.to_string(),
    )])
}

/// Job J of ID at tree `t1` lists the units and ends with the passes at KEYS (unit, key).
fn ended_with(s: &mut Store, j: &str, id: &StageId, keys: &[(&str, String)]) {
    let mut job = job(j, &[]);
    job.stage = Some(StageRef {
        digest: id.digest(),
        tree: "t1".into(),
    });
    s.submit(job, &ctx(200)).unwrap();
    s.apply(j, placed(Site::Local, 1, 200), &ctx(200)).unwrap();
    s.put_listing(j, &units()).unwrap();
    let ev = Evidence {
        units: keys
            .iter()
            .map(|(u, k)| UnitResult {
                unit: (*u).into(),
                key: k.clone(),
                passed: true,
                tests: 1,
                empty: false,
            })
            .collect(),
        ..Evidence::default()
    };
    s.apply_ended(j, Verdict::Pass, &ev, None, &ctx(200))
        .unwrap();
}

// [D] pure (a file): a unit is green at the tree key of a runner's facts; an output key alone is not the tree's green
#[test]
fn green_finds_output_stages_by_the_tree_key() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(b, dir.path());
        let id = output_stage();
        let f = files("a1", "b1");
        let (one, other) = (facts("vd1"), facts("vd2"));
        let fixed = id.fixed_part(&one).unwrap();
        let at = |view: &str, u: &str| tree_key(&scheme(view), &fixed, "t1", u);
        ended_with(
            &mut s,
            "xj0",
            &id,
            &[("a", at("vd1", "a")), ("b", "an-output-key".to_string())],
        );
        // facts of the runner that recorded: a is green, b has only an output row
        assert_eq!(
            s.green_at(&id, "t1", &f, 300, None, std::slice::from_ref(&one)),
            Some(vec!["b".to_string()])
        );
        // a runner with another view program shares no tree key
        assert_eq!(
            s.green_at(&id, "t1", &f, 300, None, std::slice::from_ref(&other)),
            Some(vec!["a".to_string(), "b".to_string()])
        );
        // no runner facts: nothing is green
        assert_eq!(
            s.green_at(&id, "t1", &f, 300, None, &[]),
            Some(vec!["a".to_string(), "b".to_string()])
        );
    })
    .unwrap();
}

/// Job J of ID at tree `t1` keeps the plan PLAN and passes.
fn passed_with(s: &mut Store, j: &str, id: &StageId, plan: &Listed) {
    let mut job = job(j, &[]);
    job.stage = Some(StageRef {
        digest: id.digest(),
        tree: "t1".into(),
    });
    s.submit(job, &ctx(200)).unwrap();
    s.apply(j, placed(Site::Local, 1, 200), &ctx(200)).unwrap();
    s.put_plan(j, plan).unwrap();
    s.apply_ended(j, Verdict::Pass, &Evidence::default(), None, &ctx(200))
        .unwrap();
}

// [D] pure (a file; an older hub kept the empty list of a listing that named no unit, with no reason, and the stage was
// green with no unit run): a kept list with no unit is not a list for a stage keyed by unit, so the stage is not known at
// this tree; a declared stage with no unit has the one unit, the project
#[test]
fn a_kept_list_with_no_unit_is_not_green() {
    saman::entry(|b| {
        let f = files("a1", "b1");
        let traced = StageId {
            recorded: Some(vec![forseti::recorded::Fact::Kernel]),
            ..stage(Role::Gate)
        };
        let cases = [
            (output_stage(), None),
            (traced, None),
            (stage(Role::Gate), Some(vec![".".to_string()])),
        ];
        for (id, want) in cases {
            let dir = tempfile::tempdir().unwrap();
            let mut s = store(b, dir.path());
            passed_with(&mut s, "xj0", &id, &Listed::default());
            let one = facts("vd1");
            let green = s.green_at(&id, "t1", &f, 300, None, std::slice::from_ref(&one));
            assert_eq!(green, want, "{id:?}");
        }
    })
    .unwrap();
}

/// Job J of ID at tree TREE keeps a plan with the output-key PARTS of unit `a` (and the reasons NO_KEY).
fn planned(
    s: &mut Store,
    j: &str,
    (id, tree): (&StageId, &str),
    parts: forseti::unitkey::KeyParts,
    no_key: Vec<(String, forseti::unitkey::Unkeyed)>,
) {
    let mut job = job(j, &[]);
    job.stage = Some(StageRef {
        digest: id.digest(),
        tree: tree.into(),
    });
    s.submit(job, &ctx(200)).unwrap();
    s.apply(j, placed(Site::Local, 1, 200), &ctx(200)).unwrap();
    let plan = Listed {
        units: units(),
        parts: BTreeMap::from([("a".to_string(), parts)]),
        no_key,
        ..Listed::default()
    };
    s.put_plan(j, &plan).unwrap();
}

// [D] pure (a file): `jobs why` names the part of an output key that differs from the stage's last record, and the reason
// a unit has no key
#[test]
fn why_names_the_part_that_differs_and_the_reason_for_no_key() {
    use forseti::unitkey::{KeyParts, Unkeyed};
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(b, dir.path());
        let id = output_stage();
        let old = KeyParts {
            fixed: "f".into(),
            scheme: "s".into(),
            view: "v1".into(),
            programs: vec![("p".into(), "1".into())],
            key: "k1".into(),
        };
        planned(&mut s, "xj0", (&id, "t1"), old.clone(), vec![]);
        assert_eq!(
            s.output_why("xj0"),
            vec!["output key of a: no earlier record to compare with".to_string()]
        );
        let new = KeyParts {
            view: "v2".into(),
            key: "k2".into(),
            ..old
        };
        planned(
            &mut s,
            "xj1",
            (&id, "t2"),
            new,
            vec![("b".into(), Unkeyed::BuildFailed)],
        );
        let lines = s.output_why("xj1");
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].starts_with("output key of b: none"), "{lines:?}");
        assert!(
            lines[1].contains("view shows of the tree differs"),
            "{lines:?}"
        );
        // a run that records nothing says so once, for the run
        let off = Listed {
            off: Some(Unkeyed::Filtered),
            ..Listed::default()
        };
        s.put_plan("xj1", &off).unwrap();
        assert_eq!(
            s.output_why("xj1"),
            ["no pass record for this run: a filtered run records nothing"]
        );
    })
    .unwrap();
}
