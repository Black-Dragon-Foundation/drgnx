//! Recorded keys: what a recording makes of a job's passed units, and the line that says which units have no record.

use std::collections::BTreeMap;

use forseti::passkey::TreeFile;
use forseti::recorded::{
    CompileUnit, Fact, Loss, LossReason, Outcome, Read, ReadKind, Recorded, UnitReads, UnitReport,
    Verdict,
};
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
            ..KeyCfg::default()
        },
        recorded: Some(vec![Fact::Kernel]),
        ..StageId::default()
    }
}

fn files() -> Vec<TreeFile> {
    vec![
        TreeFile::new("crates/a/lib.rs", 0o100644, "a1"),
        TreeFile::new("crates/b/lib.rs", 0o100644, "b1"),
        TreeFile::new("dep.rs", 0o100644, "d1"),
    ]
}

fn read(path: &str) -> Read {
    Read {
        path: path.into(),
        kind: ReadKind::Content,
    }
}

fn kernel(k: &str) -> BTreeMap<String, String> {
    BTreeMap::from([("kernel".to_string(), k.to_string())])
}

/// A recording of the units `a` and `b`, each reading its own file (and the compile units COMPILE, with the lines of
/// `dep.rs`), at the kernel K.
fn recording(k: &str, compile: &[(&str, Verdict)]) -> Recorded {
    let unit = |p: &str| UnitReads {
        reads: vec![read(p)],
        compile: compile.iter().map(|(h, _)| h.to_string()).collect(),
        ..UnitReads::default()
    };
    Recorded {
        outcome: Outcome::Complete,
        stage_wide: vec![],
        units: BTreeMap::from([
            ("a".to_string(), unit("crates/a/lib.rs")),
            ("b".to_string(), unit("crates/b/lib.rs")),
        ]),
        compile: compile
            .iter()
            .map(|(h, v)| {
                (
                    h.to_string(),
                    CompileUnit {
                        lines: vec!["dep.rs".into()],
                        verdict: v.clone(),
                    },
                )
            })
            .collect(),
        facts: kernel(k),
        counts: BTreeMap::new(),
        aborted: 0,
        answer_ns: vec![],
    }
}

fn passed() -> Vec<(String, u32)> {
    vec![("a".to_string(), 3), ("b".to_string(), 5)]
}

fn lookup(k: &str) -> String {
    id().fixed_part(&kernel(k)).unwrap()
}

// [D] pure: the lookup before the job and the record after it compute one fixed part: the manifest is stored under the key
// that the next lookup asks for
#[test]
fn the_lookup_and_the_record_compute_one_fixed_part() {
    let rec = recording("7.3.6", &[]);
    let l = lookup("7.3.6");
    let ev = of(&rec, &id(), &files(), &passed(), Some(&l), 4);
    assert!(!ev.facts_changed);
    assert_eq!(ev.manifests.len(), 2);
    assert!(ev.manifests.iter().all(|m| m.fixed == l));
    assert_eq!(
        ev.manifests.iter().map(|m| m.tests).collect::<Vec<_>>(),
        [3, 5]
    );
    assert!(ev.reports.iter().all(|(_, r)| r.recorded && r.entries > 0));
}

// [D] pure: key facts that changed during the job write no record, say why in each unit's report, and ask for a new probe
#[test]
fn facts_that_changed_during_the_job_write_no_record() {
    let rec = recording("7.4.0", &[]);
    let l = lookup("7.3.6");
    let ev = of(&rec, &id(), &files(), &passed(), Some(&l), 4);
    assert!(ev.manifests.is_empty());
    assert!(ev.facts_changed);
    assert_eq!(ev.reports.len(), 2);
    for (_, r) in &ev.reports {
        assert!(!r.recorded);
        assert!(
            r.losses
                .iter()
                .any(|l| l.reason == LossReason::FactsChanged)
        );
    }
}

// [D] pure: a job that had no lookup (no key facts were known) records at the facts that it measured
#[test]
fn a_job_without_a_lookup_records_at_the_measured_facts() {
    let rec = recording("7.3.6", &[]);
    let ev = of(&rec, &id(), &files(), &passed(), None, 4);
    assert!(!ev.facts_changed);
    assert_eq!(ev.manifests.len(), 2);
    assert_eq!(ev.manifests[0].fixed, lookup("7.3.6"));
}

// [D] pure: a record at one kernel is not the record at another: the lookup at kernel B misses each unit
#[test]
fn a_kernel_change_misses_every_unit() {
    let ev = of(&recording("A", &[]), &id(), &files(), &passed(), None, 4);
    assert_eq!(ev.manifests.len(), 2);
    for m in &ev.manifests {
        assert_ne!(m.fixed, lookup("B"));
        assert_eq!(m.fixed, lookup("A"));
    }
}

