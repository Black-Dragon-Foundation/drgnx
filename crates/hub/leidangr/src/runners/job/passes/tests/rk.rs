//! Recorded keys, phase 1: what a job's end writes of its recording, in the one transaction that ends the job.

use forseti::recorded::{Comparison, Entry, Loss, LossReason, Verdict as Audit};

use super::*;
use crate::runners::job::recorded::{RecordedEvidence, StageStats, UnitManifest};

fn manifest(unit: &str, fixed: &str, needs: Vec<(String, String)>) -> UnitManifest {
    UnitManifest {
        unit: unit.into(),
        fixed: fixed.into(),
        entries: vec![Entry::File {
            path: "crates/a/lib.rs".into(),
            mode: 0o100644,
            blob: "a1".into(),
        }],
        needs,
    }
}

/// Job J of STAGE ID at tree T1 ends passed at NOW with unit `a` passed and the recording REC.
fn end_with(s: &mut Store, j: &str, id: &StageId, now: u64, rec: RecordedEvidence) {
    let mut job = job(j, &[]);
    job.stage = Some(StageRef {
        digest: id.digest(),
        tree: "t1".into(),
    });
    s.submit(job, &ctx(now)).unwrap();
    s.apply(j, placed(Site::Local, 1, now), &ctx(now)).unwrap();
    s.put_listing(j, &units()).unwrap();
    let keys = id.unit_keys(&units(), &files("a1", "b1"));
    let ev = Evidence {
        units: vec![UnitResult {
            unit: "a".into(),
            key: keys["a"].clone(),
            passed: true,
            tests: 1,
        }],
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

fn cmp(unit: &str) -> (String, Comparison) {
    (unit.into(), Comparison::default())
}

// [D] pure (a file): a complete recording stores its manifest in the transaction that ends the job, beside the pass
#[test]
fn a_complete_recording_stores_a_manifest_with_the_pass() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(b, dir.path());
        let id = stage(Role::Author);
        let rec = RecordedEvidence {
            keep: 4,
            manifests: vec![manifest("a", "f1", vec![])],
            compares: vec![cmp("a")],
            ..RecordedEvidence::default()
        };
        end_with(&mut s, "xj0", &id, 200, rec);
        let keys = id.unit_keys(&units(), &files("a1", "b1"));
        assert!(s.pass(&id.digest(), "a", &keys["a"]).is_some());
        assert_eq!(count(&s, "job_unit_manifest"), 1);
        assert_eq!(count(&s, "job_unit_compare"), 1);
    })
    .unwrap();
}

// [D] pure (a file): an incomplete recording makes no manifest and leaves the declared pass; its comparison names the loss
#[test]
fn an_incomplete_recording_keeps_the_declared_pass() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(b, dir.path());
        let id = stage(Role::Author);
        let loss = Loss {
            reason: LossReason::Escape,
            path: Some("/etc/x".into()),
        };
        let rec = RecordedEvidence {
            keep: 4,
            compares: vec![(
                "a".into(),
                Comparison {
                    losses: vec![loss.clone()],
                    ..Comparison::default()
                },
            )],
            ..RecordedEvidence::default()
        };
        end_with(&mut s, "xj0", &id, 200, rec);
        let keys = id.unit_keys(&units(), &files("a1", "b1"));
        assert!(
            s.pass(&id.digest(), "a", &keys["a"]).is_some(),
            "the declared pass stays"
        );
        assert_eq!(count(&s, "job_unit_manifest"), 0);
        let body: String = s.read_sync(|c| {
            c.query_row("select body from job_unit_compare", [], |r| r.get(0))
                .unwrap()
        });
        let got: Comparison = serde_json::from_str(&body).unwrap();
        assert_eq!(got.losses, [loss]);
    })
    .unwrap();
}

// [D] pure (a file): one `(stage, unit, fixed)` keeps the newest `keep` manifests; the older rows go in the same transaction
#[test]
fn only_the_newest_manifests_per_key_stay() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(b, dir.path());
        let id = stage(Role::Author);
        for n in 0..5u64 {
            let rec = RecordedEvidence {
                keep: 4,
                manifests: vec![manifest("a", "f1", vec![])],
                compares: vec![cmp("a")],
                ..RecordedEvidence::default()
            };
            end_with(&mut s, &format!("xj{n}"), &id, 200 + n, rec);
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
        // another fixed part keeps its own rows
        let other = RecordedEvidence {
            keep: 4,
            manifests: vec![manifest("a", "f2", vec![])],
            ..RecordedEvidence::default()
        };
        end_with(&mut s, "xj5", &id, 300, other);
        assert_eq!(count(&s, "job_unit_manifest"), 5);
    })
    .unwrap();
}

// [D] pure (a file): a compile unit that did not run in this job takes the verdict stored at its (hash, digest): a trusted
// one lets the manifest in, none leaves it out and the comparison says why
#[test]
fn a_not_run_compile_takes_the_stored_verdict() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(b, dir.path());
        let id = stage(Role::Author);
        let needs = vec![("h1".to_string(), "d1".to_string())];
        // no verdict is stored yet: no manifest, and the unit's comparison holds the unaudited compile
        let waiting = RecordedEvidence {
            keep: 4,
            manifests: vec![manifest("a", "f1", needs.clone())],
            compares: vec![cmp("a")],
            ..RecordedEvidence::default()
        };
        end_with(&mut s, "xj0", &id, 200, waiting.clone());
        assert_eq!(count(&s, "job_unit_manifest"), 0);
        let body: String = s.read_sync(|c| {
            c.query_row("select body from job_unit_compare", [], |r| r.get(0))
                .unwrap()
        });
        let got: Comparison = serde_json::from_str(&body).unwrap();
        assert_eq!(got.losses[0].reason, LossReason::UnauditedCompile);
        // a job that ran the compile stores its verdict; the next one that did not run it takes it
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

// [D] pure (a file): the same end applied twice leaves one row: the second is refused, and a row is replaced, not added
#[test]
fn a_restart_between_end_and_record_keeps_one_row() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(b, dir.path());
        let id = stage(Role::Author);
        let rec = RecordedEvidence {
            keep: 4,
            manifests: vec![manifest("a", "f1", vec![])],
            stage: Some(StageStats::default()),
            ..RecordedEvidence::default()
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
        assert_eq!(count(&s, "job_unit_compare"), 1, "the stage's own row");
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
        for table in [
            "job_unit_manifest",
            "job_unit_compare",
            "job_compile_verdict",
        ] {
            assert_eq!(count(&s, table), 0, "{table} exists and is empty");
        }
    })
    .unwrap();
}
