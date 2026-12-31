use super::*;
use crate::runners::sizing_table::ProjectSizing;

/// [D] pure (allocator design 5.3.7): the ceiling of an `oom` re-run is the job's own `mem.max`, and no more than the ceiling
/// the runner said in its `hello-ok` or in its last `ceiling` frame; free memory never moves it. With no figure it is
/// `mem.max`.
#[test]
fn the_oom_ceiling_follows_what_the_machine_gives() {
    fn said(q: &Queue, runner: &str) -> Option<u64> {
        let runner = runner.to_string();
        q.core(move |st| st.runners.get(&runner).and_then(|r| r.ceiling_mib))
    }
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            assert_eq!(said(&q, "r1"), None, "no such runner");
            add(&q, "r1", 30);
            hello(&q, "r1", true, 100);
            assert_eq!(said(&q, "r1"), None, "a hello with no ceiling says none");
            ready(&q, "r1", 16_000, &[], &[], 100);
            assert_eq!(said(&q, "r1"), None, "free memory is no ceiling");
            let f = Frame::HelloOk {
                version: PROTO_VERSION,
                bundle: String::new(),
                hub_id: "h".into(),
                runner_id: String::new(),
                boot_id: String::new(),
                linger: true,
                attempts: vec![],
                missing: vec![],
                ceiling_mib: 26_112,
            };
            frame(&q, "r1", f, 101);
            let figure = said(&q, "r1");
            assert_eq!(figure, Some(26_112));
            ready(&q, "r1", 1_000, &[], &[], 102);
            assert_eq!(
                said(&q, "r1"),
                figure,
                "the ceiling does not move with free memory"
            );
            assert_eq!(forseti::ceiling::hard(22_528, figure), 22_528);
            assert_eq!(
                forseti::ceiling::hard(forseti::ceiling::AUTO, figure),
                26_112
            );
            // a new `machine` frame changed the ceiling there: the runner's `ceiling` frame is the new figure at once,
            // with no new link
            frame(&q, "r1", Frame::Ceiling { mib: 20_480 }, 103);
            assert_eq!(
                said(&q, "r1"),
                Some(20_480),
                "the runner's word on a change"
            );
        });
    })
    .unwrap();
}

/// [D] pure (ipf11, the runners repair's F2): a job with no stage maximum (`AUTO`) has the machine's room as its ceiling,
/// never a written number, and its first `oom` runs again (5.3.7: a count only).
#[test]
fn an_automatic_jobs_oom_rerun_reaches_the_machines_room() {
    let auto = forseti::ceiling::AUTO;
    assert_eq!(forseti::ceiling::hard(auto, Some(16_000)), 16_000);
    assert_eq!(forseti::ceiling::hard(auto, None), u64::MAX);
    let s = forseti::SizingSettings::default();
    let prior = [forseti::OomGrant {
        cap_mib: 4198,
        jobs: 1,
    }];
    assert_eq!(
        forseti::rerun::next(
            s.oom_rerun,
            s.oom_rerun_max,
            &prior,
            forseti::ceiling::hard(auto, Some(16_000)),
            None,
        ),
        forseti::rerun::Rerun::Again
    );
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
        lines.contains(
            &"estimate: unknown (no run of this key says anything of memory yet)".to_string()
        ),
        "{lines:?}"
    );
    assert!(
        lines.contains(&"need: 512 MiB (its declared minimum; no estimate yet)".to_string()),
        "{lines:?}"
    );
    // a key with no rows starts under the settle rule (allocator design 5.2), never as a probe with a reserved cap
    assert!(
        lines.contains(&forseti::why::NO_ROWS_LINE.to_string()),
        "{lines:?}"
    );
    assert!(
        !lines.iter().any(|l| l.starts_with("probe")),
        "the probe slot is gone: {lines:?}"
    );
    assert!(
        lines.contains(&"warm mode: not earned (0 of 5 warm runs in a row)".to_string()),
        "{lines:?}"
    );
    let spec = q.spec_on_owner("x1").unwrap();
    let ran =
        json!({"verdict": "Pass", "wall_s": 60.0, "cpu_s": 60.0, "mem_peak_mib": 4000, "jobs": 4});
    q.hand(move |_, q, st| q.record_run(st, &spec, LOCAL, &ran, 150));
    let lines = q.wait_lines_on_owner("x1", 200);
    assert!(
        !lines.contains(&forseti::why::NO_ROWS_LINE.to_string()),
        "a key with a run has rows: {lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("estimate for a cold run: memory p95 4000 MiB")),
        "{lines:?}"
    );
    assert!(
        lines.contains(&"need: 4000 MiB (the memory p95 of its key)".to_string()),
        "the need is the key's memory p95: {lines:?}"
    );
}).unwrap();
    })
    .unwrap();
}

