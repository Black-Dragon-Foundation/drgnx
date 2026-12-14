//! The `sandbox` feature in placement: which machine advertises it to a job of a project. A job that asks for it is placed
//! only where it is advertised (`forseti::place` refuses the rest with `WaitReason::Features`).
//!
//! test-pattern: [D] pure: `advertised` called on a probe's facts, the project's enabled rows and a runner's trust.

use super::*;
use crate::runners::queue::place::advertised;
use sleipnir::linux::podman::Feature;

fn enabled(rows: &[(Feature, &str)]) -> BTreeSet<(Feature, forseti::ProjectId)> {
    rows.iter()
        .map(|(f, p)| (*f, forseti::ProjectId::from(*p)))
        .collect()
}

// [D] pure (the hub-grammars build of 2026-12-13 ran on a machine that did not advertise `sandbox`): a `mine` runner
// advertises `sandbox` to a project only when the user enabled it for that project; never to another project; never on a
// shared or cloud runner, whatever the rows say
#[test]
fn a_runner_advertises_the_sandbox_only_where_it_is_enabled() {
    let probed = vec!["podman".to_string()];
    let p = forseti::ProjectId::from("p");
    let other = forseti::ProjectId::from("q");
    let on = enabled(&[(Feature::Sandbox, "p")]);
    let has = |f: Vec<String>| f.iter().any(|x| x == "sandbox");
    assert!(
        !has(advertised(&probed, &enabled(&[]), &p, RunnerTrust::Mine)),
        "not enabled"
    );
    assert!(has(advertised(&probed, &on, &p, RunnerTrust::Mine)));
    assert!(
        !has(advertised(&probed, &on, &other, RunnerTrust::Mine)),
        "enabled for another project"
    );
    assert!(
        !has(advertised(&probed, &on, &p, RunnerTrust::Shared)),
        "a shared runner never"
    );
}
