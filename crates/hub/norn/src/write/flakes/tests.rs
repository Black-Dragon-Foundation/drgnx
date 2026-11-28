//! The flake register's rules: a failure where the branch touched nothing opens a flake, one in what it touched does
//! not, and a fixed flake is proved by its green runs.

use urdr::graph::{Class, TxMeta};

use super::*;
use crate::tracker::tests::Fx;

fn hub() -> TxMeta {
    TxMeta::new("hub", Class::System, "test")
}

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| (*s).to_owned()).collect()
}

/// A run whose branch changed only norn: a failing hattr row and a failing conformance case it never touched are
/// flakes, each counted once per run and again in the next run.
#[test]
fn a_failure_in_an_untouched_package_opens_a_flake() {
    let mut fx = Fx::new();
    let changed = strings(&["crates/hub/norn/src/write/lanes.rs", "docs/develop/x.md"]);
    let rows = strings(&["hattr::tests::names", "bridge/an-in-flight-call"]);
    let (r, c) = (rows.clone(), changed.clone());
    let opened = fx.write(hub(), |tx| from_run(tx, "run:a", &r, &c));
    assert_eq!(
        opened,
        [
            flake_id("hattr::tests::names"),
            flake_id("bridge/an-in-flight-call")
        ]
    );
    fx.write(hub(), |tx| from_run(tx, "run:b", &rows, &changed));
    let all = list(&fx.c).unwrap();
    assert_eq!(all.len(), 2, "{all:?}");
    let f = all
        .iter()
        .find(|f| f.test == "hattr::tests::names")
        .unwrap();
    assert_eq!(
        (f.first_run.as_str(), f.last_run.as_str(), f.count),
        ("run:a", "run:b", 2)
    );
    assert_eq!(f.state, FlakeState::Open);
}

/// A failing row in a package the branch changed (or a case it changed) is the branch's own red, never a flake; in the
/// same run, the untouched one still is.
#[test]
fn a_failure_in_a_touched_package_is_not_a_flake() {
    let mut fx = Fx::new();
    let changed = strings(&[
        "crates/hub/norn/src/write/lanes.rs",
        "test/conformance/work/lane-brief.jsonl",
    ]);
    let rows = strings(&[
        "norn::write::lanes::tests::x",
        "work/lane-brief",
        "starf overlap::tests::y",
    ]);
    let opened = fx.write(hub(), |tx| from_run(tx, "run:a", &rows, &changed));
    assert_eq!(opened, [flake_id("starf overlap::tests::y")]);
    let tests: Vec<String> = list(&fx.c).unwrap().into_iter().map(|f| f.test).collect();
    assert_eq!(tests, ["starf overlap::tests::y"]);
}

/// Owned, then fixed at a commit: two green runs leave it fixed, the third proves it (`work.flake-proof-runs` 3); a
/// failure after a fix opens it again.
#[test]
fn three_green_runs_after_a_fix_prove_it() {
    let mut fx = Fx::new();
    let t = "hattr::tests::names";
    fx.write(hub(), |tx| failed(tx, t, "run:0"));
    fx.write(hub(), |tx| own(tx, t, "agent:builder"));
    fx.write(hub(), |tx| fixed(tx, t, "abc1234"));
    let state = |fx: &Fx| list(&fx.c).unwrap()[0].state.clone();
    assert_eq!(
        state(&fx),
        FlakeState::Fixed {
            commit: "abc1234".into()
        }
    );
    for (run, proved) in [("run:1", false), ("run:2", false), ("run:3", true)] {
        assert_eq!(fx.write(hub(), |tx| passed(tx, t, run, 3)), proved, "{run}");
    }
    assert_eq!(state(&fx), FlakeState::Proved);
    fx.write(hub(), |tx| failed(tx, t, "run:4"));
    let f = list(&fx.c).unwrap().remove(0);
    assert_eq!(
        (f.state, f.owner.as_deref()),
        (FlakeState::Owned, Some("agent:builder"))
    );
}
