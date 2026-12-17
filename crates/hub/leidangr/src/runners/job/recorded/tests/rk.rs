//! Recorded keys, phase 1: what a recording makes of a job's passed units.

use std::collections::BTreeMap;

use forseti::passkey::TreeFile;
use forseti::recorded::{CompileUnit, Outcome, Read, ReadKind, Recorded, UnitReads, Verdict};
use forseti::stage::{KeyCfg, StageId};

use super::super::*;

fn id() -> StageId {
    StageId {
        project: "p".into(),
        stage: "nextest".into(),
        entry_hash: "e".into(),
        arch: "x86_64".into(),
        key: KeyCfg {
            lists: true,
            key_ignore: vec!["test/**".into()],
            ..KeyCfg::default()
        },
        ..StageId::default()
    }
}

fn units() -> Vec<UnitDef> {
    // two units: a stage with one unit is keyed as the whole project
    vec![
        UnitDef {
            name: "a".into(),
            dir: "crates/a".into(),
            deps: vec![],
        },
        UnitDef {
            name: "b".into(),
            dir: "crates/b".into(),
            deps: vec![],
        },
    ]
}

fn files() -> Vec<TreeFile> {
    vec![
        TreeFile::new("crates/a/lib.rs", 0o100644, "a1"),
        TreeFile::new("test/data/x", 0o100644, "x1"),
        TreeFile::new("dep.rs", 0o100644, "d1"),
    ]
}

fn read(path: &str) -> Read {
    Read {
        path: path.into(),
        kind: ReadKind::Content,
    }
}

fn recording(reads: &[&str], compile: &[(&str, Verdict)]) -> Recorded {
    Recorded {
        outcome: Outcome::Complete,
        stage_wide: vec![],
        units: BTreeMap::from([(
            "a".to_string(),
            UnitReads {
                reads: reads.iter().map(|p| read(p)).collect(),
                compile: compile.iter().map(|(h, _)| h.to_string()).collect(),
                ..UnitReads::default()
            },
        )]),
        compile: compile
            .iter()
            .map(|(h, v)| {
                (
                    h.to_string(),
                    CompileUnit {
                        lines: vec!["dep.rs".into()],
                        verdict: v.clone(),
                        env: vec![],
                    },
                )
            })
            .collect(),
        facts: BTreeMap::new(),
        counts: BTreeMap::new(),
        aborted: 0,
        answer_ns: vec![],
    }
}

fn of_rec(rec: &Recorded) -> RecordedEvidence {
    of(rec, &id(), &units(), &files(), &["a".to_string()], 4)
}

// [D] pure: a unit that reads a file its key ignores gets it in `outside`
#[test]
fn the_comparison_lists_reads_outside_the_declared_key() {
    let ev = of_rec(&recording(&["crates/a/lib.rs", "test/data/x"], &[]));
    let (unit, c) = &ev.compares[0];
    assert_eq!(unit, "a");
    assert_eq!(c.outside, ["test/data/x"]);
    assert_eq!(ev.manifests.len(), 1, "a complete recording has a manifest");
}

// [D] pure: an untrusted compile unit in the closure leaves the manifest out and names the path
#[test]
fn an_untrusted_compile_in_the_closure_stores_no_manifest() {
    let rec = recording(
        &["crates/a/lib.rs"],
        &[(
            "h1",
            Verdict::Untrusted {
                path: "dep.rs".into(),
            },
        )],
    );
    let ev = of_rec(&rec);
    assert!(ev.manifests.is_empty());
    let c = &ev.compares[0].1;
    assert_eq!(c.losses[0].reason, LossReason::UnauditedCompile);
    assert_eq!(c.losses[0].path.as_deref(), Some("dep.rs"));
    assert_eq!(ev.verdicts.len(), 1, "the verdict itself is kept");
}

// [D] pure: a compile unit that did not run waits on the stored verdict at its (hash, digest)
#[test]
fn a_not_run_compile_waits_on_its_digest() {
    let ev = of_rec(&recording(&["crates/a/lib.rs"], &[("h1", Verdict::NotRun)]));
    assert_eq!(ev.manifests[0].needs.len(), 1);
    assert_eq!(ev.manifests[0].needs[0].0, "h1");
    assert!(
        ev.verdicts.is_empty(),
        "a compile that did not run has no new verdict"
    );
    // a change of a listed file is another digest
    let mut other = files();
    other[2].blob = "d2".into();
    let rec = recording(&["crates/a/lib.rs"], &[("h1", Verdict::NotRun)]);
    let ev2 = of(&rec, &id(), &units(), &other, &["a".to_string()], 4);
    assert_ne!(ev.manifests[0].needs[0].1, ev2.manifests[0].needs[0].1);
}

// [D] pure: a recording of a stage that was not traced stores its stage row and nothing else
#[test]
fn an_untraced_stage_has_only_its_stage_row() {
    let mut rec = recording(&["crates/a/lib.rs"], &[]);
    rec.outcome = Outcome::Untraced(forseti::recorded::NoTraceReason::ListingMismatch);
    let ev = of_rec(&rec);
    assert!(ev.manifests.is_empty() && ev.compares.is_empty());
    assert!(ev.stage.unwrap().outcome.contains("ListingMismatch"));
}
