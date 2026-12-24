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

/// [D] The kill's writes are the ones that the rows on a real cgroup prove (`tests/linux/runner_host.rs`, `KILL`; that
/// program is built without `serve`, so it cannot read this constant).
#[test]
fn the_kill_writes_what_its_real_rows_prove() {
    assert_eq!(
        super::super::pool::KILL,
        crate::linux::resize::KillWrites {
            free: ("memory.high", "max"),
            end: "cgroup.kill",
        }
    );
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
        let (_, props) = o.order();
        assert!(props.contains(&("MemoryLow", "0".to_string())), "{props:?}");
    }
}
