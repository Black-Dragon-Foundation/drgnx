//! Recorded keys: what a job's end writes of its recording, in the one transaction that ends the job; and what the lookup
//! reads back. For a traced stage the manifest is the pass record.

use std::collections::BTreeMap;

use forseti::passkey::TreeFile;
use forseti::recorded::{
    Entry, Fact, Loss, LossReason, Outcome, Read, ReadKind, Recorded, UnitReads, UnitReport,
    Verdict as Audit,
};

use super::*;
use crate::runners::job::recorded::{RecordedEvidence, StageStats, UnitManifest};

fn manifest(unit: &str, fixed: &str, blob: &str, needs: Vec<(String, String)>) -> UnitManifest {
    UnitManifest {
        unit: unit.into(),
        fixed: fixed.into(),
        entries: vec![Entry::File {
            path: "crates/a/lib.rs".into(),
            mode: 0o100644,
            blob: blob.into(),
        }],
        needs,
        tests: 3,
    }
}

fn traced(role: Role) -> StageId {
    StageId {
        recorded: Some(vec![Fact::Kernel]),
        ..stage(role)
    }
}

fn kernel(k: &str) -> BTreeMap<String, String> {
    BTreeMap::from([("kernel".to_string(), k.to_string())])
}

/// Job J of the traced stage ID at tree T1 ends passed at NOW with the recording REC (a traced stage has no declared pass,
/// so no unit result goes with it).
fn end_with(s: &mut Store, j: &str, id: &StageId, now: u64, rec: RecordedEvidence) {
    let mut job = job(j, &[]);
    job.stage = Some(StageRef {
        digest: id.digest(),
        tree: "t1".into(),
    });
    s.submit(job, &ctx(now)).unwrap();
    s.apply(j, placed(Site::Local, 1, now), &ctx(now)).unwrap();
    s.put_listing(j, &units()).unwrap();
    let ev = Evidence {
        recorded: rec,
        ..Evidence::default()
    };
    s.apply_ended(j, Verdict::Pass, &ev, None, &ctx(now))
        .unwrap();
}

fn count(s: &Store, table: &'static str) -> i64 {
    s.read_sync(move |c| {
        c.query_row(&format!("select count(*) from {table}"), [], |r| r.get(0))
            .unwrap()
    })
}

fn report(unit: &str) -> (String, UnitReport) {
    (
        unit.into(),
        UnitReport {
            entries: 1,
            recorded: true,
            ..UnitReport::default()
        },
    )
}

/// The record of one manifest of unit `a` at fixed part FIXED: its file has the blob BLOB.
fn one(fixed: &str, blob: &str) -> RecordedEvidence {
    RecordedEvidence {
        keep: 4,
        manifests: vec![manifest("a", fixed, blob, vec![])],
        reports: vec![report("a")],
        ..RecordedEvidence::default()
    }
}

// [D] pure (a file): a unit that has never run has no manifest, so it runs
#[test]
fn a_first_run_has_no_manifest_and_runs() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let s = store(b, dir.path());
        let id = traced(Role::Author);
        assert_eq!(
            s.manifest_hit(&id.digest(), "a", "f1", &files("a1", "b1"), 4),
            None
        );
    })
    .unwrap();
}

// [D] pure (a file): the newest manifest that holds is the hit; one that does not hold is passed over
#[test]
fn the_second_newest_manifest_that_holds_is_a_hit() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(b, dir.path());
        let id = traced(Role::Author);
        end_with(&mut s, "xj0", &id, 200, one("f1", "a1"));
        end_with(&mut s, "xj1", &id, 210, one("f1", "a1"));
        end_with(&mut s, "xj2", &id, 220, one("f1", "zz"));
        let hit = s.manifest_hit(&id.digest(), "a", "f1", &files("a1", "b1"), 4);
        assert_eq!(hit, Some(("xj1".to_string(), 210)));
        // another fixed part has no row
        assert_eq!(
            s.manifest_hit(&id.digest(), "a", "f2", &files("a1", "b1"), 4),
            None
        );
    })
    .unwrap();
}

