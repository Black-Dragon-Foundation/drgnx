//! Output keys (`docs/develop/testing.md`, "Output keys"): the two levels of the hub's answer to a runner's `units`.

use super::*;
use forseti::unitkey::{OutputCfg, ProgramKind};

fn id() -> StageId {
    StageId {
        stage: "nextest".into(),
        output: Some(Box::new(OutputCfg::default())),
        ..StageId::default()
    }
}

/// The key facts of a runner that makes views (VIEW: its view program's digest) or one that does not.
fn facts(view: bool) -> BTreeMap<String, String> {
    let mut f = BTreeMap::new();
    if view {
        f.insert(unitkey::VIEW_DIGEST_FACT.to_string(), "vd1".to_string());
    }
    f
}

fn cache() -> UnitCache {
    UnitCache {
        list: vec!["units".into()],
        reader: "lines".into(),
        dialect: Some("args:--package={name}".into()),
        template: vec!["cargo".into(), "nextest".into(), "run".into(), ROWS.into()],
        output: Some(sleipnir::proto::OutputSpec {
            view_hook_env: Some("HOOK".into()),
            ..sleipnir::proto::OutputSpec::default()
        }),
        tree_key: "t1".into(),
        files: Some(Arc::new(
            read_units("lines", METADATA)
                .unwrap()
                .iter()
                .map(|u| {
                    TreeFile::new(
                        format!("{}/src/lib.rs", u.dir),
                        0o100644,
                        format!("b-{}", u.name),
                    )
                })
                .collect(),
        )),
        ..UnitCache::default()
    }
}

const METADATA: &str =
    "hub-core crates/hub/core\nhub-wire crates/hub/wire hub-core\napp app hub-wire\n";

fn none(_: &str, _: &str) -> Option<u64> {
    None
}

fn ask<'a>(
    have: &'a dyn Fn(&str, &str) -> Option<u64>,
    f: &'a BTreeMap<String, String>,
) -> Ask<'a> {
    Ask {
        fresh: false,
        now: 10,
        have,
        facts: Some(f),
        beside: None,
    }
}

/// The programs a build made: one test executable for each unit.
fn programs() -> Vec<ProgramDigest> {
    read_units("lines", METADATA)
        .unwrap()
        .iter()
        .map(|u| ProgramDigest {
            unit: u.name.clone(),
            kind: ProgramKind::Test,
            path: format!("debug/deps/{}-1", u.name),
            sha256: format!("sha-{}", u.name),
        })
        .collect()
}

/// What level 1 keeps for a runner with views and no record.
fn level_one(uc: &UnitCache, f: &BTreeMap<String, String>) -> Run {
    ask_listed(uc, f, &none)
        .run
        .expect("level 1 keeps its plan")
}

fn ask_listed(
    uc: &UnitCache,
    f: &BTreeMap<String, String>,
    have: &dyn Fn(&str, &str) -> Option<u64>,
) -> Answer {
    answer_listed(uc, &id(), METADATA, &ask(have, f))
}

fn built(
    uc: &UnitCache,
    f: &BTreeMap<String, String>,
    held: &Run,
    have: &dyn Fn(&str, &str) -> Option<u64>,
) -> Answer {
    let p = programs();
    let b = Built {
        programs: &p,
        no_key: &[],
        err: None,
    };
    answer_built(uc, &id(), held, &b, &ask(have, f))
}

// [D] pure: a record at every unit's tree key: the attempt passes and nothing is built
#[test]
fn level_one_hits_skip_the_build() {
    let (uc, f) = (cache(), facts(true));
    let all = |_: &str, _: &str| Some(5);
    let a = ask_listed(&uc, &f, &all);
    assert!(a.skip.is_some(), "{a:?}");
    assert!(!a.then_build && a.argv.is_none());
}

// [D] pure: a unit with no record at its tree key: the runner builds first, and the plan keeps the tree keys
#[test]
fn a_level_one_miss_asks_for_the_build() {
    let (uc, f) = (cache(), facts(true));
    let a = ask_listed(&uc, &f, &none);
    assert!(
        a.then_build && a.skip.is_none() && a.argv.is_none(),
        "{a:?}"
    );
    let run = a.run.unwrap();
    assert_eq!(run.tree_keys.len(), 3);
    assert_eq!(run.record.len(), 3, "every unit missed");
}

