//! What a jobserver job measured of its parallelism (`result.parallel`) is in its history row, kept over a restart, and
//! the next estimate of its key reads it (the proof run ipf11). test-pattern: [D] pure, jobs.db in a folder.

use super::*;

// [D] pure: a run whose result says its cgroup ran 6 compilers at one look, with at most 12 tokens in its pool, leaves a row
// with `peak_par` 6 and `tokens` 12 (H4 of the 2026-12-21 audit), the row comes back
// after a restart, and the key's next estimate takes 6 as a floor of its useful parallelism (6 × 1.25), where CPU time over
// wall time says 2
#[test]
fn a_jobserver_jobs_parallelism_is_in_its_history_row_and_the_next_estimate() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let queue = || {
                Queue::for_test(
                    b,
                    QueueCfg {
                        hub_id: "h".into(),
                        exec_root: dir.path().to_path_buf(),
                        local: one_slot_runner(b, dir.path()),
                        store: dir.path().join("jobs.db"),
                        disks: urdr::disk::Disks::default(),
                    },
                )
                .0
            };
            let mut spec = blank_spec("x1");
            spec.command = vec!["cargo".into(), "build".into()];
            let key = forseti::history_key(&spec);
            let result = json!({
                "verdict": "Pass", "wall_s": 100.0, "cpu_s": 200.0, "mem_peak_mib": 500,
                "grant": {"cores": 24, "mem_cap_mib": 4096, "reserve_mib": 4096},
                "parallel": {"tokens": [[1, 8], [5, 12], [9, 4]], "peak_rustc": 6, "samples": 3, "jobs": 8}
            });
            let q = queue();
            let one = spec.clone();
            q.hand(move |_, q, st| q.record_run(st, &one, "r1", &result, 10));
            q.flush().await;
            let read = |q: &Queue| {
                let (key, spec) = (key.clone(), spec.clone());
                q.core(move |st| {
                    let peak: Vec<(u32, u32)> = st
                        .history_of(&key)
                        .iter()
                        .map(|r| (r.sz.peak_par, r.sz.tokens))
                        .collect();
                    let basis = st.basis_on(&spec, None, "r1", 0);
                    (peak, basis.estimate)
                })
            };
            let (peak, estimate) = read(&q);
            assert_eq!(
                peak,
                [(6, 12)],
                "the row carries the run's compilers and the most tokens it held"
            );
            let parallel = |e: forseti::estimate::Estimate| match e {
                forseti::estimate::Estimate::Known { parallel, .. } => parallel,
                other => panic!("{other:?}"),
            };
            assert_eq!(parallel(estimate), Some(7.5), "the estimate reads them");
            assert!(q.end(b).is_some(), "the queue ended");
            let again = queue();
            again.restore_kept_on_owner(kept(&again, None).await);
            let (peak, estimate) = read(&again);
            assert_eq!(peak, [(6, 12)], "the row comes back after a restart");
            assert_eq!(parallel(estimate), Some(7.5));
        })
    })
    .unwrap();
}