// [D] pure (a file): the lookup reads at most `keep` rows, newest first: an older row that would hold is not tried
#[test]
fn no_more_than_manifests_per_key_rows_are_tried() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(b, dir.path());
        let id = traced(Role::Author);
        end_with(&mut s, "xj0", &id, 200, one("f1", "a1"));
        end_with(&mut s, "xj1", &id, 210, one("f1", "zz"));
        end_with(&mut s, "xj2", &id, 220, one("f1", "zz"));
        let f = files("a1", "b1");
        assert_eq!(s.manifest_hit(&id.digest(), "a", "f1", &f, 2), None);
        assert_eq!(
            s.manifest_hit(&id.digest(), "a", "f1", &f, 3),
            Some(("xj0".to_string(), 200))
        );
    })
    .unwrap();
}

// [D] pure (a file): a complete recording stores its manifest with its test count, and no declared pass
#[test]
fn a_complete_recording_stores_a_manifest_and_no_declared_pass() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(b, dir.path());
        let id = traced(Role::Author);
        end_with(&mut s, "xj0", &id, 200, one("f1", "a1"));
        assert_eq!(count(&s, "job_unit_manifest"), 1);
        assert_eq!(count(&s, "job_unit_pass"), 0, "the manifest is the pass");
        assert_eq!(count(&s, "job_unit_reads"), 1);
        let tests: i64 = s.read_sync(|c| {
            c.query_row("select tests from job_unit_manifest", [], |r| r.get(0))
                .unwrap()
        });
        assert_eq!(tests, 3);
    })
    .unwrap();
}

// [D] pure (a file): a unit with a loss has no manifest and no pass; its reads row names the loss with its path
#[test]
fn an_incomplete_recording_writes_no_record() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(b, dir.path());
        let id = traced(Role::Author);
        let loss = Loss {
            reason: LossReason::Escape,
            path: Some("/etc/x".into()),
        };
        let rec = RecordedEvidence {
            keep: 4,
            reports: vec![(
                "a".into(),
                UnitReport {
                    losses: vec![loss.clone()],
                    ..UnitReport::default()
                },
            )],
            ..RecordedEvidence::default()
        };
        end_with(&mut s, "xj0", &id, 200, rec);
        assert_eq!(count(&s, "job_unit_manifest"), 0);
        assert_eq!(count(&s, "job_unit_pass"), 0);
        let body: String = s.read_sync(|c| {
            c.query_row("select body from job_unit_reads", [], |r| r.get(0))
                .unwrap()
        });
        let got: UnitReport = serde_json::from_str(&body).unwrap();
        assert_eq!(got.losses, [loss]);
        assert!(!got.recorded);
    })
    .unwrap();
}

// [D] pure (a file): a traced stage is not green on declared passes: its units need a manifest under the facts of a runner
#[test]
fn a_traced_stage_ignores_a_declared_pass() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(b, dir.path());
        let id = traced(Role::Gate);
        let f = files("a1", "b1");
        // declared passes at the declared keys, as an untraced stage would have them
        ran(
            &mut s,
            "xj0",
            &id,
            "t1",
            &f,
            (Verdict::Pass, true, true),
            200,
        );
        let missing = s.green_at(&id, "t1", &f, 300, None, &[kernel("k1")]);
        assert_eq!(missing, Some(vec!["a".to_string(), "b".to_string()]));
    })
    .unwrap();
}

/// A job of unit `a` and `b`: its manifests at the fixed part of kernel K, each reading its own unit's file.
fn both(id: &StageId, k: &str) -> RecordedEvidence {
    let fixed = id.fixed_part(&kernel(k)).unwrap();
    let m = |unit: &str, path: &str, blob: &str| UnitManifest {
        unit: unit.into(),
        fixed: fixed.clone(),
        entries: vec![Entry::File {
            path: path.into(),
            mode: 0o100644,
            blob: blob.into(),
        }],
        needs: vec![],
        tests: 2,
    };
    RecordedEvidence {
        keep: 4,
        manifests: vec![
            m("a", "crates/a/lib.rs", "a1"),
            m("b", "crates/b/lib.rs", "b1"),
        ],
        reports: vec![report("a"), report("b")],
        ..RecordedEvidence::default()
    }
}