/// [D] pure (the one estimator, the manager's call 2026-12-21: the `jobs why` need line read a second estimate that the
/// grant never read, so it named 2304 MiB for a key whose grant reserved 4000): the need line of `jobs why` names the
/// reserve that the grant of an offer to that machine holds, from the same `KeyEstimate`.
#[test]
fn the_need_line_and_the_grant_read_the_same_estimate() {
    saman::entry(|b| {
        saman::entry(|_| {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            q.submit_on_owner(job("x1", Priority::P3, 512), 100);
            let spec = q.spec_on_owner("x1").unwrap();
            let ran = json!({"verdict": "Pass", "wall_s": 60.0, "cpu_s": 60.0, "mem_peak_mib": 4000, "jobs": 4});
            let s2 = spec.clone();
            q.hand(move |_, q, st| q.record_run(st, &s2, LOCAL, &ran, 150));
            let s3 = spec.clone();
            let est = q.core(move |st| st.estimate_on(&s3, None, LOCAL, 0, false));
            let est_mib = forseti::grant::reserve_mib(&est, spec.mem_mib.min, 0);
            let (grant, _) = forseti::grant::grant_for(&spec, est_mib, 8192, 8);
            assert_eq!(grant.reserve_mib, 4000);
            let lines = q.wait_lines_on_owner("x1", 200);
            let need = lines
                .iter()
                .find(|l| l.starts_with("need: "))
                .unwrap_or_else(|| panic!("no need line: {lines:?}"));
            assert!(
                need.starts_with(&format!("need: {} MiB", grant.reserve_mib)),
                "the need line names the grant's reserve {}: {need}",
                grant.reserve_mib
            );
        })
        .unwrap();
    })
    .unwrap();
}

/// The stage SUITE of the preset PRESET with the toolchain TOOLS in PROJECT.
fn stage_of(suite: &str, preset: &str, tools: &str, project: &str) -> JobSpec {
    let mut spec = blank_spec(suite);
    spec.kind = Kind::Build;
    spec.suite = Some(suite.into());
    spec.derived.preset = Some(preset.into());
    spec.derived.toolchain = Some(tools.into());
    spec.project.0 = project.into();
    spec
}

/// What the hub estimates for SPEC's memory on this machine.
fn p95_of(q: &Queue, spec: &JobSpec) -> Option<u64> {
    let spec = spec.clone();
    q.core(move |st| st.estimate_on(&spec, None, LOCAL, 0, false).mem_p95_mib)
}