// [D] pure (a listing that named no unit was a pass with no build, no run and no word): a stage whose listing names no unit
// is never skipped, with `--fresh` too and on a runner without views; it runs whole, keeps no unit list and says why
#[test]
fn a_listing_with_no_unit_is_no_skip() {
    let all = |_: &str, _: &str| Some(5);
    for (fresh, view) in [(false, true), (true, true), (false, false), (true, false)] {
        let (uc, f) = (cache(), facts(view));
        let q = Ask {
            fresh,
            ..ask(&all, &f)
        };
        let a = answer_listed(&uc, &id(), "\n", &q);
        let at = format!("fresh {fresh}, view {view}: {a:?}");
        assert!(
            a.skip.is_none() && !a.then_build && a.argv.is_none(),
            "{at}"
        );
        assert!(a.run.is_none(), "{at}");
        assert_eq!(
            a.off.map(|why| why.to_string()).as_deref(),
            Some("the units could not be listed: the listing names no unit"),
        );
    }
}

// [D] pure: after the build, a unit with a record at its output key does not run
#[test]
fn level_two_runs_only_the_units_whose_output_key_misses() {
    let (uc, f) = (cache(), facts(true));
    let held = level_one(&uc, &f);
    let first = built(&uc, &f, &held, &none);
    let parts = first.run.unwrap().parts;
    assert_eq!(parts.len(), 3);
    let known = parts["hub-core"].key.clone();
    let have = move |_: &str, k: &str| (k == known).then_some(7);
    let a = built(&uc, &f, &held, &have);
    let argv = a.argv.expect("two units run");
    assert!(
        !argv.contains(&"--package=hub-core".to_string()),
        "{argv:?}"
    );
    assert!(argv.contains(&"--package=app".to_string()));
    let run = a.run.unwrap();
    assert_eq!(run.tree_only, vec!["hub-core".to_string()]);
    assert!(!run.record.contains(&"hub-core".to_string()));
}

// [D] pure: the plan holds the resolved view of each unit that runs, and no other
#[test]
fn the_plan_sends_the_resolved_view_of_each_unit_that_runs() {
    let (uc, f) = (cache(), facts(true));
    let held = level_one(&uc, &f);
    let first = built(&uc, &f, &held, &none);
    let known = first.run.unwrap().parts["app"].key.clone();
    let have = move |_: &str, k: &str| (k == known).then_some(7);
    let a = built(&uc, &f, &held, &have);
    let names: Vec<&str> = a.views.iter().map(|v| v.unit.as_str()).collect();
    assert_eq!(names, vec!["hub-core", "hub-wire"]);
    assert!(a.views[0].tree.contains(&"crates/hub/core".to_string()));
}

// [D] pure: a runner that makes no views gets level 1 only: no build, and the tree keys are the keys of the records
#[test]
fn a_runner_without_views_gets_level_one_only() {
    let (uc, f) = (cache(), facts(false));
    let a = ask_listed(&uc, &f, &none);
    assert!(!a.then_build && a.views.is_empty(), "{a:?}");
    assert!(a.argv.is_some());
    let run = a.run.unwrap();
    assert_eq!(run.keys.len(), 3);
    assert!(run.tree_keys.is_empty(), "a record is at one key only");
}

// [D] pure: a filtered run of an output-keyed stage builds, then runs the job's own command in the view of every unit; it
// looks no record up, skips no unit and records nothing
#[test]
fn a_filtered_run_gets_the_views_and_no_record() {
    let (mut uc, f) = (cache(), facts(true));
    uc.filtered = true;
    let hit = |_: &str, _: &str| Some(5);
    let a = ask_listed(&uc, &f, &hit);
    assert!(
        a.then_build && a.skip.is_none() && a.argv.is_none(),
        "{a:?}"
    );
    assert_eq!(a.off, Some(Unkeyed::Filtered));
    let a = built(&uc, &f, &a.run.unwrap(), &hit);
    assert!(!a.then_build && a.skip.is_none(), "{a:?}");
    assert_eq!(a.argv, None, "the job's own command has the filter");
    let names: Vec<&str> = a.views.iter().map(|v| v.unit.as_str()).collect();
    assert_eq!(names, ["hub-core", "hub-wire", "app"]);
    assert_eq!(a.off, Some(Unkeyed::Filtered));
    let run = a.run.unwrap();
    assert!(run.record.is_empty() && run.keys.is_empty() && run.tree_keys.is_empty());
}

