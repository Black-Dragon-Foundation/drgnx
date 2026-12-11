//! A dead or reduced search part shows a state (the built-in embedder on the CPU path): the worker's fact, its notice in
//! an answer, and the rule that a new worker's `ready` ends the fact.
//!
//! test-pattern: pure (D): the worker's lines are values; no process runs.

use hrafn::NoticeKind;
use ratatoskr::search::methods::cpu_fallback_notice;
use ratatoskr::search::worker::WorkerFacts;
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
    assert_eq!(n.kind, NoticeKind::CpuFallback);
    assert!(n.detail.contains("device lost"), "{}", n.detail);
    assert_eq!(f.fallback_reason().as_deref(), Some("device lost"));

    assert!(f.note(&json!({"ready": {"device": "gpu", "name": "cuda0", "why": "chosen"}})));
    assert_eq!(
        cpu_fallback_notice(&f),
        None,
        "a new worker chose its device anew"
    );
}

/// A line that is about no fact of the worker is not taken (the reply lines are the call's).
#[test]
fn other_lines_are_no_fact() {
    let mut f = WorkerFacts::default();
    assert!(!f.note(&json!({"id": 3, "vectors": []})));
    assert_eq!(f.fallback_reason(), None);
}