/// [D] pure (2026-12-31: a new stage planned 512 MiB and grew to 13 GB beside a build of 19 GB): a key with no run takes
/// the largest memory p95 of the keys that do the same work (the preset and toolchain in the project), `jobs why` names
/// that source, and the work is kept with the run.
#[test]
fn a_new_stage_starts_from_the_stages_of_its_preset_and_toolchain() {
    saman::entry(|b| {
        saman::entry(|_| {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            for (suite, peak) in [("compile", 13_312), ("lint", 2_000)] {
                let spec = stage_of(suite, "cargo", "sha256:t1", "p1");
                let ran = json!({"verdict": "Pass", "wall_s": 60.0, "cpu_s": 60.0, "mem_peak_mib": peak});
                q.hand(move |_, q, st| q.record_run(st, &spec, LOCAL, &ran, 100));
            }
            let new = stage_of("timings", "cargo", "sha256:t1", "p1");
            assert_eq!(p95_of(&q, &new), Some(13_312));
            for other in [
                stage_of("timings", "plain", "sha256:t1", "p1"),
                stage_of("timings", "cargo", "sha256:t2", "p1"),
                stage_of("timings", "cargo", "sha256:t1", "p2"),
            ] {
                assert_eq!(p95_of(&q, &other), None, "{other:?}");
            }
            let mut queued = stage_of("timings", "cargo", "sha256:t1", "p1");
            queued.name = "x1".into();
            let mut x1 = job("x1", Priority::P3, 512);
            x1.spec = queued;
            q.submit_on_owner(x1, 200);
            let lines = q.wait_lines_on_owner("x1", 200);
            for line in [
                "estimate: no run of this key yet; memory 13312 MiB, the largest p95 of the stages of its preset and toolchain in this project",
                "need: 13312 MiB (that estimate)",
            ] {
                assert!(lines.contains(&line.to_string()), "{lines:?}");
            }
            // the flush waits with a deadline, which needs a runtime
            let kept = saman::block_on_current(async {
                q.flush().await;
                kept(&q, None).await
            });
            let work = forseti::history::work_of(&new);
            assert_eq!(
                kept.history.iter().filter(|r| r.sz.work == work).count(),
                2,
                "{:?}",
                kept.history
            );
        })
        .unwrap();
    })
    .unwrap();
}

/// Ten runs of SPEC on r1, eight of 10,000 MiB and two of 16,000.
fn ten_runs(q: &Queue, spec: &JobSpec) {
    let spec = spec.clone();
    q.hand(move |_, q, st| {
        for i in 0..10 {
            let peak = if i < 8 { 10_000 } else { 16_000 };
            let ran =
                json!({"verdict": "Pass", "wall_s": 60.0, "cpu_s": 60.0, "mem_peak_mib": peak});
            q.record_run(st, &spec, "r1", &ran, 10 + i);
        }
    });
}

/// [D] pure (the allocator design, 5.2.1): the usual need is for a job that a freeze can help: a keyed job cannot be
/// frozen for memory, and a job that ran out of memory starts again with the careful figure.
#[test]
fn a_job_that_a_freeze_cannot_help_has_no_usual_need() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let spec = blank_spec("x1");
            ten_runs(&q, &spec);
            let mut keyed = spec.clone();
            keyed.keys = vec!["a-key".into()];
            let (plain, keyed, oomed) = q.core(move |st| {
                let of = |s: &JobSpec, oomed| st.estimate_on(s, None, "r1", 0, oomed).mem_usual_mib;
                (of(&spec, false), of(&keyed, false), of(&spec, true))
            });
            assert_eq!(plain, Some(10_000));
            assert_eq!(keyed, None);
            assert_eq!(oomed, None);
        })
    })
    .unwrap();
}

/// [D] pure (the allocator design, 5.2.1): a pull of a machine that can pause a job is answered with a job whose usual
/// need fits, and `jobs why` names both figures; on a machine without swap the p95 counts.
#[test]
fn a_pull_is_answered_by_the_usual_need_where_a_job_can_be_paused() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            for (swap, starts) in [(0, false), (8000, true)] {
                let dir = tempfile::tempdir().unwrap();
                let (q, _rx) = test_queue(b, dir.path(), None, true);
                add(&q, "r1", 600);
                hello(&q, "r1", true, 100);
                let x = job("x1", Priority::P3, 64);
                ten_runs(&q, &x.spec);
                say_state(&q, "r1", 100, false, None, |s| s.free_mib = 12_000);
                q.core(move |st| {
                    let r = st.runners.get_mut("r1").and_then(|r| r.ready.as_mut());
                    r.expect("r1 said its state").state.pause_swap_mib = swap;
                });
                q.submit_on_owner(x, 100);
                q.tick(100);
                let on = q.row_on_owner("x1").unwrap().machine;
                assert_eq!(on.is_some(), starts, "swap {swap}");
                let need = q
                    .wait_lines_on_owner("x1", 100)
                    .into_iter()
                    .find(|l| l.starts_with("need: "))
                    .unwrap_or_default();
                let words = if starts {
                    "need: about 10000 MiB"
                } else {
                    "need: 16000 MiB"
                };
                assert!(need.starts_with(words), "swap {swap}: {need}");
            }
        })
    })
    .unwrap();
}

