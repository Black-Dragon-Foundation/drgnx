//! A dead or reduced search part shows a state (the built-in embedder on the CPU path): the worker's fact, its notice in
//! an answer, and the rule that a new worker's `ready` ends the fact.
//!
//! test-pattern: pure (D): the worker's lines are values; no process runs.

use hrafn::NoticeKind;
use ratatoskr::search::engine_pick::{
    Machine, NoGpu, PlannedGpu, Visible, embedder_plan, planned_gpu,
};
use ratatoskr::search::methods::{cpu_fallback_notice, embedder_of, embedder_of_plan};
use ratatoskr::search::worker::WorkerFacts;
use runstav::methods::hub::EmbedderState;
use serde_json::json;

/// A worker that lost its GPU says so once; the answer's notice carries the reason; a worker that starts again says
/// `ready` on its own device, and the fact goes with the worker it was about.
#[test]
fn a_cpu_fallback_is_a_notice_until_the_next_worker_is_ready() {
    let mut f = WorkerFacts::default();
    assert!(f.note(&json!({"ready": {"device": "gpu", "name": "cuda0", "why": "chosen"}})));
    assert_eq!(
        cpu_fallback_notice(&f),
        None,
        "on its device: nothing to say"
    );

    assert!(f.note(&json!({"fallback": {"from": "gpu", "reason": "device lost"}})));
    let n = cpu_fallback_notice(&f).expect("the CPU path is a notice");
    assert_eq!(n.kind(), NoticeKind::CpuFallback);
    assert_eq!(
        n,
        hrafn::VectorsWhy::CpuFallback {
            reason: "device lost".into()
        }
    );
    assert!(n.detail().contains("device lost"), "{}", n.detail());
    assert_eq!(f.fallback_reason().as_deref(), Some("device lost"));

    assert!(f.note(&json!({"ready": {"device": "gpu", "name": "cuda0", "why": "chosen"}})));
    assert_eq!(
        cpu_fallback_notice(&f),
        None,
        "a new worker chose its device anew"
    );
}

/// `status.embedder` before any worker (the start page, no project open) is the plan of what decides it: the GPU the
/// engine is planned on, `planned`, and `running` once the engine's pool is up; `waiting` with a reason when the engine
/// is not installed or its build cannot run; `none` with a reason on a machine with no GPU, whatever the setting
/// (the CPU is used only by the user's choice).
#[test]
fn the_hub_status_plans_the_embedder_from_the_machine() {
    let planned = PlannedGpu {
        name: "RTX 2060".into(),
        asset: "llama-cuda".into(),
        fallback: Some("the vendor's build needs a newer driver".into()),
        wait: None,
    };
    let plan = embedder_plan(Some(&planned), NoGpu::Ask, true);
    let e = embedder_of_plan(plan.clone(), false);
    assert_eq!(e.state, EmbedderState::Planned);
    let d = e.device.expect("a planned device");
    assert_eq!((d.kind.as_str(), d.name.as_str()), ("gpu", "RTX 2060"));
    assert!(d.why.contains("llama-cuda") && d.why.contains("newer driver"));
    assert_eq!((e.why, e.fallback), (None, None));
    assert_eq!(embedder_of_plan(plan, true).state, EmbedderState::Running);

    let not_installed = embedder_of_plan(embedder_plan(Some(&planned), NoGpu::Ask, false), true);
    assert_eq!(not_installed.state, EmbedderState::Waiting, "never running");
    assert!(not_installed.why.unwrap().contains("not installed"));
    let waits = PlannedGpu {
        wait: Some("the driver is too old for the vendor's build".into()),
        ..planned
    };
    let w = embedder_of_plan(embedder_plan(Some(&waits), NoGpu::Ask, true), false);
    assert_eq!(w.state, EmbedderState::Waiting);
    assert!(w.why.unwrap().contains("driver is too old"));

    assert_eq!(planned_gpu(&Machine::default(), &Visible::default()), None);
    for (no_gpu, installed, state) in [
        (NoGpu::Ask, true, EmbedderState::None),
        (NoGpu::Pack, true, EmbedderState::None),
        (NoGpu::Cpu, false, EmbedderState::Waiting),
        (NoGpu::CpuIdle, true, EmbedderState::Planned),
    ] {
        let e = embedder_of_plan(embedder_plan(None, no_gpu, installed), false);
        assert_eq!(e.state, state, "{no_gpu:?} installed {installed}");
        assert_eq!(
            e.why.is_some(),
            matches!(state, EmbedderState::None | EmbedderState::Waiting),
            "a state with no device has its reason"
        );
    }
}

/// `status.embedder` once a built-in worker said ready is the worker's device from its `ready` line and its fallback
/// reason (`running`): none until the worker is ready, no reason while it runs on its device, and the next worker clears
/// it.
#[test]
fn the_hub_status_names_the_embedders_device_and_its_fallback() {
    let mut f = WorkerFacts::default();
    assert_eq!(embedder_of(&f), None, "no worker has said ready");
    assert!(f.note(&json!({"ready": {"device": "gpu", "name": "cuda0", "why": "chosen"}})));
    let e = embedder_of(&f).expect("the worker is ready");
    assert_eq!(e.state, EmbedderState::Running);
    let d = e.device.expect("the worker's device");
    assert_eq!(
        (d.kind.as_str(), d.name.as_str(), d.why.as_str()),
        ("gpu", "cuda0", "chosen")
    );
    assert_eq!(e.fallback, None);
    assert!(f.note(&json!({"fallback": {"from": "gpu", "reason": "device lost"}})));
    assert_eq!(
        embedder_of(&f).and_then(|e| e.fallback).as_deref(),
        Some("device lost")
    );
    assert!(f.note(&json!({"ready": {"device": "cpu", "name": "cpu", "why": "no gpu"}})));
    assert_eq!(embedder_of(&f).unwrap().fallback, None);
}

/// A line that is about no fact of the worker is not taken (the reply lines are the call's).
#[test]
fn other_lines_are_no_fact() {
    let mut f = WorkerFacts::default();
    assert!(!f.note(&json!({"id": 3, "vectors": []})));
    assert_eq!(f.fallback_reason(), None);
}
