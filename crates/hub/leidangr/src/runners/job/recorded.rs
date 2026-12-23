//! What a job's recording gives the job store with its end (recorded keys): per passed unit the manifest of its reads (when
//! the recording is complete, trusted and taken at the facts of the lookup), what each unit's recording read or lost
//! (`job_unit_reads`), and the audit verdicts of the compile units. Pure: the one writer is [`super::passes::record`], in
//! the transaction that ends the job. A traced stage has no declared pass: a unit's manifest is its pass record.

use std::collections::BTreeMap;
use std::sync::Arc;

use forseti::passkey::TreeFile;
use forseti::recorded::{
    Entry, Loss, LossReason, Outcome, Read, ReadKind, Recorded, TreeIndex, UnitReport, Verdict,
};
use forseti::stage::StageId;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// How many manifests one `(stage, unit, fixed)` keeps when `jobs.manifests-per-key` says nothing.
pub const MANIFESTS_PER_KEY: usize = 4;

/// One unit's manifest, with the compile units it waits on: a `NotRun` compile unit takes the verdict that the store
/// holds at its `(hash, digest)`, which only the writer can read in its own transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnitManifest {
    pub unit: String,
    pub fixed: String,
    pub entries: Vec<Entry>,
    pub needs: Vec<(String, String)>,
    /// How many tests the unit ran: what the manifest, as the unit's pass, says to a reuse.
    pub tests: u32,
}

/// What the recording of the whole stage says (the row of `job_unit_reads` whose unit is empty): its outcome in words,
/// the calls it answered by kind and the histogram of its answer times.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageStats {
    /// The stage's name, for the warning lines.
    pub stage: String,
    pub outcome: String,
    pub counts: BTreeMap<String, u64>,
    /// `(upper bound in ns, count)`.
    pub answer_ns: Vec<(u64, u64)>,
    /// How many units of the stage passed in the job.
    #[serde(default)]
    pub passed: u32,
    /// How many of them the recorder has no reads for at all.
    #[serde(default)]
    pub unread: u32,
}

/// Why the hub made no evidence of a traced stage's job end (the runner's side of "not traced" is
/// `forseti::recorded::NoTraceReason`, which arrives inside the recording). The reason is stored in the stage row, so
/// `jobs reads` and the warning of `jobs check` name it; before this, each of these exits ended the evidence with
/// nothing, and the job showed only "no recording" (x1a288c6ba1b2, 2026-12-18).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotRecorded {
    /// The job did not end with a pass or a red (a timeout, a kill, an infra stop): it has no recording to read.
    DidNotEnd,
    /// A row of the result names a machine that is not one of the user's runners.
    ForeignMachine,
    /// The hub holds no plan or no unit files for the job.
    NoPlan,
    /// The result has no `recorded` part.
    NoRecording,
    /// The result's `recorded` part does not read as a recording.
    BadRecording,
    /// An output-keyed stage passed and no unit had a key: its units ran whole and no record was written (the reasons
    /// are in the hub's log).
    NoOutputKey,
}

impl NotRecorded {
    /// The stage row of a job whose end left no recording for this reason.
    pub fn stats(self, stage: &str) -> StageStats {
        StageStats {
            stage: stage.to_string(),
            outcome: format!("not recorded ({self:?})"),
            ..StageStats::default()
        }
    }
}

/// The unit of the stage's own row in `job_unit_reads`: no unit has an empty name.
pub const STAGE_ROW: &str = "";

/// What a job's end gives the store besides its passes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecordedEvidence {
    /// The stage's recording in words and numbers; none: the job made no recording.
    pub stage: Option<StageStats>,
    /// The manifests one `(stage, unit, fixed)` keeps (`jobs.manifests-per-key`).
    pub keep: usize,
    pub manifests: Vec<UnitManifest>,
    /// `(unit, report)` for each unit that passed and was recorded on.
    pub reports: Vec<(String, UnitReport)>,
    /// `(hash, digest, verdict)` of each compile unit that ran in the build step.
    pub verdicts: Vec<(String, String, Verdict)>,
    /// The runner's facts at the job's end are not the facts of the lookup: nothing is recorded, and the hub asks that
    /// runner for its facts again.
    pub facts_changed: bool,
    /// The tree id that the tree passes are kept by (the job's stage tree).
    pub tree: String,
    /// `(unit, tests)` of each passed unit that can never be recorded: its pass is the whole tree's, never a manifest.
    pub tree_passes: Vec<(String, u32)>,
}