/// [D] pure (the desktop, 2026-12-27): a job whose one run used 27,650 MiB, on a machine that has 28,250 MiB free and a
/// ceiling of 29,169. It goes to the machine when no job is there. When the runner admitted a job after its last state,
/// that state still says that no job holds memory: the pull's lower figure does not let the large job start beside it.
#[test]
fn a_job_over_the_empty_machine_goes_there_only_when_no_job_is_there() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            for busy in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let (q, _rx) = test_queue(b, dir.path(), None, true);
                add(&q, "r1", 600);
                hello(&q, "r1", true, 100);
                let x = job("x1", Priority::P3, 64);
                let spec = x.spec.clone();
                q.hand(move |_, q, st| {
                    let mut ran = json!({"verdict": "Pass", "wall_s": 60.0, "cpu_s": 60.0});
                    ran["mem_peak_mib"] = json!(27_650);
                    q.record_run(st, &spec, "r1", &ran, 10);
                });
                say_state(&q, "r1", 100, false, None, |s| {
                    s.free_mib = 28_250;
                    s.ceiling_mib = 29_169;
                });
                if busy {
                    q.submit_on_owner(job("a1", Priority::P2, 64), 100);
                    q.tick(100);
                    let on = q.row_on_owner("a1").unwrap().machine;
                    assert_eq!(on.as_deref(), Some("r1"), "the first job is there");
                    // its next pull, before its next look at the machine
                    q.core(|st| st.runners.get_mut("r1").unwrap().pull = Some(27_250));
                }
                q.submit_on_owner(x, 101);
                q.tick(101);
                let on = q.row_on_owner("x1").unwrap().machine;
                assert_eq!(on.is_some(), !busy, "a job is there: {busy}");
            }
        })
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
            q.read_sizing(Arc::new(|| json!({"owed-share": 1.4})));
            let spec = blank_spec("x1");
            let safer = ProjectSizing::of(&json!({"owed-share": 1.6}));
            let looser = ProjectSizing::of(&json!({"owed-share": 1.1}));
            let margins = q.core(move |st| {
                (
                    st.basis_on(&spec, None, LOCAL, 0).settings.owed_share,
                    st.basis_on(&spec, Some(&safer), LOCAL, 0)
                        .settings
                        .owed_share,
                    st.basis_on(&spec, Some(&looser), LOCAL, 0)
                        .settings
                        .owed_share,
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

/// [D] pure (proof ipf13: xtask-bin had 13 runs and still asked 24312 MiB; the manager's call 2026-12-21: the fallback
/// binds): a stage whose tree crossed a size bucket has no rows under its new key, and its estimate reads the same
/// stage's rows of the nearest bucket on that machine: the nearest bucket's figure, and the grant reserves it.
#[test]
fn a_stage_on_a_tree_of_another_size_bucket_reads_its_siblings_rows() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            let mut spec = blank_spec("x1");
            spec.suite = Some("nextest".into());
            spec.derived.tree_bucket = Some(10);
            let result = json!({
                "verdict": "Pass", "wall_s": 100.0, "cpu_s": 200.0, "mem_peak_mib": 3730,
                "grant": {"cores": 4, "mem_cap_mib": 8192, "reserve_mib": 8192}
            });
            let old = spec.clone();
            q.hand(move |_, q, st| q.record_run(st, &old, LOCAL, &result, 10));
            q.flush().await;
            let mut grown = spec.clone();
            grown.derived.tree_bucket = Some(11);
            assert_ne!(forseti::history_key(&spec), forseti::history_key(&grown));
            let g2 = grown.clone();
            let (estimate, basis) = q.core(move |st| {
                (
                    st.estimate_on(&g2, None, LOCAL, 0, false),
                    st.basis_on(&g2, None, LOCAL, 0).estimate,
                )
            });
            assert_eq!(estimate.mem_p95_mib, Some(3730), "{estimate:?}");
            assert_eq!(basis, estimate, "`jobs why` reads the same figure");
            let est_mib = forseti::grant::reserve_mib(&estimate, grown.mem_mib.min, 0);
            let (grant, _) = forseti::grant::grant_for(&grown, est_mib, 8192, 8);
            assert_eq!(
                grant.reserve_mib, 3730,
                "the nearest bucket's figure binds the grant"
            );
        })
    })
    .unwrap();
}

