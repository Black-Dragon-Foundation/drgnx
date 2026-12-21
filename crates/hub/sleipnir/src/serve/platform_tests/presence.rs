//! test-pattern: pure (D): `serve` against the fake platform; the presence is a value the test gives. A change of mode
//! writes the runner slice's CPU and IO weights through the pool, once per change, and never a memory limit (the allocator
//! design, 5.3.6).

use super::*;
use crate::serve::presence::{Seen, Session};

/// A person at the machine: an active session at a seat.
fn here() -> Seen {
    Seen {
        sessions: vec![Session {
            id: "1".into(),
            seat: Some("seat0".into()),
            active: true,
            ..Default::default()
        }],
    }
}

/// The weights the pool wrote on the runner slice (`Root`), in order.
fn root_weights(calls: &Shared<Calls>) -> Vec<Vec<(String, String)>> {
    saman::lock(calls)
        .props
        .iter()
        .filter(|(unit, _)| unit == "Root")
        .map(|(_, p)| p.clone())
        .collect()
}

/// The weights W of the runner slice, with its `MemoryLow` 0 (no protection: L3 of the 2026-12-21 utilization audit).
fn weights(w: u32) -> Vec<(String, String)> {
    vec![
        ("CPUWeight".to_string(), w.to_string()),
        ("IOWeight".to_string(), w.to_string()),
        ("MemoryLow".to_string(), "0".to_string()),
    ]
}

/// [D] (5.3.6) Away to present: the runner slice's weights go to 1 in the step of the presence event, and the change
/// writes no memory limit on any cgroup.
#[test]
fn away_to_present_writes_weights_and_no_memory_limit() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _) =
            serve_with(b, d.path(), MachineRole::Shared, Shared::default());
        hello(b, &mut s);
        s.ready(b);
        out.take();
        saman::lock(&calls).props.clear();
        s.presence.apply(&here());
        s.ready(b);
        assert_eq!(root_weights(&calls), vec![weights(1)]);
        let c = saman::lock(&calls);
        assert!(
            !c.props
                .iter()
                .any(|(_, p)| p.iter().any(|(k, _)| k == "MemoryMax" || k == "MemoryHigh")),
            "a mode change writes no memory limit: {:?}",
            c.props
        );
    })
    .unwrap();
}

/// [D] (5.3.6) Present to away: the weights go back to 100.
#[test]
fn present_to_away_lifts_the_weights() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _) =
            serve_with(b, d.path(), MachineRole::Shared, Shared::default());
        hello(b, &mut s);
        s.ready(b);
        s.presence.apply(&here());
        s.ready(b);
        out.take();
        saman::lock(&calls).props.clear();
        s.presence.apply(&Seen::default());
        s.ready(b);
        assert_eq!(root_weights(&calls), vec![weights(100)]);
    })
    .unwrap();
}

/// [D] (5.3.6) A `serve` that starts while a person is at the machine gives the runner slice the present weights: the
/// first look writes them, and the hello writes none of its own.
#[test]
fn a_serve_started_present_writes_the_present_weights() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, _out, calls, _) =
            serve_with(b, d.path(), MachineRole::Shared, Shared::default());
        s.presence.apply(&here());
        hello(b, &mut s);
        s.ready(b);
        assert_eq!(root_weights(&calls), vec![weights(1)]);
    })
    .unwrap();
}

/// [D] (Review Focus 2) A lock and an unlock between two looks change no mode: each weight is written once, at the first
/// change.
#[test]
fn a_lock_unlock_flap_between_looks_writes_each_weight_once() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, _out, calls, _) =
            serve_with(b, d.path(), MachineRole::Shared, Shared::default());
        hello(b, &mut s);
        s.ready(b);
        saman::lock(&calls).props.clear();
        s.presence.apply(&here());
        s.ready(b);
        s.presence.apply(&Seen::default());
        s.presence.apply(&here());
        s.ready(b);
        assert_eq!(root_weights(&calls), vec![weights(1)]);
    })
    .unwrap();
}