// [D] pure (a file): `jobs green` takes the manifests that hold under the facts of any of the user's runners
#[test]
fn green_needs_a_manifest_at_the_facts_of_a_runner() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(b, dir.path());
        let id = traced(Role::Gate);
        let f = files("a1", "b1");
        end_with(&mut s, "xj0", &id, 200, both(&id, "k1"));
        let a = vec!["a".to_string(), "b".to_string()];
        assert_eq!(
            s.green_at(&id, "t1", &f, 300, None, &[kernel("k2")]),
            Some(a)
        );
        assert_eq!(
            s.green_at(&id, "t1", &f, 300, None, &[kernel("k2"), kernel("k1")]),
            Some(vec![])
        );
        // a changed file misses
        assert_eq!(
            s.green_at(&id, "t1", &files("a2", "b1"), 300, None, &[kernel("k1")]),
            Some(vec!["a".to_string()])
        );
    })
    .unwrap();
}

// [D] pure (a file): with no runner's facts known, no traced unit is green
#[test]
fn green_without_runner_facts_is_not_green() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(b, dir.path());
        let id = traced(Role::Gate);
        let f = files("a1", "b1");
        end_with(&mut s, "xj0", &id, 200, both(&id, "k1"));
        assert_eq!(
            s.green_at(&id, "t1", &f, 300, None, &[]),
            Some(vec!["a".to_string(), "b".to_string()])
        );
    })
    .unwrap();
}

// [D] pure (a file): a reuse of a traced stage is every unit's manifest; the newest `(job, at)` answers
#[test]
fn reuse_of_a_traced_stage_takes_its_manifests() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(b, dir.path());
        let id = traced(Role::Author);
        let f = files("a1", "b1");
        end_with(&mut s, "xj0", &id, 200, both(&id, "k1"));
        end_with(&mut s, "xj1", &id, 210, both(&id, "k1"));
        let got = s.reuse_at(&id, "t1", &f, &[kernel("k1")]);
        assert_eq!(got, Some(("xj1".to_string(), 210)));
        assert_eq!(s.reuse_at(&id, "t1", &f, &[kernel("k2")]), None);
        assert_eq!(
            s.reuse_at(&id, "t1", &files("a1", "b2"), &[kernel("k1")]),
            None
        );
    })
    .unwrap();
}

/// The report of a unit that can never be recorded and has the whole-tree pass.
fn tree_pass(unit: &str) -> (String, UnitReport) {
    (
        unit.into(),
        UnitReport {
            losses: vec![Loss {
                reason: LossReason::ForeignView,
                path: None,
            }],
            tree_pass: true,
            ..UnitReport::default()
        },
    )
}

// [D] pure (a file): a traced unit that can never be recorded is green when it ran and passed at exactly this tree: the
// pass is keyed by the whole tree id, with no manifest and no runner facts
#[test]
fn green_passes_when_a_unit_is_never_recordable_but_ran_and_passed_at_this_tree() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(b, dir.path());
        let id = traced(Role::Gate);
        let f = files("a1", "b1");
        let rec = RecordedEvidence {
            keep: 4,
            tree: "t1".into(),
            tree_passes: vec![("a".into(), 3)],
            reports: vec![tree_pass("a")],
            ..RecordedEvidence::default()
        };
        end_with(&mut s, "xj0", &id, 200, rec);
        assert_eq!(count(&s, "job_unit_manifest"), 0);
        // `a` is green with no facts of any runner; `b` never ran
        assert_eq!(
            s.green_at(&id, "t1", &f, 300, None, &[]),
            Some(vec!["b".to_string()])
        );
        // a reuse of the whole stage needs every unit: `b` has no record
        assert_eq!(s.reuse_at(&id, "t1", &f, &[]), None);
    })
    .unwrap();
}