// [D] pure: a runner that makes no views runs a filtered job as it is, with no build phase
#[test]
fn a_filtered_run_with_no_views_runs_as_it_is() {
    let (mut uc, f) = (cache(), facts(false));
    uc.filtered = true;
    let a = ask_listed(&uc, &f, &none);
    assert!(
        !a.then_build && a.skip.is_none() && a.argv.is_none(),
        "{a:?}"
    );
    assert_eq!(a.off, Some(Unkeyed::Filtered));
}

// [D] pure (guard): a declared-keyed stage with a filter has no build phase, no views, no lookup and no record
#[test]
fn a_filtered_declared_stage_runs_as_it_is() {
    let mut uc = cache();
    uc.filtered = true;
    uc.output = None;
    let id = StageId {
        output: None,
        ..id()
    };
    let hit = |_: &str, _: &str| Some(5);
    let f = facts(true);
    let a = answer_listed(&uc, &id, METADATA, &ask(&hit, &f));
    assert!(
        !a.then_build && a.skip.is_none() && a.argv.is_none(),
        "{a:?}"
    );
    assert!(a.views.is_empty() && a.run.is_none(), "{a:?}");
}

// [D] pure: a run that can have no key says why: each reason is its own
#[test]
fn a_run_with_no_key_says_why() {
    let (uc, f) = (cache(), facts(true));
    let off =
        |uc: &UnitCache, id: &StageId, text: &str, facts: Option<&BTreeMap<String, String>>| {
            let a = answer_listed(
                uc,
                id,
                text,
                &Ask {
                    facts,
                    ..ask(&none, &f)
                },
            );
            assert!(
                !a.then_build && a.skip.is_none() && a.argv.is_none(),
                "{a:?}"
            );
            a.off
        };
    assert_eq!(
        off(&uc, &id(), METADATA, None),
        Some(Unkeyed::FactsUnknown(vec![])),
        "a desktop that is away"
    );
    assert!(matches!(
        off(&uc, &id(), "one-word\n", Some(&f)),
        Some(Unkeyed::UnitsUnknown(_))
    ));
    // the preset has no hook for the runner's architecture: no process would get a view
    let no_hook = UnitCache {
        output: Some(sleipnir::proto::OutputSpec::default()),
        ..cache()
    };
    assert_eq!(
        off(&no_hook, &id(), METADATA, Some(&f)),
        Some(Unkeyed::ViewUnavailable)
    );
}

// [D] pure: a `drgnx view:` failure line names the unit, with its step and error
#[test]
fn a_view_failure_line_gives_view_failed() {
    let result = serde_json::json!({
        "rows": [],
        "view_failures": [{"unit": "hub-core", "step": "mount", "error": "EPERM"}],
    });
    let got = view_failures(&result);
    assert!(view_failures(&serde_json::json!({"rows": []})).is_empty());
    assert_eq!(
        got.get("hub-core"),
        Some(&Unkeyed::ViewFailed("mount: EPERM".into()))
    );
    assert_eq!(got.len(), 1);
}

// [D] pure: a build the runner could not list is `programs unknown` for every unit that would be keyed
#[test]
fn a_failed_program_listing_keys_no_unit() {
    let (uc, f) = (cache(), facts(true));
    let held = level_one(&uc, &f);
    let b = Built {
        programs: &[],
        no_key: &[],
        err: Some("executables: exit 2"),
    };
    let a = answer_built(&uc, &id(), &held, &b, &ask(&none, &f));
    let run = a.run.expect("it still runs");
    assert!(run.keys.is_empty() && run.record.is_empty());
    assert_eq!(run.no_key.len(), 3);
    assert!(a.views.is_empty(), "a unit with no key runs with no view");
}