/// [D] pure (the first jobs of a stage on a tree that grew across a size bucket): a few small runs under the new key do not
/// hide the stage's past on that machine: while the key has too few runs for its usual need, the larger figure of the two
/// counts; a key with enough runs of its own is asked alone.
#[test]
fn a_key_with_few_runs_reads_its_siblings_too() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let of = |bucket: u8| {
                let mut spec = blank_spec("x1");
                spec.suite = Some("nextest".into());
                spec.derived.tree_bucket = Some(bucket);
                spec
            };
            let ran = |spec: &JobSpec, peak: u64, from: u64, n: u64| {
                let spec = spec.clone();
                q.hand(move |_, q, st| {
                    for i in 0..n {
                        let ran = json!({
                            "verdict": "Pass", "wall_s": 60.0, "cpu_s": 60.0, "mem_peak_mib": peak
                        });
                        q.record_run(st, &spec, "r1", &ran, from + i);
                    }
                });
            };
            let need = |spec: &JobSpec| {
                let spec = spec.clone();
                q.core(move |st| st.estimate_on(&spec, None, "r1", 0, false).mem_p95_mib)
            };
            let (old, grown) = (of(10), of(11));
            ran(&old, 12_000, 10, 10);
            ran(&grown, 500, 30, 1);
            assert_eq!(need(&grown), Some(12_000), "one small run hides the past");
            // more than its siblings had: its own figure
            ran(&grown, 14_000, 40, 1);
            assert_eq!(need(&grown), Some(14_000));
            // the key has a past of its own now
            let settled = of(12);
            ran(&settled, 500, 60, 8);
            assert_eq!(need(&settled), Some(500));
        })
    })
    .unwrap();
}

/// The runs of one build stage on the desktop until 2026-12-29 00:03, as `(peak MiB, warm, paused)`, the oldest first: on
/// the tree's size before (its 20 newest cold and warm ones), then on its size now.
const BUILDS_BEFORE: [(u64, bool, bool); 21] = [
    (12_357, false, false),
    (15_867, false, false),
    (770, false, false),
    (9_307, false, false),
    (13_306, false, false),
    (16_637, false, false),
    (13_226, false, false),
    (12_841, false, false),
    (9_424, false, false),
    (7_071, false, false),
    (11_581, false, false),
    (22_585, true, false),
    (19_184, true, true),
    (29_273, true, false),
    (10_851, true, false),
    (11_607, true, false),
    (11_862, true, false),
    (11_333, true, false),
    (11_209, true, false),
    (17_166, true, false),
    (13_714, true, false),
];
const BUILDS_NOW: [(u64, bool, bool); 28] = [
    (20_005, false, false),
    (13_870, false, false),
    (127, false, false),
    (12_478, false, false),
    (615, true, false),
    (4_438, true, false),
    (1_631, true, false),
    (3_023, true, false),
    (12_873, true, false),
    (12_677, true, false),
    (2_893, true, false),
    (2_946, true, false),
    (10_519, true, false),
    (1_854, true, false),
    (7_085, true, false),
    (2_627, true, false),
    (3_713, true, false),
    (390, true, false),
    (1_339, true, false),
    (1_879, true, false),
    (9_779, true, false),
    (628, true, false),
    (4_137, true, false),
    (28_487, false, false),
    (4_094, true, false),
    (27_653, true, true),
    (14_721, true, false),
    (21_768, true, false),
];

/// The build stage on a tree of size BUCKET.
fn build_of(bucket: u8) -> JobSpec {
    let mut spec = blank_spec("x1");
    spec.suite = Some("build".into());
    spec.derived.tree_bucket = Some(bucket);
    spec
}