// [D] pure (a file): `jobs green` names the rule that made a unit green: a unit with a manifest is green by it, a unit
// that can never be recorded by the whole-tree pass
#[test]
fn the_rule_that_made_a_unit_green_is_named() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(b, dir.path());
        let id = traced(Role::Gate);
        let f = files("a1", "b1");
        let fixed = id.fixed_part(&kernel("k1")).unwrap();
        let rec = RecordedEvidence {
            keep: 4,
            tree: "t1".into(),
            manifests: vec![UnitManifest {
                entries: vec![Entry::File {
                    path: "crates/b/lib.rs".into(),
                    mode: 0o100644,
                    blob: "b1".into(),
                }],
                ..manifest("b", &fixed, "b1", vec![])
            }],
            tree_passes: vec![("a".into(), 3)],
            reports: vec![tree_pass("a"), report("b")],
            ..RecordedEvidence::default()
        };
        end_with(&mut s, "xj0", &id, 200, rec);
        let facts = [kernel("k1")];
        assert_eq!(s.green_at(&id, "t1", &f, 300, None, &facts), Some(vec![]));
        assert_eq!(s.green_by_tree(&id, "t1", &f, &facts), ["a"]);
        // a tree that has no pass of `a`: nothing is green by the tree rule
        assert!(s.green_by_tree(&id, "t2", &f, &facts).is_empty());
    })
    .unwrap();
}

// [D] pure: the hub log names a traced stage whose passed units have no reads at all, with the stage and the reason (the
// log is read on this thread: `warn_silent` is the one place that writes the line)
#[test]
fn a_silent_traced_stage_is_named_in_the_hub_log() {
    let log = annall::daily::capture();
    let rec = RecordedEvidence {
        stage: Some(StageStats {
            stage: "nextest".into(),
            outcome: "complete".into(),
            passed: 2,
            unread: 2,
            ..StageStats::default()
        }),
        ..RecordedEvidence::default()
    };
    warn_silent("xj0", &rec);
    let text = String::from_utf8(saman::lock(&log).clone()).unwrap();
    assert!(text.contains("nextest"), "{text}");
    assert!(text.contains("no reads"), "{text}");
    // a stage with nothing passed says nothing
    saman::lock(&log).clear();
    let quiet = RecordedEvidence {
        stage: Some(StageStats {
            stage: "nextest".into(),
            outcome: "complete".into(),
            ..StageStats::default()
        }),
        ..RecordedEvidence::default()
    };
    warn_silent("xj1", &quiet);
    assert!(saman::lock(&log).is_empty());
}

// [D] pure (a file): a unit with a loss that a later run can lift (not a foreign view) gets no tree pass in the store: an
// evidence that names none writes none
#[test]
fn a_unit_with_no_tree_pass_in_its_evidence_is_not_green_by_the_tree() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(b, dir.path());
        let id = traced(Role::Gate);
        let f = files("a1", "b1");
        let rec = RecordedEvidence {
            keep: 4,
            tree: "t1".into(),
            reports: vec![(
                "a".into(),
                UnitReport {
                    losses: vec![Loss {
                        reason: LossReason::Network,
                        path: None,
                    }],
                    ..UnitReport::default()
                },
            )],
            ..RecordedEvidence::default()
        };
        end_with(&mut s, "xj0", &id, 200, rec);
        assert_eq!(
            s.green_at(&id, "t1", &f, 300, None, &[]),
            Some(vec!["a".to_string(), "b".to_string()])
        );
        assert!(s.green_by_tree(&id, "t1", &f, &[]).is_empty());
    })
    .unwrap();
}

// [D] pure (a file): only the newest manifests of one `(stage, unit, fixed)` stay; another fixed part keeps its own rows
#[test]
fn only_the_newest_manifests_per_key_stay() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(b, dir.path());
        let id = traced(Role::Author);
        for n in 0..5u64 {
            end_with(&mut s, &format!("xj{n}"), &id, 200 + n, one("f1", "a1"));
        }
        assert_eq!(count(&s, "job_unit_manifest"), 4);
        let jobs: Vec<String> = s.read_sync(|c| {
            let mut st = c
                .prepare("select job from job_unit_manifest order by at")
                .unwrap();
            st.query_map([], |r| r.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        });
        assert_eq!(jobs, ["xj1", "xj2", "xj3", "xj4"], "the oldest is gone");
        end_with(&mut s, "xj5", &id, 300, one("f2", "a1"));
        assert_eq!(count(&s, "job_unit_manifest"), 5);
    })
    .unwrap();
}

