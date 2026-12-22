//! What the jobserver's sizing counts (the concurrency audit, C13).
//!
//! test-pattern: [D] `serve` driven by hand on the fake platform.

use super::*;

/// [D] (C13 a) A job that takes part is admitted, then waits for its inputs and its start. The `ready` that runs meanwhile
/// sizes the pool: its entry stays, because the job's end is the event that removes it.
#[test]
fn the_peaks_of_an_admitted_job_stay_until_it_ends() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        hello(b, &mut s);
        out.take();
        let mut spec = super::super::tests_spec();
        spec.derived.jobserver = true;
        // j1 runs: the pool is open
        offer_and_start(b, &mut s, &out, &spec);
        out.take();
        // j2 is admitted and not started
        let mut r = jr();
        r.job = "j2".into();
        s.handle(
            b,
            Frame::Job {
                r,
                spec: Box::new(spec),
                priority: forseti::Priority::P3,
                expected: None,
                input_key: String::new(),
                head: None,
                est: crate::serve::warm_est(512),
            },
        );
        assert!(
            out.take()
                .iter()
                .any(|f| matches!(f, Frame::Admit { r, .. } if r.job == "j2")),
            "j2 is admitted"
        );
        s.pool_jobs
            .insert("j2".into(), super::super::pool::Entry::admitted(None));
        assert!(s.ready(b) == Next::Go);
        assert!(
            s.pool_jobs.contains_key("j2"),
            "a read before its start dropped an admitted job"
        );
    })
    .unwrap();
}

/// [D] (L3 of the 2026-12-21 utilization audit; the allocator design 5.4: no `memory.low`) the runner's two slices get
/// `MemoryLow` 0 with their first write, so a drop-in that set `MemoryLow=infinity` protects nothing.
#[test]
fn the_runner_slices_get_no_memory_low() {
    use super::super::pool::Order;
    for o in [
        Order::WorkMax { mib: 1000 },
        Order::RunnerWeights { cpu: 100, io: 100 },
    ] {
        let (_, props) = o
            .order()
            .expect("an order of the runner's slices is always written");
        assert!(props.contains(&("MemoryLow", "0".to_string())), "{props:?}");
    }
}

/// [D] (desktop serve log, 2026-12-21: 102 refused writes of `MemoryHigh=0M`) a slow at 0 MiB is refused before any
/// write, with a typed reason (`invalid`): it frees nothing, and systemd refuses it out of range. A slow at a use above 0
/// is written.
#[test]
fn a_slow_at_zero_mib_is_refused_with_a_typed_reason() {
    use super::super::pool::Order;
    let zero = Order::JobSlow {
        slice: "j.slice".into(),
        mib: Some(0),
    }
    .order();
    assert_eq!(zero.map_err(|e| e.kind()).err(), Some(villa::Kind::Invalid));
    let (_, props) = Order::JobSlow {
        slice: "j.slice".into(),
        mib: Some(4000),
    }
    .order()
    .expect("a slow above 0 is written");
    assert!(
        props.contains(&("MemoryHigh", "4000M".to_string())),
        "{props:?}"
    );
}