/// MACHINE's history gets RUNS (peak, warm, paused) of the build on a tree of size BUCKET, from the time FROM on.
fn learn_builds(q: &Queue, machine: &str, bucket: u8, from: u64, runs: &[(u64, bool, bool)]) {
    let key = forseti::history_key(&build_of(bucket));
    let (machine, runs) = (machine.to_string(), runs.to_vec());
    q.core(move |st| {
        let settings = st.settings_of(&machine, None);
        for (at, (peak, warm, paused)) in (from..).zip(runs) {
            let row = HistRow {
                key: key.clone(),
                machine: machine.clone(),
                grant: forseti::Grant {
                    cores: 24,
                    mem_cap_mib: 0,
                    reserve_mib: 0,
                },
                wall_s: 300.0,
                cpu_s: 1200.0,
                mem_peak_mib: peak,
                verdict: forseti::Verdict::Pass,
                disturbed: paused,
                at,
                in_place: warm,
                disk_gib: None,
                io_mib: 0,
                sz: forseti::RowSizing {
                    reuse: if warm {
                        forseti::history::Reuse::SameEpoch
                    } else {
                        forseti::history::Reuse::None
                    },
                    ..Default::default()
                },
            };
            st.learn(row, &settings);
        }
    });
}

/// What the start of the build on a tree of size 6, changed by CHANGE, asks r1 for when r1 has swap: the reserve and its
/// cache margin.
fn build_need(q: &Queue, change: fn(&mut JobSpec), evictions: u32, oomed: bool) -> u64 {
    let mut spec = build_of(6);
    change(&mut spec);
    q.core(move |st| {
        let est = st.estimate_on(&spec, None, "r1", evictions, oomed);
        let e = forseti::grant::reserve_mib(&est, spec.mem_mib.min, 73_728);
        e + forseti::control::cache_margin(e)
    })
}

/// [D] pure (the desktop, 2026-12-28 23:07: each build asked for 31,336 MiB, more than the machine has, because one cold
/// run had used 28,487): the history as the desktop's store has it gives the usual need of the stage's cold runs at the
/// first question, with nothing to clean up. The jobs that a pause cannot help, and one that declares more, keep the
/// careful figure.
#[test]
fn one_large_run_in_the_history_does_not_make_each_build_ask_for_the_machine() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            learn_builds(&q, "r1", 5, 10, &BUILDS_BEFORE);
            learn_builds(&q, "r1", 6, 100, &BUILDS_NOW);
            let need = |change: fn(&mut JobSpec), evictions: u32, oomed: bool| {
                build_need(&q, change, evictions, oomed)
            };
            assert_eq!(need(|_| {}, 0, false), 15_257);
            let careful = 31_336;
            assert_eq!(need(|s| s.keys = vec!["k".into()], 0, false), careful);
            assert_eq!(need(|_| {}, 2, false), careful, "shed twice");
            assert_eq!(need(|_| {}, 0, true), careful, "after an oom");
            assert_eq!(need(|s| s.mem_mib.min = 20_000, 0, false), 22_000);
            // the next warm run earns the warm mode, whose own runs are enough
            learn_builds(&q, "r1", 6, 200, &[(9_000, true, false)]);
            assert_eq!(need(|_| {}, 0, false), 11_571);
        })
    })
    .unwrap();
}

/// [D] pure: the runs on trees of a near size count on their own machine only; the key's own runs count from every machine,
/// as they do for its p95.
#[test]
fn the_neighbours_of_another_machine_do_not_count() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let (q, _rx) = test_queue(b, one.path(), None, true);
            learn_builds(&q, "r2", 5, 10, &BUILDS_BEFORE);
            learn_builds(&q, "r1", 6, 100, &BUILDS_NOW);
            assert_eq!(build_need(&q, |_| {}, 0, false), 31_336);
            let (q, _rx) = test_queue(b, two.path(), None, true);
            learn_builds(&q, "r1", 5, 10, &BUILDS_BEFORE);
            learn_builds(&q, "r2", 6, 100, &BUILDS_NOW);
            assert_eq!(build_need(&q, |_| {}, 0, false), 15_257);
        })
    })
    .unwrap();
}