// [D] pure (a file): a compile unit that did not run in this job takes the verdict stored at its (hash, digest): a trusted
// one lets the manifest in, none leaves it out and the unit's report says why
#[test]
fn a_not_run_compile_takes_the_stored_verdict() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(b, dir.path());
        let id = traced(Role::Author);
        let needs = vec![("h1".to_string(), "d1".to_string())];
        let waiting = RecordedEvidence {
            keep: 4,
            manifests: vec![manifest("a", "f1", "a1", needs)],
            reports: vec![report("a")],
            ..RecordedEvidence::default()
        };
        end_with(&mut s, "xj0", &id, 200, waiting.clone());
        assert_eq!(count(&s, "job_unit_manifest"), 0);
        let body: String = s.read_sync(|c| {
            c.query_row("select body from job_unit_reads", [], |r| r.get(0))
                .unwrap()
        });
        let got: UnitReport = serde_json::from_str(&body).unwrap();
        assert_eq!(got.losses[0].reason, LossReason::UnauditedCompile);
        assert!(!got.recorded);
        let ran = RecordedEvidence {
            keep: 4,
            verdicts: vec![("h1".into(), "d1".into(), Audit::Trusted)],
            ..RecordedEvidence::default()
        };
        end_with(&mut s, "xj1", &id, 210, ran);
        end_with(&mut s, "xj2", &id, 220, waiting);
        assert_eq!(count(&s, "job_unit_manifest"), 1);
    })
    .unwrap();
}

// [D] pure (a file, F3): a trusted verdict never replaces an untrusted one at the same (hash, digest): one run that read a
// file the compile does not list is enough to keep its dependants unrecorded, whatever a later job saw
#[test]
fn a_trusted_verdict_never_replaces_an_untrusted_one_at_one_key() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(b, dir.path());
        let id = traced(Role::Author);
        let verdict = |v: Audit| RecordedEvidence {
            keep: 4,
            verdicts: vec![("h1".into(), "d1".into(), v)],
            ..RecordedEvidence::default()
        };
        end_with(
            &mut s,
            "xj0",
            &id,
            200,
            verdict(Audit::Untrusted {
                path: "secret.txt".into(),
            }),
        );
        end_with(&mut s, "xj1", &id, 210, verdict(Audit::Trusted));
        let waiting = RecordedEvidence {
            keep: 4,
            manifests: vec![manifest(
                "a",
                "f1",
                "a1",
                vec![("h1".to_string(), "d1".to_string())],
            )],
            reports: vec![report("a")],
            ..RecordedEvidence::default()
        };
        end_with(&mut s, "xj2", &id, 220, waiting);
        assert_eq!(count(&s, "job_unit_manifest"), 0);
    })
    .unwrap();
}

// [D] pure (a file): the same end applied twice leaves one row: the second is refused, and a row is replaced, not added
#[test]
fn a_restart_between_end_and_record_keeps_one_row() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(b, dir.path());
        let id = traced(Role::Author);
        let rec = RecordedEvidence {
            stage: Some(StageStats::default()),
            ..one("f1", "a1")
        };
        end_with(&mut s, "xj0", &id, 200, rec.clone());
        let again = Evidence {
            recorded: rec,
            ..Evidence::default()
        };
        assert!(
            s.apply_ended("xj0", Verdict::Pass, &again, None, &ctx(300))
                .is_err()
        );
        assert_eq!(count(&s, "job_unit_manifest"), 1);
        assert_eq!(
            count(&s, "job_unit_reads"),
            2,
            "the unit's row and the stage's own"
        );
    })
    .unwrap();
}