// [D] pure: a unit with a loss has no manifest, and its report names the loss and its path
#[test]
fn an_incomplete_recording_gives_no_manifest_and_names_the_loss() {
    let loss = Loss {
        reason: LossReason::Escape,
        path: Some("/etc/x".into()),
    };
    let mut rec = recording("7.3.6", &[]);
    rec.units.get_mut("a").unwrap().losses = vec![loss.clone()];
    let ev = of(&rec, &id(), &files(), &passed(), None, 4);
    assert_eq!(ev.manifests.len(), 1, "only b");
    assert_eq!(ev.manifests[0].unit, "b");
    let (_, a) = ev.reports.iter().find(|(u, _)| u == "a").unwrap();
    assert_eq!(a.losses, [loss]);
    assert!(!a.recorded);
}

// [D] pure: an untrusted compile unit in the closure leaves the manifest out and names the path
#[test]
fn an_untrusted_compile_in_the_closure_stores_no_manifest() {
    let rec = recording(
        "7.3.6",
        &[(
            "h1",
            Verdict::Untrusted {
                path: "dep.rs".into(),
            },
        )],
    );
    let ev = of(&rec, &id(), &files(), &passed(), None, 4);
    assert!(ev.manifests.is_empty());
    let c = &ev.reports[0].1;
    assert_eq!(c.losses[0].reason, LossReason::UnauditedCompile);
    assert_eq!(c.losses[0].path.as_deref(), Some("dep.rs"));
    assert_eq!(ev.verdicts.len(), 1, "the verdict itself is kept");
}

// [D] pure: a compile unit that did not run waits on the stored verdict at its (hash, digest)
#[test]
fn a_not_run_compile_waits_on_its_digest() {
    let rec = recording("7.3.6", &[("h1", Verdict::NotRun)]);
    let ev = of(&rec, &id(), &files(), &passed(), None, 4);
    assert_eq!(ev.manifests[0].needs.len(), 1);
    assert_eq!(ev.manifests[0].needs[0].0, "h1");
    assert!(
        ev.verdicts.is_empty(),
        "a compile that did not run has no new verdict"
    );
    // a change of a listed file is another digest
    let mut other = files();
    other[2].blob = "d2".into();
    let ev2 = of(&rec, &id(), &other, &passed(), None, 4);
    assert_ne!(ev.manifests[0].needs[0].1, ev2.manifests[0].needs[0].1);
}

// [D] pure: a recording of a stage that was not traced stores its stage row and nothing else
#[test]
fn an_untraced_stage_has_only_its_stage_row() {
    let mut rec = recording("7.3.6", &[]);
    rec.outcome = Outcome::Untraced(forseti::recorded::NoTraceReason::ListingMismatch);
    let ev = of(&rec, &id(), &files(), &passed(), None, 4);
    assert!(ev.manifests.is_empty() && ev.reports.is_empty());
    assert!(ev.stage.unwrap().outcome.contains("ListingMismatch"));
}

fn lost(reason: LossReason) -> UnitReport {
    UnitReport {
        losses: vec![Loss { reason, path: None }],
        ..UnitReport::default()
    }
}

fn stats(outcome: &str) -> StageStats {
    StageStats {
        stage: "nextest".into(),
        outcome: outcome.into(),
        ..StageStats::default()
    }
}

// [D] pure: the line counts the units with no record, by reason (kebab case, sorted by name)
#[test]
fn the_no_record_line_counts_units_by_reason() {
    let reports = vec![
        ("u1".to_string(), lost(LossReason::Escape)),
        ("u2".to_string(), lost(LossReason::CrossUnit)),
        ("u3".to_string(), lost(LossReason::CrossUnit)),
        (
            "u4".to_string(),
            UnitReport {
                recorded: true,
                entries: 2,
                ..UnitReport::default()
            },
        ),
    ];
    assert_eq!(
        no_record_line("nextest", "J", &stats("incomplete (3 losses)"), &reports).as_deref(),
        Some(
            "warning: nextest: 3 units not recorded, they run again (cross-unit 2, escape 1): ratatoskr jobs reads J"
        )
    );
}

// [D] pure: a stage that was not traced says the reason of that
#[test]
fn the_untraced_line_names_the_reason() {
    assert_eq!(
        no_record_line("nextest", "J", &stats("untraced (NoAccess)"), &[]).as_deref(),
        Some("warning: nextest: not recorded, untraced (no-access): every unit runs again")
    );
}

// [D] pure: nothing to say when every passed unit was recorded
#[test]
fn no_line_when_every_unit_is_recorded() {
    let ok = UnitReport {
        recorded: true,
        entries: 1,
        ..UnitReport::default()
    };
    let reports = vec![("u1".to_string(), ok)];
    assert_eq!(
        no_record_line("nextest", "J", &stats("complete"), &reports),
        None
    );
}

fn foreign() -> Loss {
    Loss {
        reason: LossReason::ForeignView,
        path: None,
    }
}

