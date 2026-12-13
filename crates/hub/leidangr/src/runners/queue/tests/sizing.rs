use super::*;

/// [D] pure (job-sizing design §5.6): the ceiling of an `oom` re-run is the job's own `mem.max`, and no more than what
/// the machine gives jobs when its runner has reported it (the room of its last `ready` and what the hub's jobs hold
/// there); with no figure it is `mem.max`
#[test]
fn the_oom_ceiling_follows_what_the_machine_gives() {
    saman::entry(|b| {
        use super::super::frames::ceiling_mib;
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            assert_eq!(q.core(|st| st.machine_mib("r1")), None, "no such runner");
            assert_eq!(
                ceiling_mib(22_528, q.core(|st| st.machine_mib("r1"))),
                22_528
            );
            add(&q, "r1", 30);
            ready(&q, "r1", 16_000, &[], &[], 100);
            let figure = q.core(|st| st.machine_mib("r1"));
            assert_eq!(figure, Some(16_000));
            assert_eq!(
                ceiling_mib(22_528, figure),
                16_000,
                "the machine is the bound"
            );
            assert_eq!(
                ceiling_mib(8_000, figure),
                8_000,
                "the job's own bound is lower"
            );
        });
    })
    .unwrap();
}

/// [D] pure (job-sizing design §10): `jobs why` lists the sizing of a job's key: its estimate (unknown at first, then
/// known from its cold run), the need, and the warm mode
#[test]
fn jobs_why_lists_the_sizing_of_its_key() {
    saman::entry(|b| {
        saman::entry(|_| {
    let dir = tempfile::tempdir().unwrap();
    let (q, _rx) = test_queue(b, dir.path(), None, false);
    q.submit_on_owner(job("x1", Priority::P3, 512), 100);
    let lines = q.wait_lines_on_owner("x1", 100);
    assert!(
        lines.contains(&"estimate: unknown (no run of this key yet)".to_string()),
        "{lines:?}"
    );
    assert!(lines.iter().any(|l| l.starts_with("need: ")), "{lines:?}");
    assert!(
        lines.contains(&"warm mode: not earned (0 of 5 hits in a row)".to_string()),
        "{lines:?}"
    );
    let spec = q.spec_on_owner("x1").unwrap();
    let ran =
        json!({"verdict": "Pass", "wall_s": 60.0, "cpu_s": 60.0, "mem_peak_mib": 4000, "jobs": 4});
    q.hand(move |_, q, st| q.record_run(st, &spec, LOCAL, &ran, 150));
    let lines = q.wait_lines_on_owner("x1", 200);
    assert!(
        lines.iter().any(|l| l.starts_with(
            "estimate: known from this machine: envelope 4000 MiB over the last 1 cold runs"
        )),
        "{lines:?}"
    );
    assert!(
        lines.iter().any(|l| l.contains(" MiB at 4 jobs")),
        "the need is shown at the jobs of its last run: {lines:?}"
    );
}).unwrap();
    })
    .unwrap();
}

/// [D] pure (the proof run of 2026-12-13: nothing said which folder a cold build got): `jobs why` lists, for each attempt
/// its runner's result named, the folders the runner lent it, warm or cold, by which rule, or why it built in its own
#[test]
fn jobs_why_lists_what_each_attempts_runner_did_for_its_outputs() {
    saman::entry(|b| {
        saman::entry(|_| {
            use crate::runners::attempts::Event;
            use sleipnir::proto::{JobRef, Nonce};
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            q.submit_on_owner(job("x1", Priority::P3, 512), 100);
            q.hand(|_, _, st| {
                for (n, lend) in [
                    (
                        1,
                        json!({"outcome": "lent", "folders": [
                            {"output": "target", "folder": "o2", "warm": false, "pick": "new"}]}),
                    ),
                    (2, json!({"outcome": "private", "reason": "busy"})),
                ] {
                    let r = JobRef {
                        job: "x1".into(),
                        attempt: n,
                        nonce: Nonce([n as u8; 16]),
                    };
                    st.attempts.step(
                        100,
                        Event::Placed {
                            job: "x1".into(),
                            attempt: n,
                            nonce: r.nonce,
                            runner: "r1".into(),
                            grace_s: 0,
                            restartable: true,
                        },
                    );
                    st.attempts.step(
                        100,
                        Event::Started {
                            runner: "r1".into(),
                            r: r.clone(),
                        },
                    );
                    st.attempts.step(
                        110,
                        Event::Finished {
                            runner: "r1".into(),
                            r,
                            result: json!({"verdict": "Evicted", "lend": lend}),
                        },
                    );
                }
            });
            let lines = q.wait_lines_on_owner("x1", 200);
            assert!(
                lines.contains(&"attempt 1 outputs: target o2 (cold; a new folder)".to_string()),
                "{lines:?}"
            );
            assert!(
                lines.contains(
                    &"attempt 2 outputs: built in folders of its own (it started cold): busy"
                        .to_string()
                ),
                "{lines:?}"
            );
        })
        .unwrap();
    })
    .unwrap();
}

/// [D] pure (job-sizing design §5.5): the sizing basis of a job carries the evictions the job had (what the store counted),
/// where `evict-max` of them make the next attempt a probe: it was a constant 0, so no job ever reached it
#[test]
fn the_basis_carries_the_evictions_the_job_had() {
    saman::entry(|b| {
        saman::entry(|_| {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            let spec = blank_spec("x1");
            let seen = q.core(move |st| {
                (
                    st.basis_on(&spec, None, LOCAL, 0).evictions,
                    st.basis_on(&spec, None, LOCAL, 2).evictions,
                )
            });
            assert_eq!(seen, (0, 2));
        })
        .unwrap();
    })
    .unwrap();
}

/// [D] pure (job-sizing design §5.9): a project's `jobs.sizing` table in a job's placement can make a job's rules
/// safer and never looser than the user's table
#[test]
fn a_projects_sizing_table_reaches_the_basis_only_when_safer() {
    saman::entry(|b| {
        saman::entry(|_| {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            q.read_sizing(Arc::new(|| json!({"cap-margin": 1.4})));
            let spec = blank_spec("x1");
            let safer = json!({"cap-margin": 1.6});
            let looser = json!({"cap-margin": 1.1});
            let margins = q.core(move |st| {
                (
                    st.basis_on(&spec, None, LOCAL, 0).settings.cap_margin,
                    st.basis_on(&spec, Some(&safer), LOCAL, 0)
                        .settings
                        .cap_margin,
                    st.basis_on(&spec, Some(&looser), LOCAL, 0)
                        .settings
                        .cap_margin,
                )
            });
            assert_eq!(margins.0, 1.4);
            assert_eq!(margins.1, 1.6);
            assert_eq!(margins.2, 1.4, "a project cannot loosen the user's setting");
        })
        .unwrap();
    })
    .unwrap();
}
