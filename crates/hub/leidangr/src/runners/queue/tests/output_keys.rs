//! The units round trip and the end of a job of an output-keyed stage on a runner that makes views
//! (`docs/develop/testing.md`, "Output keys"): what is recorded, and the reason when nothing is.
//!
//! test-pattern: [D] pure: a queue fed by hand (`test_queue`), frames as a runner would send them.

use super::*;
use forseti::unitkey::{OutputCfg, ProgramKind, Unkeyed};
use sleipnir::proto::{Facts, OutputSpec, ProgramDigest};

const UNITS: &str = "u1 u1\nu2 u2\n";

/// Job `x1` of an output-keyed stage; FILTERED: the check named tests.
fn output_job(filtered: bool) -> Submit {
    let mut s = unit_job_as("x1", forseti::Role::Author);
    let pack = s.place.pack.as_mut().unwrap();
    pack.stage_id.output = Some(Box::new(OutputCfg::default()));
    let uc = pack.units.as_mut().unwrap();
    uc.filtered = filtered;
    uc.output = Some(OutputSpec {
        view_hook_env: Some("HOOK".into()),
        ..OutputSpec::default()
    });
    s
}

type Heard = tokio::io::Lines<tokio::io::BufReader<tokio::io::DuplexStream>>;

/// r1, which makes views, is up on Q: what it is sent, and its end of the link.
fn with_views(q: &Arc<Queue>) -> (Heard, tokio::io::DuplexStream) {
    let link = add_heard(q, "r1");
    hello(q, "r1", true, 100);
    let facts = Facts {
        view: true,
        view_digest: "ab".repeat(32),
        ..Facts::default()
    };
    let probe = Frame::ProbeResult {
        facts: Some(facts),
        missing: vec![],
        limits: None,
        features: vec![],
        mem_available_mib: 8192,
    };
    frame(q, "r1", probe, 100);
    ready(q, "r1", 8000, &[], &[], 100);
    link
}

/// Job S on r1 up to the plan after its build: the plan at the listing, and the one that says what runs.
async fn planned(b: &saman::Blocking, q: &Queue, heard: &mut Heard, s: Submit) -> (Value, Value) {
    let listing = Listing {
        text: UNITS,
        err: None,
    };
    let (r, first) = listed_plan_on(b, q, heard, "r1", s, listing, 1).await;
    let programs = ["u1", "u2"]
        .map(|u| ProgramDigest {
            unit: u.into(),
            kind: ProgramKind::Test,
            path: format!("debug/deps/{u}-1"),
            sha256: "cd".repeat(32),
        })
        .to_vec();
    frame(q, "r1", Frame::units_built(r, programs, vec![], None), 102);
    let mut plans = plans_heard(b, q, "r1", heard, 2).await;
    assert_eq!(plans.len(), 1, "{plans:?}");
    (first, plans.remove(0))
}

/// What the end of `x1` records when both its units passed; VIEWS: r1 says that the attempt had its view table.
fn end_of(q: &Queue, views: bool) -> jb::Evidence {
    let rows: Vec<Value> = ["u1::t", "u2::t"]
        .iter()
        .map(|n| json!({"name": n, "verdict": "pass"}))
        .collect();
    let mut result = json!({"verdict": "Pass", "wall_s": 1.0, "rows": rows});
    if views {
        result["views"] = json!(true);
    }
    q.core(move |st| Queue::evidence_of(st, "x1", &mut result, Some("r1")))
}

// [D] a full run in its views records each unit at its output key and at its tree key; one whose plan came after the
// runner's deadline ran whole with no view, so no output key is true of it: it records nothing and says why
#[test]
fn only_a_run_that_had_its_views_records_output_keys() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut heard, _answer) = with_views(&q);
            let (first, plan) = planned(b, &q, &mut heard, output_job(false)).await;
            assert_eq!(first["then"], "build", "{first}");
            assert_eq!(plan["views"].as_array().map(Vec::len), Some(2), "{plan}");
            assert!(plan["why"].is_null(), "{plan}");
            let ev = end_of(&q, true);
            assert_eq!(ev.units.len(), 4, "{:?}", ev.units);
            assert_eq!(ev.no_key, []);
            let ev = end_of(&q, false);
            assert_eq!(ev.units, [], "a pass at a key whose view no test had");
            assert_eq!(
                ev.no_key.first().map(|(_, why)| why),
                Some(&Unkeyed::PlanTimeout)
            );
        })
    })
    .unwrap();
}

// [D] a filtered run builds, gets the view of each unit and the reason that it records nothing, and its end records nothing
#[test]
fn a_filtered_output_run_has_its_views_and_records_nothing() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut heard, _answer) = with_views(&q);
            let (first, plan) = planned(b, &q, &mut heard, output_job(true)).await;
            assert_eq!(first["then"], "build", "{first}");
            assert_eq!(plan["views"].as_array().map(Vec::len), Some(2), "{plan}");
            assert!(plan["argv"].is_null(), "{plan}");
            assert_eq!(plan["skip"], false, "{plan}");
            assert_eq!(plan["why"], "a filtered run records nothing", "{plan}");
            let ev = end_of(&q, true);
            assert_eq!(ev.units, []);
            assert!(
                ev.recorded.stage.is_none(),
                "the check asked for it: no warning"
            );
        })
    })
    .unwrap();
}