// [D] pure: a passed unit whose every loss is a foreign view can never be recorded: it takes the whole-tree pass, with no
// manifest; a unit with one more loss of another kind does not
#[test]
fn a_unit_that_can_never_be_recorded_takes_a_tree_pass() {
    let mut rec = recording("7.3.6", &[]);
    rec.units.get_mut("a").unwrap().losses = vec![foreign()];
    rec.units.get_mut("b").unwrap().losses = vec![
        foreign(),
        Loss {
            reason: LossReason::Network,
            path: None,
        },
    ];
    let ev = of(&rec, &id(), &files(), &passed(), None, 4);
    assert_eq!(ev.tree_passes, [("a".to_string(), 3)]);
    assert!(ev.manifests.is_empty());
    let a = &ev.reports.iter().find(|(u, _)| u == "a").unwrap().1;
    assert!(a.tree_pass && !a.recorded);
    let b = &ev.reports.iter().find(|(u, _)| u == "b").unwrap().1;
    assert!(!b.tree_pass && !b.recorded);
}

// [D] pure: a loss of the whole stage that a run could lift keeps even a foreign-view unit from the tree pass
#[test]
fn a_stage_loss_that_can_be_lifted_gives_no_tree_pass() {
    let mut rec = recording("7.3.6", &[]);
    rec.outcome = Outcome::Incomplete(vec![Loss {
        reason: LossReason::Escape,
        path: Some("/etc/x".into()),
    }]);
    rec.units.get_mut("a").unwrap().losses = vec![foreign()];
    let ev = of(&rec, &id(), &files(), &passed(), None, 4);
    assert!(ev.tree_passes.is_empty());
}

// [D] pure (design 15.3): a loss of the stage keeps every unit from its record only when it is of a real-hole kind; a
// kind that only a unit's task makes is no hole of the other units
#[test]
fn only_a_real_hole_of_the_stage_stops_every_unit() {
    let mut rec = recording("7.3.6", &[]);
    rec.outcome = Outcome::Incomplete(vec![
        Loss {
            reason: LossReason::StaleOutput,
            path: Some("/outputs/target/x".into()),
        },
        Loss {
            reason: LossReason::UnauditedCompile,
            path: None,
        },
    ]);
    let ev = of(&rec, &id(), &files(), &passed(), None, 4);
    assert_eq!(ev.manifests.len(), 2, "a and b keep their records");
    rec.outcome = Outcome::Incomplete(vec![Loss {
        reason: LossReason::UnreadPath,
        path: Some("a/b".into()),
    }]);
    let ev = of(&rec, &id(), &files(), &passed(), None, 4);
    assert!(ev.manifests.is_empty(), "an unresolved path of the stage");
}

// [D] pure: the recording of the stage says how many units passed and how many of them it has no reads for
#[test]
fn the_stage_row_counts_the_passed_units_and_the_unread_ones() {
    let mut rec = recording("7.3.6", &[]);
    rec.units.remove("b");
    let ev = of(&rec, &id(), &files(), &passed(), None, 4);
    let stats = ev.stage.unwrap();
    assert_eq!((stats.passed, stats.unread), (2, 1));
}

// [D] pure: a stage with passed units that the recorder has no reads for at all prints a warning that names the stage and
// the reason (the same line goes to the hub's log)
#[test]
fn a_stage_whose_units_have_no_reads_prints_a_warning() {
    let mut rec = recording("7.3.6", &[]);
    rec.units.clear();
    let ev = of(&rec, &id(), &files(), &passed(), None, 4);
    assert!(ev.reports.is_empty());
    let line = no_record_line("nextest", "J", ev.stage.as_ref().unwrap(), &ev.reports)
        .expect("a stage with passed units and no reads says so");
    assert!(line.contains("nextest"), "{line}");
    assert!(line.contains("2 units passed"), "{line}");
    assert!(line.contains("no reads"), "{line}");
    assert!(line.contains("ratatoskr jobs reads J"), "{line}");
}

// [D] pure: a stage in which no unit passed has nothing to warn of
#[test]
fn a_stage_with_no_passed_unit_prints_no_warning() {
    let mut rec = recording("7.3.6", &[]);
    rec.units.clear();
    let ev = of(&rec, &id(), &files(), &[], None, 4);
    assert_eq!(
        no_record_line("nextest", "J", ev.stage.as_ref().unwrap(), &ev.reports),
        None
    );
}

// [D] pure (unit keys): an output-keyed stage that keyed no unit has one `jobs check` warning, naming the job to read
#[test]
fn an_output_stage_that_records_nothing_prints_one_warning() {
    let stats = NotRecorded::NoOutputKey.stats("nextest");
    assert_eq!(
        no_record_line("nextest", "J", &stats, &[]).as_deref(),
        Some(
            "warning: nextest: not recorded (no-output-key): every unit runs again: ratatoskr jobs reads J"
        )
    );
}