/// What a traced job's end needs to make its [`RecordedEvidence`]: the recording and the tree, as they are, so that the
/// work (the read of the recording, digests of the compile units, manifest entries) runs on the job store's thread and
/// not on the queue's owner. The owner reads only the recording's facts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedInput {
    /// The recording as the runner sent it, not yet read (it is tree-sized).
    pub raw: serde_json::Value,
    /// The recording's `facts`, the one part the owner reads (for [`RecordedInput::facts_changed`]).
    pub facts: BTreeMap<String, String>,
    pub id: StageId,
    pub files: Arc<Vec<TreeFile>>,
    pub passed: Vec<(String, u32)>,
    pub lookup: Option<String>,
    pub keep: usize,
    pub tree: String,
}

impl RecordedInput {
    /// The evidence of this input ([`of`]), with the tree id set; a recording that does not read gives the stage row of
    /// [`NotRecorded::BadRecording`].
    pub fn compute(&self, job: &str) -> RecordedEvidence {
        let mut out = match Recorded::deserialize(&self.raw) {
            Ok(rec) => of(
                &rec,
                &self.id,
                &self.files,
                &self.passed,
                self.lookup.as_deref(),
                self.keep,
            ),
            Err(e) => {
                tracing::warn!("runners: job {job}: its recording does not read: {e}");
                RecordedEvidence {
                    stage: Some(NotRecorded::BadRecording.stats(&self.id.stage)),
                    ..RecordedEvidence::default()
                }
            }
        };
        out.tree = self.tree.clone();
        out
    }

    /// Whether the facts the job measured are not the facts of the lookup before it (cheap: no tree work).
    pub fn facts_changed(&self) -> bool {
        matches!(
            (self.id.fixed_part(&self.facts), self.lookup.as_deref()),
            (Some(f), Some(l)) if f != l
        )
    }
}

/// The digest of the blobs of the paths that a compile unit's lines list, from the listing: a change of one listed file
/// is another digest. A path that the listing does not hold counts as absent.
pub fn compile_digest(lines: &[String], files: &[TreeFile]) -> String {
    compile_digest_in(lines, &TreeIndex::of(files))
}

