//! The `sandbox` feature in placement: which machine advertises it to a job of a project. A job that asks for it is placed
//! only where it is advertised (`forseti::place` refuses the rest with `WaitReason::Features`).
//!
//! test-pattern: [D] pure: `advertised` called on a probe's facts, the project's enabled rows and a runner's trust.

use super::*;
use crate::runners::queue::place::advertised;
use jord::linux::podman::Feature;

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

// [D] pure (the nested-containers design, 2): a runner advertises `nested-containers` to a project only when it is
// `mine`, its probe offers it (`nested-containers`, not `nested-containers-no:WORD`) and the user enabled it for that
// project; the probe's own fact never passes through by itself
#[test]
fn a_runner_advertises_nested_containers_only_with_its_offer_and_the_grant() {
    let offers = vec!["podman".to_string(), "nested-containers".to_string()];
    let refuses = vec![
        "podman".to_string(),
        "nested-containers-no:subuid".to_string(),
    ];
    let p = forseti::ProjectId::from("p");
    let other = forseti::ProjectId::from("q");
    let on = enabled(&[(Feature::NestedContainers, "p")]);
    let has = |f: Vec<String>| f.iter().any(|x| x == "nested-containers");
    assert!(has(advertised(&offers, &on, &p, RunnerTrust::Mine)));
    assert!(
        !has(advertised(&offers, &enabled(&[]), &p, RunnerTrust::Mine)),
        "offered, not enabled"
    );
    assert!(
        !has(advertised(&refuses, &on, &p, RunnerTrust::Mine)),
        "enabled, not offered"
    );
    assert!(
        !has(advertised(&offers, &on, &other, RunnerTrust::Mine)),
        "enabled for another project"
    );
    for t in [RunnerTrust::Shared, RunnerTrust::MyCloud] {
        assert!(!has(advertised(&offers, &on, &p, t)), "{t:?} never");
    }
}

// [D] pure (debug sessions reach into the job): a runner's `debug-stream` is offered only when the runner is `mine`,
// so no debug job is ever placed on a shared or a cloud runner
#[test]
fn only_a_mine_runner_offers_the_debug_stream() {
    let probed = vec!["podman".to_string(), hofr::FEATURE_DEBUG_STREAM.to_string()];
    let p = forseti::ProjectId::from("p");
    let has = |t| {
        advertised(&probed, &enabled(&[]), &p, t)
            .iter()
            .any(|x| x == hofr::FEATURE_DEBUG_STREAM)
    };
    assert!(has(RunnerTrust::Mine));
    for t in [RunnerTrust::Shared, RunnerTrust::MyCloud] {
        assert!(!has(t), "{t:?} never");
    }
}
