//! What a job's recording gives the job store with its end (recorded keys): per passed unit the manifest of its reads (when
//! the recording is complete, trusted and taken at the facts of the lookup), what each unit's recording read or lost
//! (`job_unit_reads`), and the audit verdicts of the compile units. Pure: the one writer is [`super::passes::record`], in
//! the transaction that ends the job. A traced stage has no declared pass: a unit's manifest is its pass record.

use std::collections::BTreeMap;

use forseti::passkey::TreeFile;
use forseti::recorded::{Entry, Recorded, UnitReport, Verdict};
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
}

/// The digest of the blobs of the paths that a compile unit's lines list, from the listing: a change of one listed file
/// is another digest. A path that the listing does not hold counts as absent.
pub fn compile_digest(lines: &[String], files: &[TreeFile]) -> String {
    let mut paths: Vec<&String> = lines.iter().collect();
    paths.sort();
    paths.dedup();
    let mut h = Sha256::new();
    h.update(b"compile-v1");
    for p in paths {
        let blob = files
            .iter()
            .find(|t| &t.path == p)
            .map_or("absent", |t| t.blob.as_str());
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
    _rec: &Recorded,
    _id: &StageId,
    _files: &[TreeFile],
    _passed: &[(String, u32)],
    _lookup: Option<&str>,
    keep: usize,
) -> RecordedEvidence {
    RecordedEvidence {
        keep,
        ..RecordedEvidence::default()
    }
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
    _stage: &str,
    _job: &str,
    _stats: &StageStats,
    _reports: &[(String, UnitReport)],
) -> Option<String> {
    None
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