// [D] pure (a file): the lookup that the hub made at `units` is kept with the plan, so a restart between the plan and the
// end records under the same fixed part
#[test]
fn a_restart_between_units_plan_and_the_end_records_with_the_stored_lookup() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let id = traced(Role::Author);
        {
            let mut s = store(b, dir.path());
            let mut j = job("xj0", &[]);
            j.stage = Some(StageRef {
                digest: id.digest(),
                tree: "t1".into(),
            });
            s.submit(j, &ctx(200)).unwrap();
            s.apply("xj0", placed(Site::Local, 1, 200), &ctx(200))
                .unwrap();
            let plan = Listed {
                units: units(),
                fixed: Some("f9".into()),
                ..Listed::default()
            };
            s.put_plan("xj0", &plan).unwrap();
        }
        let mut s = reload(b, dir.path());
        let plan = s.plan_of("xj0").expect("the plan survives the restart");
        let fixed = plan.fixed.expect("with its lookup");
        assert_eq!(fixed, "f9");
        let ev = Evidence {
            recorded: one(&fixed, "a1"),
            ..Evidence::default()
        };
        s.apply_ended("xj0", Verdict::Pass, &ev, None, &ctx(210))
            .unwrap();
        let rows: Vec<String> = s.read_sync(|c| {
            let mut st = c.prepare("select fixed from job_unit_manifest").unwrap();
            st.query_map([], |r| r.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        });
        assert_eq!(rows, ["f9"]);
    })
    .unwrap();
}

// [D] pure (a file): the job store's file has the three tables of the recording (the migration from the older file is the
// schema's own tests: `migrated_equals_fresh_from_every_dump`)
#[test]
fn the_file_has_the_three_recorded_tables() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let s = store(b, dir.path());
        for table in ["job_unit_manifest", "job_unit_reads", "job_compile_verdict"] {
            assert_eq!(count(&s, table), 0, "{table} exists and is empty");
        }
        let has_tests: i64 = s.read_sync(|c| {
            c.query_row(
                "select count(*) from pragma_table_info('job_unit_manifest') where name = 'tests'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        });
        assert_eq!(has_tests, 1);
    })
    .unwrap();
}

// ---- the property: a recorded pass is found exactly where it was recorded ---------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum How {
    Complete,
    Incomplete,
    Untraced,
}

#[derive(Clone, Debug)]
enum Op {
    /// A job ends: unit U (0 `a`, 1 `b`) ran at tree T with the facts that it measured (kernel M) after a lookup at
    /// kernel L; its recording is HOW and the unit PASSED or not.
    End {
        unit: u8,
        tree: u8,
        measured: u8,
        lookup: u8,
        how: How,
        passed: bool,
    },
    SetKeep(usize),
    Restart,
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        (
            0u8..2,
            0u8..2,
            0u8..2,
            0u8..2,
            prop_oneof![
                Just(How::Complete),
                Just(How::Incomplete),
                Just(How::Untraced)
            ],
            any::<bool>()
        )
            .prop_map(|(unit, tree, measured, lookup, how, passed)| Op::End {
                unit,
                tree,
                measured,
                lookup,
                how,
                passed
            }),
        (1usize..=4).prop_map(Op::SetKeep),
        Just(Op::Restart),
    ]
}

fn tree(t: u8) -> Vec<TreeFile> {
    if t == 0 {
        files("a1", "b1")
    } else {
        files("a2", "b2")
    }
}

