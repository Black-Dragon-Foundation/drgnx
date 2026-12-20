//! What the jobserver's sizing counts (the concurrency audit, C13).
//!
//! test-pattern: [D] `serve` driven by hand on the fake platform.

use super::*;

/// [D] (C13 a) A job that takes part is admitted with the unit peaks of its history, then waits for its inputs and its
/// start. The `ready` that runs meanwhile sizes the pool: the peaks are still counted, because the job's end is the event
/// that removes them. (A read that dropped them made the pool too big for the biggest units of the next job.)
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
            Frame::Offer {
                r,
                spec: Box::new(spec),
                priority: forseti::Priority::P3,
                expected: None,
                input_key: String::new(),
                grant_hint: None,
                est: crate::serve::warm_est(512),
            },
        );
        assert!(
            out.take()
                .iter()
                .any(|f| matches!(f, Frame::Admit { r, .. } if r.job == "j2")),
            "j2 is admitted"
        );
        s.pool_jobs.insert(
            "j2".into(),
            super::super::pool::Entry::admitted(vec![4096], None),
        );
        assert!(s.ready(b) == Next::Go);
        assert!(
            s.pool_jobs.contains_key("j2"),
            "a read before its start dropped the peaks of an admitted job"
        );
    })
    .unwrap();
}

/// [D] (C13 b) The cores that a refused P1-P2 offer needs are kept by the next sizing that runs. A read that finds the pool
/// not open, or a sizing under way, does not use them up.
#[test]
fn the_cores_a_waiting_offer_needs_are_kept_until_a_sizing_uses_them() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        hello(b, &mut s);
        out.take();
        // no job has made the pool: a read has nothing to size
        s.p12_cores = 4;
        assert!(s.ready(b) == Next::Go);
        assert_eq!(s.p12_cores, 4, "a read with no pool took the cores");
    })
    .unwrap();
}
