//! What a job's recording gives the job store with its end (recorded keys, phase 1): per passed unit the manifest of its
//! reads (when the recording is complete and trusted), the comparison with the declared key (always), and the audit
//! verdicts of the compile units. Pure: the one writer is [`super::passes::record`], in the transaction that ends the job.
//! The declared pass record is written in every case; no manifest skips a unit in phase 1.

use std::collections::{BTreeMap, BTreeSet};

use forseti::passkey::{TreeFile, UnitDef};
use forseti::recorded::{
    self, Comparison, Entry, FixedPart, Loss, LossReason, Outcome, Read, ReadKind, Recorded,
    Verdict,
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
}

/// What the recording of the whole stage says (the row of `job_unit_compare` whose unit is empty): its outcome in words,
/// the calls it answered by kind and the histogram of its answer times (the input of the cost gate).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageStats {
    /// The stage's name, for the warning lines.
    pub stage: String,
    pub outcome: String,
    pub counts: BTreeMap<String, u64>,
    /// `(upper bound in ns, count)`.
    pub answer_ns: Vec<(u64, u64)>,
}

/// The unit of the stage's own row in `job_unit_compare`: no unit has an empty name.
pub const STAGE_ROW: &str = "";

/// What a job's end gives the store besides its passes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecordedEvidence {
    /// The stage's recording in words and numbers; none: the job made no recording.
    pub stage: Option<StageStats>,
    /// The manifests one `(stage, unit, fixed)` keeps (`jobs.manifests-per-key`).
    pub keep: usize,
    pub manifests: Vec<UnitManifest>,
    /// `(unit, comparison)` for each passed unit that was recorded.
    pub compares: Vec<(String, Comparison)>,
    /// `(hash, digest, verdict)` of each compile unit that ran in the build step.
    pub verdicts: Vec<(String, String, Verdict)>,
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

/// The evidence of REC for the units PASSED of stage ID (its listed UNITS) at the tree FILES.
pub fn of(
    rec: &Recorded,
    id: &StageId,
    units: &[UnitDef],
    files: &[TreeFile],
    passed: &[String],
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
    });
    let stage_losses = match &rec.outcome {
        Outcome::Untraced(_) => return out,
        Outcome::Complete => vec![],
        Outcome::Incomplete(l) => l.clone(),
    };
    let digests: std::collections::BTreeMap<&String, String> = rec
        .compile
        .iter()
        .map(|(h, c)| (h, compile_digest(&c.lines, files)))
        .collect();
    for (h, c) in &rec.compile {
        if !matches!(c.verdict, Verdict::NotRun) {
            out.verdicts
                .push((h.clone(), digests[h].clone(), c.verdict.clone()));
        }
    }
    let artifact_keys: Vec<(String, String)> = id
        .artifacts
        .iter()
        .map(|k| ("artifact".to_string(), k.clone()))
        .collect();
    let platform = id.platform();
    for unit in passed {
        let Some(ur) = rec.units.get(unit) else {
            continue;
        };
        let mut losses = stage_losses.clone();
        losses.extend(ur.losses.iter().cloned());
        let mut reads: Vec<Read> = rec.stage_wide.clone();
        reads.extend(ur.reads.iter().cloned());
        let mut needs = vec![];
        let mut env_deps: BTreeSet<(String, Option<String>)> = BTreeSet::new();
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
            env_deps.extend(c.env.iter().cloned());
        }
        losses.sort();
        losses.dedup();
        // a listing in the old format makes no entries: the comparison has nothing to say either
        let Ok(entries) = recorded::entries(&reads, files) else {
            continue;
        };
        let (outside, unread) = recorded::compare(
            &recorded::read_files(&entries),
            &id.declared_paths(unit, units, files),
        );
        let complete = losses.is_empty();
        out.compares.push((
            unit.clone(),
            Comparison {
                outside,
                unread,
                losses,
                aborted: ur.aborted,
            },
        ));
        if complete {
            let env_deps: Vec<(String, Option<String>)> = env_deps.into_iter().collect();
            let fixed = recorded::fixed_part(&FixedPart {
                entry_hash: &id.entry_hash,
                platform: &platform,
                arch: &id.arch,
                toolchain_key: &id.toolchain,
                artifact_keys: &artifact_keys,
                env: &[],
                locks: &[],
                env_deps: &env_deps,
                facts: &rec.facts,
            });
            out.manifests.push(UnitManifest {
                unit: unit.clone(),
                fixed,
                entries,
                needs,
            });
        }
    }
    out
}

/// The comparison rows of job JOB as `(unit, body)` (the stage's own row has the unit [`STAGE_ROW`]), on C. None: the
/// store has no such job.
pub fn compare_rows_in(c: &urdr::Connection, job: &str) -> Option<Vec<(String, String)>> {
    c.query_row("select 1 from job where id = ?1", [job], |_| Ok(()))
        .ok()?;
    let mut st = c
        .prepare("select unit, body from job_unit_compare where job = ?1 order by unit")
        .ok()?;
    let rows = st
        .query_map([job], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .ok()?;
    Some(rows.filter_map(Result::ok).collect())
}

/// The warning lines of job JOB's stage STAGE (one for each unit whose declared key misses reads), on C.
pub fn warnings_in(c: &urdr::Connection, job: &str, stage: &str) -> Vec<String> {
    compare_rows_in(c, job)
        .into_iter()
        .flatten()
        .filter(|(unit, _)| unit != STAGE_ROW)
        .filter_map(|(unit, body)| {
            let cmp: Comparison = serde_json::from_str(&body).ok()?;
            recorded::warning_line(stage, &unit, &cmp)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    mod rk;
}