fn recording_of(unit: &str, how: How, measured: u8) -> Recorded {
    let path = format!("crates/{unit}/lib.rs");
    Recorded {
        outcome: match how {
            How::Complete => Outcome::Complete,
            How::Incomplete => Outcome::Incomplete(vec![Loss {
                reason: LossReason::Escape,
                path: None,
            }]),
            How::Untraced => Outcome::Untraced(forseti::recorded::NoTraceReason::NoAccess),
        },
        stage_wide: vec![],
        units: BTreeMap::from([(
            unit.to_string(),
            UnitReads {
                reads: vec![Read {
                    path,
                    kind: ReadKind::Content,
                }],
                ..UnitReads::default()
            },
        )]),
        compile: BTreeMap::new(),
        facts: kernel(&format!("k{measured}")),
        counts: BTreeMap::new(),
        aborted: 0,
        answer_ns: vec![],
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]
    // [D] property (the State rule): over random ends, edits of the keep, and restarts: (a) a lookup at `(tree, facts)` hits
    // only where a stored manifest of `(unit, fixed(facts))` holds at that tree; (b) a row came only from an end that
    // passed, was complete and measured the facts of its lookup; (c) the rows of one key are at most the keep of its last
    // end; (d) such an end is a hit at once at its own tree and facts; (e) a restart changes no answer
    #[test]
    fn recorded_pass_lifecycle(ops in proptest::collection::vec(op(), 1..14)) {
        let dir = tempfile::tempdir().unwrap();
        let mut s = opened(dir.path());
        let id = traced(Role::Author);
        // the model: for each (unit, kernel) the trees of its manifests, newest first
        let mut model: BTreeMap<(u8, u8), Vec<u8>> = BTreeMap::new();
        let mut keep = 4usize;
        let mut n = 0u32;
        let mut now = 1_000u64;
        for op in ops {
            match op {
                Op::SetKeep(k) => keep = k,
                Op::Restart => {
                    let before = answers(&s, &id);
                    s = reopened(dir.path());
                    prop_assert_eq!(answers(&s, &id), before, "(e)");
                }
                Op::End { unit, tree: t, measured, lookup, how, passed } => {
                    n += 1;
                    now += 10;
                    let name = if unit == 0 { "a" } else { "b" };
                    let rec = recording_of(name, how, measured);
                    let lookup_fixed = id.fixed_part(&kernel(&format!("k{lookup}"))).unwrap();
                    let list = if passed { vec![(name.to_string(), 1u32)] } else { vec![] };
                    let ev = crate::runners::job::recorded::of(
                        &rec, &id, &tree(t), &list, Some(&lookup_fixed), keep,
                    );
                    end_with(&mut s, &format!("xj{n}"), &id, now, ev);
                    if passed && how == How::Complete && measured == lookup {
                        let rows = model.entry((unit, measured)).or_default();
                        rows.insert(0, t);
                        rows.truncate(keep);
                        // (d)
                        let hit = s.manifest_hit(
                            &id.digest(), name,
                            &id.fixed_part(&kernel(&format!("k{measured}"))).unwrap(),
                            &tree(t), 4,
                        );
                        prop_assert!(hit.is_some(), "(d)");
                    }
                }
            }
            // (a), (b) and (c)
            for unit in 0u8..2 {
                for k in 0u8..2 {
                    let name = if unit == 0 { "a" } else { "b" };
                    let fixed = id.fixed_part(&kernel(&format!("k{k}"))).unwrap();
                    let stored = model.get(&(unit, k)).cloned().unwrap_or_default();
                    for t in 0u8..2 {
                        let hit = s.manifest_hit(&id.digest(), name, &fixed, &tree(t), 4).is_some();
                        prop_assert_eq!(hit, stored.contains(&t), "(a) {} k{} t{}", name, k, t);
                    }
                    let rows: i64 = {
                        let (d, u, f) = (id.digest(), name.to_string(), fixed.clone());
                        s.read_sync(move |c| {
                            c.query_row(
                                "select count(*) from job_unit_manifest where stage = ?1 and unit = ?2 and fixed = ?3",
                                [&d, &u, &f],
                                |r| r.get(0),
                            )
                            .unwrap()
                        })
                    };
                    prop_assert_eq!(rows as usize, stored.len(), "(b) and (c)");
                }
            }
        }
    }
}

/// Every answer of the lookup: unit, kernel, tree.
fn answers(s: &Store, id: &StageId) -> Vec<Option<(String, u64)>> {
    let mut out = vec![];
    for name in ["a", "b"] {
        for k in 0u8..2 {
            let fixed = id.fixed_part(&kernel(&format!("k{k}"))).unwrap();
            for t in 0u8..2 {
                out.push(s.manifest_hit(&id.digest(), name, &fixed, &tree(t), 4));
            }
        }
    }
    out
}