/// [D] pure (the desktop, 2026-12-29): `jobs why` of a job that waits, and so has no machine, reads the history of the
/// runner that can pause it and names the need that an offer there carries, not the careful figure of this machine, which
/// has no swap for a pause.
#[test]
fn jobs_why_of_a_waiting_job_names_the_need_on_the_runner_that_can_pause_it() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            for name in ["r0", "r1"] {
                add(&q, name, 600);
                hello_free(&q, name, true, 100, 100);
            }
            learn_builds(&q, "r1", 5, 10, &BUILDS_BEFORE);
            learn_builds(&q, "r1", 6, 100, &BUILDS_NOW);
            q.core(|st| {
                let r = st.runners.get_mut("r1").and_then(|r| r.ready.as_mut());
                r.expect("r1 said its state").state.pause_swap_mib = 73_728;
            });
            let mut waits = job("w1", Priority::P3, 64);
            waits.spec.suite = Some("build".into());
            waits.spec.derived.tree_bucket = Some(6);
            q.submit_on_owner(waits, 300);
            let lines = q.wait_lines_on_owner("w1", 300);
            let words = "need: about 13870 MiB (three of four runs of this stage stay under it, on trees of this size and \
                         of near sizes), up to 28487 MiB";
            assert!(lines.iter().any(|l| l == words), "{lines:?}");
        })
    })
    .unwrap();
}

/// [D] the OOM re-run rule's machines: the most a machine gives a job is its ceiling less the runaway margin, over every
/// machine that may take the job, one that is away too
#[test]
fn the_largest_cap_counts_a_machine_that_is_away() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            for (runner, ceiling_mib) in [("r1", 2_304), ("r2", 16_000)] {
                add(&q, runner, 600);
                let hello = Frame::HelloOk {
                    version: PROTO_VERSION,
                    bundle: String::new(),
                    hub_id: "h".into(),
                    runner_id: String::new(),
                    boot_id: String::new(),
                    linger: true,
                    attempts: vec![],
                    missing: vec![],
                    ceiling_mib,
                };
                frame(&q, runner, hello, 100);
                settle_room(&q, runner, 1_000, 100);
            }
            let mut x = job("x1", Priority::P3, 512);
            x.spec.mem_mib.max = forseti::ceiling::AUTO;
            q.submit_on_owner(x, 100);
            lost(&q, "r2", 110);
            let q2 = q.clone();
            assert_eq!(
                q.core(move |st| q2.most_cap(st, "x1", 256)),
                Some(16_000 - 256)
            );
        })
    })
    .unwrap();
}

/// [D] the estimate of a job that ran out of memory is cut to what the machine admits when empty; another job of the same
/// key, and the history, keep the measured peak
#[test]
fn an_oom_jobs_estimate_is_cut_to_what_the_machine_admits() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            let hello = Frame::HelloOk {
                version: PROTO_VERSION,
                bundle: String::new(),
                hub_id: "h".into(),
                runner_id: String::new(),
                boot_id: String::new(),
                linger: true,
                attempts: vec![],
                missing: vec![],
                ceiling_mib: 4_000,
            };
            frame(&q, "r1", hello, 100);
            q.submit_on_owner(job("x1", Priority::P3, 512), 100);
            let spec = q.spec_on_owner("x1").unwrap();
            let ran = json!({"verdict": "Pass", "wall_s": 60.0, "cpu_s": 60.0, "mem_peak_mib": 3744, "jobs": 4});
            let s2 = spec.clone();
            q.hand(move |_, q, st| q.record_run(st, &s2, "r1", &ran, 150));
            let (cut, kept) = q.core(move |st| {
                let of = |oomed| st.estimate_on(&spec, None, "r1", 0, oomed).mem_p95_mib;
                (of(true), of(false))
            });
            assert_eq!(kept, Some(3744));
            let margin = forseti::SizingSettings::default().cache_margin_mib;
            assert_eq!(cut, Some(forseti::control::largest_admitted(4_000, margin)));
        })
    })
    .unwrap();
}