/// [`compile_digest`] over an index of the listing, made once for the whole job (a path is looked up, not searched for).
fn compile_digest_in(lines: &[String], index: &TreeIndex<'_>) -> String {
    let mut paths: Vec<&String> = lines.iter().collect();
    paths.sort();
    paths.dedup();
    let mut h = Sha256::new();
    h.update(b"compile-v1");
    for p in paths {
        let blob = index.blob(p).unwrap_or("absent");
        h.update((p.len() as u64).to_le_bytes());
        h.update(p.as_bytes());
        h.update((blob.len() as u64).to_le_bytes());
        h.update(blob.as_bytes());
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// The evidence of REC for the units PASSED (each with its test count) of the traced stage ID at the tree FILES. LOOKUP
/// is the fixed part the lookup before the job used (none: no lookup was made, the facts were not known): the job records
/// only when the facts it measured give that same fixed part.
pub fn of(
    rec: &Recorded,
    id: &StageId,
    files: &[TreeFile],
    passed: &[(String, u32)],
    lookup: Option<&str>,
    keep: usize,
) -> RecordedEvidence {
    let mut out = RecordedEvidence {
        keep,
        ..RecordedEvidence::default()
    };
    out.stage = Some(StageStats {
        stage: id.stage.clone(),
        outcome: match &rec.outcome {
            Outcome::Complete => "complete".to_string(),
            Outcome::Incomplete(l) => format!("incomplete ({} losses)", l.len()),
            Outcome::Untraced(r) => format!("untraced ({r:?})"),
        },
        counts: rec.counts.clone(),
        answer_ns: rec.answer_ns.clone(),
        passed: passed.len() as u32,
        unread: passed
            .iter()
            .filter(|(u, _)| !rec.units.contains_key(u))
            .count() as u32,
    });
    let stage_losses = match &rec.outcome {
        Outcome::Untraced(_) => return out,
        Outcome::Complete => vec![],
        // only a real hole of the stage stops every unit (design 15.3): the closed list is `LossReason::stage_wide`
        Outcome::Incomplete(l) => l
            .iter()
            .filter(|l| l.reason.stage_wide())
            .cloned()
            .collect(),
    };
    // one index of the listing for the whole job: no unit and no compile line scans the listing
    let index = TreeIndex::of(files);
    let digests: BTreeMap<&String, String> = rec
        .compile
        .iter()
        .map(|(h, c)| (h, compile_digest_in(&c.lines, &index)))
        .collect();
    for (h, c) in &rec.compile {
        if !matches!(c.verdict, Verdict::NotRun) {
            out.verdicts
                .push((h.clone(), digests[h].clone(), c.verdict.clone()));
        }
    }
    // the one function of the lookup before the job and of the record after it: the same facts give the same key
    let fixed = id.fixed_part(&rec.facts);
    out.facts_changed = matches!((&fixed, lookup), (Some(f), Some(l)) if f != l);
    for (unit, tests) in passed {
        let Some(ur) = rec.units.get(unit) else {
            continue;
        };
        let mut losses = stage_losses.clone();
        losses.extend(ur.losses.iter().cloned());
        if out.facts_changed {
            losses.push(Loss {
                reason: LossReason::FactsChanged,
                path: None,
            });
        }
        let mut reads: Vec<Read> = rec.stage_wide.clone();
        reads.extend(ur.reads.iter().cloned());
        let mut needs = vec![];
        for h in &ur.compile {
            let Some(c) = rec.compile.get(h) else {
                losses.push(Loss {
                    reason: LossReason::UnauditedCompile,
                    path: None,
                });
                continue;
            };
            match &c.verdict {
                Verdict::Trusted => {}
                Verdict::Untrusted { path } => losses.push(Loss {
                    reason: LossReason::UnauditedCompile,
                    path: Some(path.clone()),
                }),
                Verdict::NotRun => needs.push((h.clone(), digests[h].clone())),
            }
            reads.extend(c.lines.iter().map(|p| Read {
                path: p.clone(),
                kind: ReadKind::Content,
            }));
        }
        losses.sort();
        losses.dedup();
        // a listing in the old format makes no entries: no record
        let Ok(entries) = index.entries(&reads) else {
            continue;
        };
        let record = match (&fixed, losses.is_empty()) {
            (Some(f), true) => Some(f.clone()),
            _ => None,
        };
        // a unit that can never be recorded takes the whole tree's pass: it ran and passed at exactly this tree
        let tree_pass = !losses.is_empty() && losses.iter().all(|l| l.reason.never_recordable());
        if tree_pass {
            out.tree_passes.push((unit.clone(), *tests));
        }
        out.reports.push((
            unit.clone(),
            UnitReport {
                losses,
                entries: if record.is_some() {
                    entries.len() as u64
                } else {
                    0
                },
                aborted: ur.aborted,
                recorded: record.is_some(),
                tree_pass,
            },
        ));
        if let Some(fixed) = record {
            out.manifests.push(UnitManifest {
                unit: unit.clone(),
                fixed,
                entries,
                needs,
                tests: *tests,
            });
        }
    }
    out
}

/// The rows of job JOB's recording as `(unit, body)` (the stage's own row has the unit [`STAGE_ROW`]), on C. None: the
/// store has no such job.
pub fn reads_rows_in(c: &urdr::Connection, job: &str) -> Option<Vec<(String, String)>> {
    c.query_row("select 1 from job where id = ?1", [job], |_| Ok(()))
        .ok()?;
    let mut st = c
        .prepare("select unit, body from job_unit_reads where job = ?1 order by unit")
        .ok()?;
    let rows = st
        .query_map([job], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .ok()?;
    Some(rows.filter_map(Result::ok).collect())
}

/// The line `jobs check` prints for stage STAGE of job JOB when units have no record, from its STATS and the REPORTS of
/// its units. None: each passed unit was recorded.
pub fn no_record_line(
    stage: &str,
    job: &str,
    stats: &StageStats,
    reports: &[(String, UnitReport)],
) -> Option<String> {
    // a stage that was not traced at all: no unit has a report
    if let Some(reason) = stats
        .outcome
        .strip_prefix("untraced (")
        .and_then(|r| r.strip_suffix(')'))
    {
        return Some(format!(
            "warning: {stage}: not recorded, untraced ({}): every unit runs again",
            kebab(reason)
        ));
    }
    // the hub could not make evidence of the end: no unit has a report, and the reason is the stage row's outcome
    if let Some(reason) = stats
        .outcome
        .strip_prefix("not recorded (")
        .and_then(|r| r.strip_suffix(')'))
    {
        // a reason in words is of the listing, which `jobs why` shows; a name is of the recording
        let (reason, look) = if reason.contains(' ') {
            (reason.to_string(), "why")
        } else {
            (kebab(reason), "reads")
        };
        return Some(format!(
            "warning: {stage}: not recorded ({reason}): every unit runs again: ratatoskr jobs {look} {job}"
        ));
    }
    // the silent case: units passed and the recorder has no reads for any of them, so no unit has a report at all
    if reports.is_empty() && stats.passed > 0 {
        let n = stats.passed;
        let units = if n == 1 { "unit" } else { "units" };
        return Some(format!(
            "warning: {stage}: {n} {units} passed and the recorder has no reads for any of them (outcome: {}): every unit runs again: ratatoskr jobs reads {job}",
            stats.outcome
        ));
    }
    // a unit with the whole-tree pass is green and has nothing to say
    let lost: Vec<&UnitReport> = reports
        .iter()
        .map(|(_, r)| r)
        .filter(|r| !r.recorded && !r.tree_pass)
        .collect();
    if lost.is_empty() {
        return None;
    }
    // each unit counts once under each reason it has, by the reason's name
    let mut by_reason: BTreeMap<String, usize> = BTreeMap::new();
    for r in &lost {
        let mut reasons: Vec<String> = r
            .losses
            .iter()
            .map(|l| kebab(&format!("{:?}", l.reason)))
            .collect();
        reasons.sort();
        reasons.dedup();
        for w in reasons {
            *by_reason.entry(w).or_default() += 1;
        }
    }
    let n = lost.len();
    let (units, they) = if n == 1 {
        ("unit", "it runs")
    } else {
        ("units", "they run")
    };
    let why: Vec<String> = by_reason.iter().map(|(w, c)| format!("{w} {c}")).collect();
    Some(format!(
        "warning: {stage}: {n} {units} not recorded, {they} again ({}): ratatoskr jobs reads {job}",
        why.join(", ")
    ))
}

/// `CamelCase` as `camel-case`.
fn kebab(word: &str) -> String {
    let mut out = String::new();
    for (i, c) in word.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if i > 0 {
                out.push('-');
            }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// The warning lines of job JOB's stage STAGE (at most one), on C.
pub fn warnings_in(c: &urdr::Connection, job: &str, stage: &str) -> Vec<String> {
    let rows = reads_rows_in(c, job).unwrap_or_default();
    let Some(stats) = rows
        .iter()
        .find(|(unit, _)| unit == STAGE_ROW)
        .and_then(|(_, body)| serde_json::from_str::<StageStats>(body).ok())
    else {
        return vec![];
    };
    let reports: Vec<(String, UnitReport)> = rows
        .iter()
        .filter(|(unit, _)| unit != STAGE_ROW)
        .filter_map(|(unit, body)| Some((unit.clone(), serde_json::from_str(body).ok()?)))
        .collect();
    no_record_line(stage, job, &stats, &reports)
        .into_iter()
        .collect()
}

#[cfg(test)]
mod tests {
    mod rk;
}
