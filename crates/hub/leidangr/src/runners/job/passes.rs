//! Passes in the job store (runners rebuild, item 2): "this unit passed at this key" is a view of the job store, written
//! by the one writer in the transaction that ends the job, and read from it: by reuse (every unit of a stage has a pass
//! at its key), by `jobs green` (every gate unit has one within its `max-age`), and for the unit list (the latest job of
//! the stage at the tree listed it). Nothing else keeps a pass: not a map in memory, not a record table, not a folder.
//!
//! The index is write-through: `job_unit_pass(stage, unit, key, job, at, tests, empty)` is written by [`Store::apply_ended`]
//! beside the job's own row, and goes with the job at its prune.

use std::collections::BTreeMap;

use super::store::{Store, db, decode, encode};
use super::transition::{Ctx, Effect, Event, Verdicts};
use forseti::Verdict;
use forseti::passkey::{self, UnitDef};
use forseti::stage::StageId;
use serde::{Deserialize, Serialize};

/// Where a stage's job sits in the pass index: its stage's identity ([`StageId::digest`]) and the tree it ran at.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageRef {
    pub digest: String,
    pub tree: String,
}

/// What a stage's job listed and planned: its units, the ones its run records, and the whole-tree key it also records.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listed {
    pub units: Vec<UnitDef>,
    pub record: Vec<String>,
    pub whole: Option<String>,
    /// A traced stage: the fixed part of the lookup the hub made at `units` (the manifests were asked under it); none:
    /// no lookup was made (the runner's key facts were not known). The end records only at the same facts.
    #[serde(default)]
    pub fixed: Option<String>,
    /// The key of each unit at the job's tree, made once at the listing (on the job store's thread): the job's end
    /// records its passes at these keys and makes none again on the owner (a build of 170 units held the owner for 58 s
    /// remaking them, 2026-12-21).
    #[serde(default)]
    pub keys: BTreeMap<String, String>,
    /// An output-keyed stage: the tree key (level 1) of every unit. A unit that passes also records a row at it, and a
    /// unit in `tree_only` records only that.
    #[serde(default)]
    pub tree_keys: BTreeMap<String, String>,
    /// An output-keyed stage: the units that had a pass at their output key and did not run.
    #[serde(default)]
    pub tree_only: Vec<String>,
    /// An output-keyed stage: the parts of each unit's output key, for `jobs why`.
    #[serde(default)]
    pub parts: BTreeMap<String, forseti::unitkey::KeyParts>,
    /// An output-keyed stage: why a unit has no output key (it writes no row of any kind).
    #[serde(default)]
    pub no_key: Vec<(String, forseti::unitkey::Unkeyed)>,
    /// Why the whole run records nothing (it ran as it is); none: it may record.
    #[serde(default)]
    pub off: Option<forseti::unitkey::Unkeyed>,
    /// A run that ran nothing: the job of the record of each unit. Empty: it ran.
    #[serde(default)]
    pub hits: HitJobs,
}

/// The job of the pass record that stands for each unit.
pub type HitJobs = BTreeMap<String, String>;

/// How many units a line names before it counts the rest.
const NAMED_UNITS: usize = 8;

/// The line of `jobs why` for a job that ran nothing: whose records HITS stand for its units.
fn hits_line(hits: &HitJobs) -> Option<String> {
    let mut by: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (unit, job) in hits {
        by.entry(job).or_default().push(unit);
    }
    let jobs: Vec<String> = by
        .iter()
        .map(|(job, units)| {
            let named = units[..units.len().min(NAMED_UNITS)].join(", ");
            match units.len().saturating_sub(NAMED_UNITS) {
                0 => format!("job {job}: {named}"),
                more => format!("job {job}: {named} and {more} more"),
            }
        })
        .collect();
    let n = hits.len();
    (n > 0).then(|| {
        format!(
            "nothing ran: each of the {n} units has a pass record ({})",
            jobs.join("; ")
        )
    })
}

/// One unit of a job's result: its key at the tree, whether it passed, and how many tests it ran.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnitResult {
    pub unit: String,
    pub key: String,
    pub passed: bool,
    pub tests: u32,
    /// The run's tests were counted and none was this unit's: the unit is empty, which is kept apart from a pass with
    /// tests. False too for a run that counts no tests.
    pub empty: bool,
}

/// The test rows of a job's end: how many it has, and how many of them did not pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RowCounts {
    pub ran: u32,
    pub failed: u32,
}

/// What a job's end carries to the store: the units it ran for the pass index (empty for a job that is no stage's, and
/// for one whose machine is not the user's own: a shared runner's word is no pass), and what it failed with.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Evidence {
    pub units: Vec<UnitResult>,
    /// The rows of every attempt, counted: the store writes no pass over a row that did not pass.
    pub rows: RowCounts,
    /// An output-keyed stage: why a unit that ran got no record, known only at the job's end (its view failed, the run
    /// made no view). It joins [`Listed::no_key`] in the transaction that ends the job.
    pub no_key: Vec<(String, forseti::unitkey::Unkeyed)>,
    /// The runner of the attempt that ran, when it is not the one of the job's phase (the rows were done while another
    /// runner had the offer); none: the phase's.
    pub ran_on: Option<String>,
    /// What the attempt failed with, for a verdict that is not a pass ([`Event::Verdict`]).
    pub failure: Option<super::phase::Failure>,
    /// What the attempt's compiler cache did for it, as its runner read it ([`Event::Verdict`]).
    pub cache: Option<super::phase::CacheStats>,
    /// The attempt's phases as its runner measured them ([`Event::Verdict`]).
    pub phases: Vec<forseti::phase_row::PhaseRow>,
    /// For an attempt its runner's ladder evicted: the rule's facts ([`Event::Evicted`]).
    pub evict: Option<super::transition::EvictRun>,
    /// What the job's recording gives besides the passes (recorded keys): manifests, comparisons, compile verdicts.
    pub recorded: super::recorded::RecordedEvidence,
    /// A traced job's recording, not yet made into evidence: the job store's thread makes it in the transaction that ends
    /// the job (the queue's owner thread does no tree-sized work at a job's end).
    pub pending: Option<std::sync::Arc<super::recorded::RecordedInput>>,
}

impl Evidence {
    /// Whether the runner's key facts at the job's end are not the facts of the lookup before it: the hub asks that runner
    /// for its facts again. Cheap: it does no tree work.
    pub fn facts_changed(&self) -> bool {
        self.recorded.facts_changed || self.pending.as_ref().is_some_and(|p| p.facts_changed())
    }
}

/// The passes of EV's units that passed, written for job JOB of stage STAGE, ended at AT (in the transaction that ends it).
pub(super) fn record(
    tx: &urdr::Connection,
    stage: &str,
    job: &str,
    at: u64,
    ev: &Evidence,
) -> villa::Result<()> {
    for u in ev.units.iter().filter(|u| u.passed) {
        tx.execute(
            "insert or replace into job_unit_pass(stage, unit, key, job, at, tests, empty) \
             values (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            (stage, &u.unit, &u.key, job, at as i64, u.tests, u.empty),
        )
        .map_err(db)?;
    }
    if !ev.no_key.is_empty() {
        add_no_key(tx, stage, job, &ev.no_key)?;
    }
    // a traced job's recording is made into evidence here, on the job store's thread, never on the queue's owner thread
    let made;
    let recorded = match &ev.pending {
        Some(input) => {
            made = input.compute(job);
            &made
        }
        None => &ev.recorded,
    };
    warn_silent(job, recorded);
    record_recorded(tx, stage, job, at, recorded)
}

/// The reasons NO_KEY that the end of job JOB found, put into its listing for `jobs why`. A job with no listing (the hub
/// never planned it) gets one that holds the reasons alone: it names no tree, so it is no unit list of one.
fn add_no_key(
    tx: &urdr::Connection,
    stage: &str,
    job: &str,
    no_key: &[(String, forseti::unitkey::Unkeyed)],
) -> villa::Result<()> {
    let kept: Option<String> = tx
        .query_row("select body from job_listing where job = ?1", [job], |r| {
            r.get(0)
        })
        .ok();
    let mut listed = match &kept {
        Some(body) => decode::<Listed>(body)?,
        None => Listed::default(),
    };
    listed.no_key.extend(no_key.iter().cloned());
    let body = encode(&listed)?;
    if kept.is_some() {
        tx.execute(
            "update job_listing set body = ?2 where job = ?1",
            (job, &body),
        )
    } else {
        tx.execute(
            "insert into job_listing(job, stage, tree, body) values (?1, ?2, '', ?3)",
            (job, stage, &body),
        )
    }
    .map_err(db)?;
    Ok(())
}

/// The hub log names a traced stage whose passed units have no reads at all (the same line `jobs check` prints).
fn warn_silent(job: &str, recorded: &super::recorded::RecordedEvidence) {
    if let Some(stats) = &recorded.stage
        && recorded.reports.is_empty()
        && let Some(line) = super::recorded::no_record_line(&stats.stage, job, stats, &[])
    {
        tracing::warn!("runners: job {job}: {line}");
    }
}

/// The recording's rows of job JOB, written in the same transaction as its passes. A manifest that waits on a compile
/// unit that did not run in this job (`needs`) is written only when the store holds a trusted verdict at that unit's
/// `(hash, digest)`; else its unit's comparison names the unaudited compile. The manifests of one `(stage, unit, fixed)`
/// keep the newest `keep`: the older rows go here, in the same transaction.
fn record_recorded(
    tx: &urdr::Connection,
    stage: &str,
    job: &str,
    at: u64,
    r: &super::recorded::RecordedEvidence,
) -> villa::Result<()> {
    for (hash, digest, verdict) in &r.verdicts {
        // A trusted verdict never replaces an untrusted one at the same key: one audit that found a secret read is not
        // undone by a later run that did not see the read (audit F3). A key's untrusted verdict ends with its key.
        if *verdict == forseti::recorded::Verdict::Trusted {
            let stored: Option<String> = tx
                .query_row(
                    "select verdict from job_compile_verdict where hash = ?1 and digest = ?2",
                    (hash, digest),
                    |row| row.get(0),
                )
                .ok();
            let untrusted = stored
                .and_then(|v| decode::<forseti::recorded::Verdict>(&v).ok())
                .is_some_and(|v| v != forseti::recorded::Verdict::Trusted);
            if untrusted {
                continue;
            }
        }
        tx.execute(
            "insert or replace into job_compile_verdict(hash, digest, verdict, job, at) values (?1, ?2, ?3, ?4, ?5)",
            (hash, digest, encode(verdict)?, job, at as i64),
        )
        .map_err(db)?;
    }
    // a unit that can never be recorded and passed: its pass is the whole tree's (the user's decision: a unit that ran
    // and passed at this exact tree is green, with no manifest)
    for (unit, tests) in &r.tree_passes {
        tx.execute(
            "insert or replace into job_unit_pass(stage, unit, key, job, at, tests) values (?1, ?2, ?3, ?4, ?5, ?6)",
            (stage, unit, tree_key(&r.tree), job, at as i64, tests),
        )
        .map_err(db)?;
    }
    let mut reports: Vec<(String, forseti::recorded::UnitReport)> = r.reports.clone();
    for m in &r.manifests {
        let mut trusted = true;
        for (hash, digest) in &m.needs {
            let stored: Option<String> = tx
                .query_row(
                    "select verdict from job_compile_verdict where hash = ?1 and digest = ?2 and job <> ?3 \
                     order by at desc limit 1",
                    (hash, digest, job),
                    |row| row.get(0),
                )
                .ok();
            trusted &= stored
                .and_then(|v| decode::<forseti::recorded::Verdict>(&v).ok())
                .is_some_and(|v| v == forseti::recorded::Verdict::Trusted);
        }
        if !trusted {
            if let Some((_, c)) = reports.iter_mut().find(|(u, _)| *u == m.unit) {
                c.losses.push(forseti::recorded::Loss {
                    reason: forseti::recorded::LossReason::UnauditedCompile,
                    path: None,
                });
                c.recorded = false;
                c.entries = 0;
            }
            continue;
        }
        tx.execute(
            "insert or replace into job_unit_manifest(stage, unit, fixed, job, at, tests, body) \
             values (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            (
                stage,
                &m.unit,
                &m.fixed,
                job,
                at as i64,
                m.tests,
                encode(&m.entries)?,
            ),
        )
        .map_err(db)?;
        tx.execute(
            "delete from job_unit_manifest where stage = ?1 and unit = ?2 and fixed = ?3 and (at, job) not in \
             (select at, job from job_unit_manifest where stage = ?1 and unit = ?2 and fixed = ?3 \
              order by at desc, job desc limit ?4)",
            (stage, &m.unit, &m.fixed, r.keep.max(1) as i64),
        )
        .map_err(db)?;
    }
    if let Some(stats) = &r.stage {
        tx.execute(
            "insert or replace into job_unit_reads(job, stage, unit, body) values (?1, ?2, ?3, ?4)",
            (job, stage, super::recorded::STAGE_ROW, encode(stats)?),
        )
        .map_err(db)?;
    }
    for (unit, c) in &reports {
        tx.execute(
            "insert or replace into job_unit_reads(job, stage, unit, body) values (?1, ?2, ?3, ?4)",
            (job, stage, unit, encode(c)?),
        )
        .map_err(db)?;
    }
    Ok(())
}

impl Store {
    /// Job ID's attempt ended with VERDICTS, with the units it ran: the job's end and, in the same transaction, a pass for
    /// each unit of EV that passed (only when the job ends passed or red: a timeout, a kill or an infra end leaves rows
    /// half written, so it records nothing). An event the job's phase can't take is refused and nothing is written.
    ///
    /// A pass whose rows say that one did not pass is never written: it is a fault of the caller, the log says so as an
    /// error, and the job ends red with no pass of any unit.
    pub fn apply_ended(
        &mut self,
        id: &str,
        verdicts: impl Into<Verdicts>,
        ev: &Evidence,
        oom: Option<super::transition::OomRun>,
        ctx: &Ctx,
    ) -> villa::Result<Vec<(String, Effect)>> {
        let mut verdicts = verdicts.into();
        let RowCounts { ran, failed } = ev.rows;
        let refused = (verdicts.job == Verdict::Pass && failed > 0).then(|| {
            tracing::error!(
                "runners: job {id}: a pass with {failed} of {ran} rows that did not pass: the job ends red, and no unit \
                 of it has a pass record"
            );
            verdicts.job = Verdict::Red;
            Evidence {
                units: vec![],
                recorded: Default::default(),
                pending: None,
                failure: Some(super::phase::Failure::Tests {
                    ran,
                    failed,
                    first: vec![],
                }),
                ..ev.clone()
            }
        });
        let ev = refused.as_ref().unwrap_or(ev);
        let event = Self::end_event(verdicts, ev, oom);
        Ok(self
            .apply_cmd(id, event, ctx, None, None, Some(ev))?
            .effects)
    }

    /// Whether [`Store::apply_ended`] with the same words would send job ID back to the queue: the one transition's own
    /// answer, with nothing written.
    pub fn goes_back(
        &self,
        id: &str,
        verdicts: Verdicts,
        ev: &Evidence,
        oom: Option<super::transition::OomRun>,
        ctx: &Ctx,
    ) -> bool {
        let event = Self::end_event(verdicts, ev, oom);
        self.live_job(id)
            .and_then(|j| super::transition::transition(&j, &event, ctx).ok())
            .is_some_and(|(phase, _)| phase.ended().is_none())
    }

    /// The event of an attempt that ended with VERDICTS, the evidence EV and, for an `oom`, its re-run facts.
    fn end_event(
        verdicts: Verdicts,
        ev: &Evidence,
        oom: Option<super::transition::OomRun>,
    ) -> Event {
        // an `oom` with its re-run facts is the re-run rule's event: back to the queue larger, or ended for its reason
        match (&verdicts.attempt, oom, &ev.evict) {
            (Verdict::Oom, Some(run), _) => Event::Oom(run),
            // an eviction with its facts is the eviction rule's event: back to the queue, counted, or ended `evicted`
            (Verdict::Shed | Verdict::ContentionOom, _, Some(run)) => Event::Evicted(run.clone()),
            _ => Event::Verdict {
                verdict: verdicts.job,
                attempt: verdicts.attempt,
                ran_on: ev.ran_on.clone(),
                failure: ev.failure.clone(),
                cache: ev.cache,
                phases: ev.phases.clone(),
            },
        }
    }

    /// Keeps the unit list job JOB's stage listed (`NAME DIR DEP…`), beside its row.
    pub fn put_listing(&mut self, job: &str, units: &[UnitDef]) -> villa::Result<()> {
        self.put_plan(
            job,
            &Listed {
                units: units.to_vec(),
                record: vec![],
                ..Listed::default()
            },
        )
    }

    /// Keeps what job JOB listed and what its run will record: the units it runs (a pass of each that passes is its end's
    /// evidence) and the whole-tree key of a stage with `key-paths`.
    pub fn put_plan(&mut self, job_id: &str, plan: &Listed) -> villa::Result<()> {
        let job = job_id;
        let stage = self.stage_ref(job).unwrap_or(StageRef {
            digest: String::new(),
            tree: String::new(),
        });
        let (job, digest, tree, body) = (
            job.to_string(),
            stage.digest.clone(),
            stage.tree.clone(),
            encode(plan)?,
        );
        let op = super::store::row_op(move |tx| {
            tx.execute(
                "insert or replace into job_listing(job, stage, tree, body) values (?1, ?2, ?3, ?4)",
                (&job, &digest, &tree, &body),
            )
            .map_err(db)?;
            Ok(())
        });
        self.keep_plan(job_id, plan, op);
        Ok(())
    }

    /// What job JOB listed and planned to record, while it is live (memory: the owner decides from it).
    pub fn plan_of(&self, job: &str) -> Option<Listed> {
        self.plans.get(job).cloned()
    }

    /// The unit list job JOB listed, while it is live.
    pub fn listing(&self, job: &str) -> Option<Vec<UnitDef>> {
        self.plan_of(job).map(|p| p.units)
    }

    /// The units of stage ID at TREE (its files FILES) that have no pass at their key within MAX_AGE seconds of NOW: what
    /// `jobs green` asks. None: the stage lists units and no job of it at this tree has listed them, so no key can be
    /// made (run the check). The writer reads it after the commit of the batch before.
    pub fn green_later(
        &mut self,
        id: &StageId,
        tree: &str,
        files: &[forseti::passkey::TreeFile],
        now: u64,
        max_age: Option<u64>,
        facts: Vec<BTreeMap<String, String>>,
    ) -> super::store::Later<Option<Vec<String>>> {
        let (id, tree, files) = (id.clone(), tree.to_string(), files.to_vec());
        self.later(move |c| green_in(c, &id, &tree, &files, now, max_age, &facts))
    }

    /// The units of traced stage ID at TREE that are green by the whole-tree pass and not by a manifest (the rule `jobs
    /// green` names for them); none: no job listed the units at this tree.
    pub fn green_by_tree_later(
        &mut self,
        id: &StageId,
        tree: &str,
        files: &[forseti::passkey::TreeFile],
        facts: Vec<BTreeMap<String, String>>,
    ) -> super::store::Later<Option<Vec<String>>> {
        let (id, tree, files) = (id.clone(), tree.to_string(), files.to_vec());
        self.later(move |c| by_tree_in(c, &id, &tree, &files, &facts))
    }

    /// The passes that answer stage ID at TREE whole, when every unit of it has a pass at its key.
    pub fn reuse_later(
        &mut self,
        id: &StageId,
        tree: &str,
        files: &[forseti::passkey::TreeFile],
        facts: Vec<BTreeMap<String, String>>,
    ) -> super::store::Later<Option<Reused>> {
        let (id, tree, files) = (id.clone(), tree.to_string(), files.to_vec());
        self.later(move |c| reuse_in(c, &id, &tree, &files, &facts))
    }

    /// The unit list of the latest job of STAGE at TREE that listed one.
    pub fn unit_list_later(
        &mut self,
        stage: &str,
        tree: &str,
    ) -> super::store::Later<Option<Vec<UnitDef>>> {
        let (stage, tree) = (stage.to_string(), tree.to_string());
        self.later(move |c| unit_list_in(c, &stage, &tree))
    }

    /// The answer of the unit cache's question (`unitcache::answer`-shaped reads) on the writer's connection: F gets it.
    pub fn read_later<R: Send + 'static>(
        &mut self,
        f: impl FnOnce(&urdr::Connection) -> R + Send + 'static,
    ) -> super::store::Later<R> {
        self.later(f)
    }
}

/// The readers the tests of the store itself use: the writer answers after the batches before.
#[cfg(any(test, feature = "test-support"))]
impl Store {
    /// The job and the time of the pass of UNIT at KEY in STAGE, when there is one.
    pub fn pass(&self, stage: &str, unit: &str, key: &str) -> Option<(String, u64)> {
        let (s, u, k) = (stage.to_string(), unit.to_string(), key.to_string());
        self.read_sync(move |c| pass_in(c, &s, &u, &k))
    }

    /// The `jobs why` lines of the output keys of job JOB (see [`output_why_in`]).
    pub fn output_why(&self, job: &str) -> Vec<String> {
        let j = job.to_string();
        self.read_sync(move |c| output_why_in(c, &j))
    }

    /// The unit list of the latest job of STAGE at TREE that listed one.
    pub fn unit_list(&self, stage: &str, tree: &str) -> Option<Vec<UnitDef>> {
        let (s, t) = (stage.to_string(), tree.to_string());
        self.read_sync(move |c| unit_list_in(c, &s, &t))
    }

    /// See [`Store::green_later`].
    pub fn green(
        &self,
        id: &StageId,
        tree: &str,
        files: &[forseti::passkey::TreeFile],
        now: u64,
        max_age: Option<u64>,
    ) -> Option<Vec<String>> {
        self.green_at(id, tree, files, now, max_age, &[])
    }

    /// [`Store::green`] for the key facts FACTS of the user's runners (a traced stage's manifests are under them).
    pub fn green_at(
        &self,
        id: &StageId,
        tree: &str,
        files: &[forseti::passkey::TreeFile],
        now: u64,
        max_age: Option<u64>,
        facts: &[BTreeMap<String, String>],
    ) -> Option<Vec<String>> {
        let (id, tree, files, facts) =
            (id.clone(), tree.to_string(), files.to_vec(), facts.to_vec());
        self.read_sync(move |c| green_in(c, &id, &tree, &files, now, max_age, &facts))
    }

    /// The units of traced stage ID at TREE that are green by the whole-tree pass and not by a manifest at the facts FACTS
    /// (the rule `jobs green` names for them).
    pub fn green_by_tree(
        &self,
        id: &StageId,
        tree: &str,
        files: &[forseti::passkey::TreeFile],
        facts: &[BTreeMap<String, String>],
    ) -> Vec<String> {
        let (id, tree, files, facts) =
            (id.clone(), tree.to_string(), files.to_vec(), facts.to_vec());
        self.read_sync(move |c| by_tree_in(c, &id, &tree, &files, &facts))
            .unwrap_or_default()
    }

    /// See [`Store::reuse_later`]: the job and the time of the newest pass.
    pub fn reuse(
        &self,
        id: &StageId,
        tree: &str,
        files: &[forseti::passkey::TreeFile],
    ) -> Option<(String, u64)> {
        self.reuse_at(id, tree, files, &[])
    }

    /// [`Store::reuse`] for the key facts FACTS of the user's runners.
    pub fn reuse_at(
        &self,
        id: &StageId,
        tree: &str,
        files: &[forseti::passkey::TreeFile],
        facts: &[BTreeMap<String, String>],
    ) -> Option<(String, u64)> {
        let (id, tree, files, facts) =
            (id.clone(), tree.to_string(), files.to_vec(), facts.to_vec());
        self.read_sync(move |c| reuse_in(c, &id, &tree, &files, &facts))
            .map(|r| (r.job, r.at))
    }

    /// The manifest of UNIT of STAGE at FIXED that holds at TREE: its job and time (see [`manifest_hit_in`]).
    pub fn manifest_hit(
        &self,
        stage: &str,
        unit: &str,
        fixed: &str,
        files: &[forseti::passkey::TreeFile],
        keep: usize,
    ) -> Option<(String, u64)> {
        let (s, u, f, files) = (
            stage.to_string(),
            unit.to_string(),
            fixed.to_string(),
            files.to_vec(),
        );
        self.read_sync(move |c| {
            manifest_hit_in(
                c,
                &s,
                &u,
                &f,
                &forseti::recorded::TreeIndex::of(&files),
                keep,
            )
        })
    }
}

/// The job and the time of the pass of UNIT at KEY in STAGE on C, when there is one.
pub(in crate::runners) fn pass_in(
    c: &urdr::Connection,
    stage: &str,
    unit: &str,
    key: &str,
) -> Option<(String, u64)> {
    c.query_row(
        "select job, at from job_unit_pass where stage = ?1 and unit = ?2 and key = ?3",
        [stage, unit, key],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
    )
    .ok()
    .map(|(j, at)| (j, at.max(0) as u64))
}

/// The unit that a part run of STAGE runs beside the units CHOSEN, on C: when the latest record of each of them is empty,
/// their run may run no test, and a test tool that ran none is red (nextest's exit 4). It is the unit of KEYS with the
/// fewest tests in its record. None: the chosen units have tests, as far as the records say.
pub(in crate::runners) fn beside_in(
    c: &urdr::Connection,
    stage: &str,
    chosen: &[String],
    keys: &BTreeMap<String, String>,
) -> Option<String> {
    let mut latest = c
        .prepare(
            "select empty from job_unit_pass where stage = ?1 and unit = ?2 order by at desc, rowid desc limit 1",
        )
        .ok()?;
    let mut was_empty = |unit: &String| {
        latest
            .query_row([stage, unit], |r| r.get::<_, bool>(0))
            .unwrap_or(false)
    };
    if chosen.is_empty() || !chosen.iter().all(&mut was_empty) {
        return None;
    }
    let mut tests = c.prepare(TESTS_AT).ok()?;
    keys.iter()
        .filter(|(unit, _)| !chosen.contains(unit))
        .filter_map(|(unit, key)| {
            let (n, _) = tests.query_row([stage, unit, key], tests_at).ok()?;
            (n > 0).then_some((n, unit))
        })
        .min()
        .map(|(_, unit)| unit.clone())
}

/// The record of one unit at one key: its tests, and whether it is empty ([`tests_at`] reads the row).
const TESTS_AT: &str =
    "select tests, empty from job_unit_pass where stage = ?1 and unit = ?2 and key = ?3";

fn tests_at(r: &urdr::Row<'_>) -> Result<(u32, bool), urdr::SqliteError> {
    Ok((r.get(0)?, r.get(1)?))
}

/// What job JOB of stage STAGE counted, on C, as its check's summary says it: the tests that ran, the tests that the
/// records of the other units hold, and the units with no tests. REUSED: the tree whose records answered the stage in
/// place of a run. None: nothing was counted (a lint, a build). A unit that ran only beside others ([`beside_in`]) is in
/// both numbers.
pub(in crate::runners) fn counted_in(
    c: &urdr::Connection,
    job: &str,
    stage: &str,
    reused: Option<&str>,
) -> Option<String> {
    // the stage's digest is in the listing of the job that ran, also when its record answered another check
    let listed = c
        .query_row(
            "select stage, body from job_listing where job = ?1",
            [job],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .ok()
        .and_then(|(digest, body)| {
            let listed = match reused {
                None => decode::<Listed>(&body).ok()?,
                Some(tree) => keyed_listing_in(c, &digest, tree)?,
            };
            Some((digest, listed))
        });
    let ran: i64 = match reused {
        Some(_) => 0,
        None => c
            .query_row("select ran from job_tests where job = ?1", [job], |r| {
                r.get(0)
            })
            .unwrap_or(0),
    };
    let (mut held, mut units, mut empty) = (0u64, 0usize, vec![]);
    if let Some((digest, listed)) = &listed {
        let mut at = c.prepare(TESTS_AT).ok()?;
        for (unit, key) in &listed.keys {
            let Ok((tests, none)) = at.query_row([digest, unit, key], tests_at) else {
                continue;
            };
            if none {
                empty.push(unit.as_str());
            } else if tests > 0 && (reused.is_some() || !listed.record.contains(unit)) {
                held += u64::from(tests);
                units += 1;
            }
        }
    }
    if ran == 0 && held == 0 && empty.is_empty() {
        return None;
    }
    let of = |n: u64, one: &str| format!("{n} {one}{}", if n == 1 { "" } else { "s" });
    let mut line = match ran.max(0) as u64 {
        0 => format!("{stage}: no test ran"),
        n => format!("{stage}: {} ran", of(n, "test")),
    };
    if held > 0 {
        line += &format!(
            "; {} in the records of {}",
            of(held, "test"),
            of(units as u64, "unit")
        );
    }
    if !empty.is_empty() {
        let more = if empty.len() > NAMED { ", …" } else { "" };
        line += &format!(
            "; no test in {}: {}{more}",
            of(empty.len() as u64, "unit"),
            empty[..empty.len().min(NAMED)].join(", ")
        );
    }
    Some(line)
}

/// How many units without tests the line of [`counted_in`] names.
const NAMED: usize = 8;

/// The latest listing of STAGE (its digest) at TREE that made keys, on C.
fn keyed_listing_in(c: &urdr::Connection, stage: &str, tree: &str) -> Option<Listed> {
    let mut st = c
        .prepare("select body from job_listing where stage = ?1 and tree = ?2 order by rowid desc")
        .ok()?;
    st.query_map([stage, tree], |r| r.get::<_, String>(0))
        .ok()?
        .filter_map(|body| decode::<Listed>(&body.ok()?).ok())
        .find(|l| l.off.is_none() && !l.keys.is_empty())
}

/// The newest manifest of UNIT of STAGE at the fixed part FIXED that holds in TREE, on C: its job and time. At most KEEP
/// rows are read, newest first (the SQL `limit`: a lowered `jobs.manifests-per-key` bounds the work at once).
pub(in crate::runners) fn manifest_hit_in(
    c: &urdr::Connection,
    stage: &str,
    unit: &str,
    fixed: &str,
    tree: &forseti::recorded::TreeIndex<'_>,
    keep: usize,
) -> Option<(String, u64)> {
    let mut st = c
        .prepare(
            "select job, at, body from job_unit_manifest where stage = ?1 and unit = ?2 and fixed = ?3 \
             order by at desc, job desc limit ?4",
        )
        .ok()?;
    let rows = st
        .query_map((stage, unit, fixed, keep as i64), |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .ok()?;
    // the first row that holds is the newest that does: a row that cannot be read is no hit
    rows.filter_map(Result::ok).find_map(|(job, at, body)| {
        let entries = decode::<Vec<forseti::recorded::Entry>>(&body).ok()?;
        tree.holds(&entries).then_some((job, at.max(0) as u64))
    })
}

/// The unit list of the latest job of STAGE at TREE that listed one, on C. A job whose listing failed kept only the reason
/// ([`Listed::off`]): its empty list is no list (a stage with no units to miss would be green).
pub(super) fn unit_list_in(c: &urdr::Connection, stage: &str, tree: &str) -> Option<Vec<UnitDef>> {
    let mut st = c
        .prepare("select body from job_listing where stage = ?1 and tree = ?2 order by rowid desc")
        .ok()?;
    let bodies = st
        .query_map([stage, tree], |r| r.get::<_, String>(0))
        .ok()?;
    for body in bodies {
        let listed = decode::<Listed>(&body.ok()?).ok()?;
        if listed.off.is_none() || !listed.units.is_empty() {
            return Some(listed.units);
        }
    }
    None
}

/// [`unit_list_in`] for a stage with a record for each unit and none for the project (output keys, a traced stage): a list
/// with no unit says nothing about the tree, so it is no list. An older hub kept such a list with no reason.
fn units_of_each(c: &urdr::Connection, stage: &str, tree: &str) -> Option<Vec<UnitDef>> {
    unit_list_in(c, stage, tree).filter(|units| !units.is_empty())
}

/// The lines of `jobs why` for the output keys of job JOB, on C: for each unit that has a key, the part that differs from
/// the unit's parts in the latest earlier job of the same stage that kept parts (`fixed`, `view`, or the programs by
/// path); for each unit that has none, its reason. First, for a run of any stage that records nothing, why.
pub fn output_why_in(c: &urdr::Connection, job: &str) -> Vec<String> {
    use forseti::why::{MissPart, miss_part};
    let Ok((stage, body)) = c.query_row(
        "select stage, body from job_listing where job = ?1",
        [job],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
    ) else {
        return vec![];
    };
    let Ok(now) = decode::<Listed>(&body) else {
        return vec![];
    };
    let mut lines: Vec<String> = now
        .off
        .iter()
        .map(|why| format!("no pass record for this run: {why}"))
        .chain(now.no_key.iter().map(|(u, why)| match why {
            // of the whole run, whatever its keys are
            forseti::unitkey::Unkeyed::NotListed(_) => {
                format!("no pass record for this run: {why}")
            }
            why => format!("output key of {u}: none ({why})"),
        }))
        .chain(hits_line(&now.hits))
        .collect();
    if now.parts.is_empty() {
        return lines;
    }
    // the latest other job of the stage that kept parts
    let mut earlier: Option<Listed> = None;
    if let Ok(mut st) = c.prepare(
        "select body from job_listing where stage = ?1 and job != ?2 order by rowid desc limit 20",
    ) && let Ok(rows) = st.query_map([&stage, job], |r| r.get::<_, String>(0))
    {
        for b in rows.flatten() {
            if let Ok(l) = decode::<Listed>(&b)
                && !l.parts.is_empty()
            {
                earlier = Some(l);
                break;
            }
        }
    }
    for (unit, parts) in &now.parts {
        let Some(old) = earlier.as_ref().and_then(|e| e.parts.get(unit)) else {
            lines.push(format!(
                "output key of {unit}: no earlier record to compare with"
            ));
            continue;
        };
        match miss_part(old, parts) {
            MissPart::Same => {}
            MissPart::Fixed => lines.push(format!(
                "output key of {unit}: the machine facts, the stage or the key rules differ from the last record"
            )),
            MissPart::View => lines.push(format!(
                "output key of {unit}: what its view shows of the tree differs from the last record"
            )),
            MissPart::Programs(paths) => lines.push(format!(
                "output key of {unit}: these programs differ from the last record: {}",
                paths.join(", ")
            )),
        }
    }
    lines
}

/// The keys of stage ID's units at TREE (its files FILES): what a job of it is judged by (`gate`: the keys `jobs green`
/// asks, any other the keys of every unit). None: the stage lists units and no job of it at this tree has listed them.
fn keys_at(
    c: &urdr::Connection,
    id: &StageId,
    tree: &str,
    files: &[forseti::passkey::TreeFile],
    gate: bool,
) -> Option<std::collections::BTreeMap<String, String>> {
    let units = if id.needs_listing() {
        unit_list_in(c, &id.digest(), tree)?
    } else {
        vec![]
    };
    Some(crate::runners::unitcache::metered(|steps| {
        if gate {
            id.gate_keys_steps(&units, files, steps)
        } else {
            id.unit_keys_steps(&units, files, steps)
        }
    }))
}

/// Every row of a unit's manifests is looked at when no `jobs.manifests-per-key` is at hand: the writer's prune keeps few.
const ALL_ROWS: usize = i64::MAX as usize;

/// The key of the whole-tree pass of a unit that can never be recorded: the tree id, never a manifest.
pub(super) fn tree_key(tree: &str) -> String {
    format!("tree:{tree}")
}

/// The traced stage ID's units at TREE, each with the pass that makes it green: the newest manifest that holds in FILES
/// under the fixed part of any of the key facts FACTS (a runner's), else the whole-tree pass of a unit that can never be
/// recorded and ran and passed at exactly TREE. None: no job listed the units at this tree.
fn traced_hits(
    c: &urdr::Connection,
    id: &StageId,
    tree: &str,
    files: &[forseti::passkey::TreeFile],
    facts: &[BTreeMap<String, String>],
) -> Option<BTreeMap<String, Option<(String, u64)>>> {
    let stage = id.digest();
    let by_tree = tree_key(tree);
    let mut hits = manifest_hits(c, id, tree, files, facts)?;
    for (unit, hit) in &mut hits {
        if hit.is_none() {
            *hit = pass_in(c, &stage, unit, &by_tree);
        }
    }
    Some(hits)
}

/// The traced stage ID's units at TREE that are green by the whole-tree pass and not by a manifest (what `jobs green`
/// names). None: no job listed the units at this tree.
fn by_tree_in(
    c: &urdr::Connection,
    id: &StageId,
    tree: &str,
    files: &[forseti::passkey::TreeFile],
    facts: &[BTreeMap<String, String>],
) -> Option<Vec<String>> {
    let stage = id.digest();
    let by_tree = tree_key(tree);
    Some(
        manifest_hits(c, id, tree, files, facts)?
            .into_iter()
            .filter(|(unit, hit)| hit.is_none() && pass_in(c, &stage, unit, &by_tree).is_some())
            .map(|(unit, _)| unit)
            .collect(),
    )
}

/// The traced stage ID's units at TREE (its listing, kept by a job of the stage) each with the newest manifest that holds
/// in FILES under the fixed part of any of the key facts FACTS (a runner's). None: no job listed the units at this tree.
fn manifest_hits(
    c: &urdr::Connection,
    id: &StageId,
    tree: &str,
    files: &[forseti::passkey::TreeFile],
    facts: &[BTreeMap<String, String>],
) -> Option<BTreeMap<String, Option<(String, u64)>>> {
    let stage = id.digest();
    let units = units_of_each(c, &stage, tree)?;
    let fixed: Vec<String> = facts.iter().filter_map(|f| id.fixed_part(f)).collect();
    let index = forseti::recorded::TreeIndex::of(files);
    Some(
        units
            .into_iter()
            .map(|u| {
                let hit = fixed
                    .iter()
                    .filter_map(|f| manifest_hit_in(c, &stage, &u.name, f, &index, ALL_ROWS))
                    .max_by_key(|(_, at)| *at);
                (u.name, hit)
            })
            .collect(),
    )
}

/// The output-keyed stage ID's units at TREE, each with the newest pass at its tree key under any of the key facts FACTS
/// (a runner's: its view program is in the scheme). None: no job listed the units at this tree.
fn output_hits(
    c: &urdr::Connection,
    id: &StageId,
    tree: &str,
    facts: &[BTreeMap<String, String>],
) -> Option<BTreeMap<String, Option<(String, u64)>>> {
    let stage = id.digest();
    let units = units_of_each(c, &stage, tree)?;
    let parts: Vec<(String, String)> = facts
        .iter()
        .filter_map(|f| Some((forseti::unitkey::scheme_of(f), id.fixed_part(f)?)))
        .collect();
    Some(
        units
            .into_iter()
            .map(|u| {
                let hit = parts
                    .iter()
                    .filter_map(|(scheme, fixed)| {
                        let key = forseti::unitkey::tree_key(scheme, fixed, tree, &u.name);
                        pass_in(c, &stage, &u.name, &key)
                    })
                    .max_by_key(|(_, at)| *at);
                (u.name, hit)
            })
            .collect(),
    )
}

/// The units of stage ID at TREE that have no pass at their key within MAX_AGE seconds of NOW, on C.
pub(super) fn green_in(
    c: &urdr::Connection,
    id: &StageId,
    tree: &str,
    files: &[forseti::passkey::TreeFile],
    now: u64,
    max_age: Option<u64>,
    facts: &[BTreeMap<String, String>],
) -> Option<Vec<String>> {
    if id.recorded.is_some() {
        // a traced stage has no declared pass and no max-age: a unit is green when a manifest holds at this tree
        let hits = traced_hits(c, id, tree, files, facts)?;
        return Some(
            hits.into_iter()
                .filter(|(_, hit)| hit.is_none())
                .map(|(unit, _)| unit)
                .collect(),
        );
    }
    if id.output.is_some() {
        // an output-keyed stage: a unit is green when a pass is at its tree key under the scheme and fixed part of any of
        // the runners' facts (the tree key is the level 1 key; the output key is what a level 2 skip answers by)
        let hits = output_hits(c, id, tree, facts)?;
        return Some(
            hits.into_iter()
                .filter(|(_, hit)| {
                    hit.as_ref()
                        .is_none_or(|at| !passkey::fresh_enough(at.1, now, max_age))
                })
                .map(|(unit, _)| unit)
                .collect(),
        );
    }
    let keys = keys_at(c, id, tree, files, true)?;
    let stage = id.digest();
    Some(
        keys.into_iter()
            .filter(|(unit, key)| {
                pass_in(c, &stage, unit, key)
                    .is_none_or(|(_, at)| !passkey::fresh_enough(at, now, max_age))
            })
            .map(|(unit, _)| unit)
            .collect(),
    )
}

/// The passes that answer a stage whole in place of a run: each unit has its own, which can be of another job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reused {
    /// The job of the newest pass, and its time.
    pub job: String,
    pub at: u64,
    /// How many other jobs the passes of the other units are of.
    pub others: usize,
}

/// The passes that answer stage ID at TREE whole, on C.
pub(super) fn reuse_in(
    c: &urdr::Connection,
    id: &StageId,
    tree: &str,
    files: &[forseti::passkey::TreeFile],
    facts: &[BTreeMap<String, String>],
) -> Option<Reused> {
    let hits: Vec<(String, u64)> = if id.recorded.is_some() {
        traced_hits(c, id, tree, files, facts)?
            .into_values()
            .collect::<Option<_>>()?
    } else if id.output.is_some() {
        output_hits(c, id, tree, facts)?
            .into_values()
            .collect::<Option<_>>()?
    } else {
        let stage = id.digest();
        keys_at(c, id, tree, files, false)?
            .iter()
            .map(|(unit, key)| pass_in(c, &stage, unit, key))
            .collect::<Option<_>>()?
    };
    // the first of the newest (`max_by_key` gives the last)
    let (job, at) = hits.iter().rev().max_by_key(|(_, at)| *at)?.clone();
    let jobs: std::collections::BTreeSet<&str> = hits.iter().map(|(j, _)| j.as_str()).collect();
    let others = jobs.len() - 1;
    Some(Reused { job, at, others })
}

#[cfg(test)]
mod tests {
    use super::super::phase::Site;
    use super::super::testkit::*;
    use super::*;
    use forseti::Role;
    use forseti::stage::KeyCfg;
    use proptest::prelude::*;

    mod forget;
    mod ok;
    mod rk;

    fn unit(name: &str, dir: &str) -> UnitDef {
        UnitDef {
            name: name.into(),
            dir: dir.into(),
            deps: vec![],
        }
    }

    fn stage(role: Role) -> StageId {
        StageId {
            project: "p1".into(),
            role,
            stage: "test".into(),
            entry_hash: "e".into(),
            toolchain: "tc".into(),
            env_stamp: "s".into(),
            arch: "x86_64".into(),
            key: KeyCfg {
                lists: true,
                ..KeyCfg::default()
            },
            ..StageId::default()
        }
    }

    fn files(a: &str, b: &str) -> Vec<forseti::passkey::TreeFile> {
        use forseti::passkey::TreeFile;
        vec![
            TreeFile::new("crates/a/lib.rs", 0o100644, a),
            TreeFile::new("crates/b/lib.rs", 0o100644, b),
        ]
    }

    fn units() -> Vec<UnitDef> {
        vec![unit("a", "crates/a"), unit("b", "crates/b")]
    }

    /// A stage job J of STAGE at TREE that ran on `local` and ended VERDICT with the passes of its units that passed
    /// at FILES (A and B: whether each unit passed).
    fn ran(
        s: &mut Store,
        j: &str,
        id: &StageId,
        tree: &str,
        f: &[forseti::passkey::TreeFile],
        (verdict, a, b): (Verdict, bool, bool),
        now: u64,
    ) {
        let mut job = job(j, &[]);
        job.stage = Some(StageRef {
            digest: id.digest(),
            tree: tree.into(),
        });
        s.submit(job, &ctx(now)).unwrap();
        s.apply(j, placed(Site::Local, 1, now), &ctx(now)).unwrap();
        s.put_listing(j, &units()).unwrap();
        let keys = id.unit_keys(&units(), f);
        let ev = Evidence {
            units: vec![
                UnitResult {
                    unit: "a".into(),
                    key: keys["a"].clone(),
                    passed: a,
                    tests: 3,
                    empty: false,
                },
                UnitResult {
                    unit: "b".into(),
                    key: keys["b"].clone(),
                    passed: b,
                    tests: 4,
                    empty: false,
                },
            ],
            ..Evidence::default()
        };
        s.apply_ended(j, verdict, &ev, None, &ctx(now)).unwrap();
    }

    // [D] pure (a file)
    #[test]
    fn a_pass_is_written_in_the_transaction_that_ends_the_job() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let mut s = store(b, dir.path());
            let id = stage(Role::Gate);
            let f = files("a1", "b1");
            ran(
                &mut s,
                "xj0",
                &id,
                "t1",
                &f,
                (Verdict::Red, true, false),
                200,
            );
            let keys = id.unit_keys(&units(), &f);
            let (job, at) = s
                .pass(&id.digest(), "a", &keys["a"])
                .expect("the unit that passed");
            assert_eq!((job.as_str(), at), ("xj0", 200));
            assert_eq!(
                s.pass(&id.digest(), "b", &keys["b"]),
                None,
                "the red unit has none"
            );
            // one transaction: the end and the pass; the job's own row says it ended
            assert!(s.get("xj0").unwrap().phase.ended().is_some());
            // a refused end writes no pass
            let ev = Evidence {
                units: vec![UnitResult {
                    unit: "b".into(),
                    key: keys["b"].clone(),
                    passed: true,
                    tests: 1,
                    empty: false,
                }],
                ..Evidence::default()
            };
            assert!(
                s.apply_ended("xj0", Verdict::Pass, &ev, None, &ctx(300))
                    .is_err(),
                "the job has ended"
            );
            assert_eq!(s.pass(&id.digest(), "b", &keys["b"]), None);
        })
        .unwrap();
    }

    // [D] pure (a file): an infra end, a timeout or a kill says nothing of its units
    #[test]
    fn an_end_that_is_not_a_pass_or_a_red_records_nothing() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let mut s = store(b, dir.path());
            let id = stage(Role::Author);
            let f = files("a1", "b1");
            let infra = Verdict::Infra("oom".into());
            ran(&mut s, "xj0", &id, "t1", &f, (infra, true, true), 200);
            let keys = id.unit_keys(&units(), &f);
            assert_eq!(s.pass(&id.digest(), "a", &keys["a"]), None);
        })
        .unwrap();
    }

    // [D] pure (a file): reuse is every unit with a pass at its key, nothing else
    #[test]
    fn a_stage_is_reused_only_when_every_unit_has_a_pass_at_its_key() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let mut s = store(b, dir.path());
            let id = stage(Role::Author);
            let f = files("a1", "b1");
            ran(
                &mut s,
                "xj0",
                &id,
                "t1",
                &f,
                (Verdict::Pass, true, true),
                200,
            );
            assert_eq!(s.reuse(&id, "t1", &f).map(|(j, _)| j), Some("xj0".into()));
            // b's file changed: its key moved, it has no pass there
            let g = files("a1", "b2");
            assert_eq!(s.reuse(&id, "t1", &g), None);
            // another stage identity never meets this one's passes: a changed env is another stage
            let other = StageId {
                entry_hash: "e2".into(),
                ..stage(Role::Author)
            };
            assert_eq!(s.reuse(&other, "t1", &f), None);
            // and a tree no job ran at has no listing, so it cannot be answered
            assert_eq!(s.reuse(&id, "t9", &f), None);
        })
        .unwrap();
    }

    // [D] pure (a file): the units' passes can be of two jobs: the answer names the newest and counts the other
    #[test]
    fn a_reuse_counts_the_other_jobs_whose_passes_answer() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let mut s = store(b, dir.path());
            let id = stage(Role::Author);
            let (f, g) = (files("a1", "b1"), files("a1", "b2"));
            let both = (Verdict::Pass, true, true);
            ran(&mut s, "xj0", &id, "t1", &f, both, 200);
            // only b's file changed, and only b ran
            let b_only = (Verdict::Pass, false, true);
            ran(&mut s, "xj1", &id, "t2", &g, b_only, 300);
            let ask = |tree: &str, files: &[forseti::passkey::TreeFile]| {
                let (id, tree, files) = (id.clone(), tree.to_string(), files.to_vec());
                s.read_sync(move |c| reuse_in(c, &id, &tree, &files, &[]))
                    .map(|r| (r.job, r.at, r.others))
            };
            assert_eq!(ask("t1", &f), Some(("xj0".into(), 200, 0)));
            assert_eq!(ask("t2", &g), Some(("xj1".into(), 300, 1)));
        })
        .unwrap();
    }

    // [D] pure (a file): a gate asks gate passes only
    #[test]
    fn an_authors_pass_is_no_gate_pass() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let mut s = store(b, dir.path());
            let author = stage(Role::Author);
            let gate = stage(Role::Gate);
            let f = files("a1", "b1");
            ran(
                &mut s,
                "xj0",
                &author,
                "t1",
                &f,
                (Verdict::Pass, true, true),
                200,
            );
            assert_eq!(s.green(&author, "t1", &f, 300, None), Some(vec![]));
            // the gate's stage has no job at the tree: no listing, so it must run
            assert_eq!(s.green(&gate, "t1", &f, 300, None), None);
            ran(
                &mut s,
                "xj1",
                &gate,
                "t1",
                &f,
                (Verdict::Pass, true, true),
                400,
            );
            assert_eq!(s.green(&gate, "t1", &f, 500, None), Some(vec![]));
        })
        .unwrap();
    }

    // [D] pure (a file)
    #[test]
    fn green_names_the_units_without_a_pass_and_counts_max_age() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let mut s = store(b, dir.path());
            let id = stage(Role::Gate);
            let f = files("a1", "b1");
            ran(
                &mut s,
                "xj0",
                &id,
                "t1",
                &f,
                (Verdict::Red, true, false),
                200,
            );
            assert_eq!(
                s.green(&id, "t1", &f, 250, None),
                Some(vec!["b".to_string()])
            );
            ran(
                &mut s,
                "xj1",
                &id,
                "t1",
                &f,
                (Verdict::Pass, true, true),
                300,
            );
            assert_eq!(s.green(&id, "t1", &f, 350, Some(100)), Some(vec![]));
            assert_eq!(
                s.green(&id, "t1", &f, 450, Some(100)),
                Some(vec!["a".to_string(), "b".to_string()]),
                "a pass older than max-age is missing"
            );
        })
        .unwrap();
    }

    // [D] pure (a file): a restart reads the passes and the list back; a prune takes them with their job
    #[test]
    fn passes_survive_a_restart_and_go_with_their_job() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let id = stage(Role::Gate);
            let f = files("a1", "b1");
            {
                let mut s = store(b, dir.path());
                ran(
                    &mut s,
                    "xj0",
                    &id,
                    "t1",
                    &f,
                    (Verdict::Pass, true, true),
                    200,
                );
            }
            let mut s = reload(b, dir.path());
            assert_eq!(s.green(&id, "t1", &f, 300, None), Some(vec![]));
            assert_eq!(s.unit_list(&id.digest(), "t1").map(|u| u.len()), Some(2));
            assert_eq!(s.prune(250).unwrap(), 1);
            assert_eq!(s.green(&id, "t1", &f, 300, None), None);
            let keys = id.unit_keys(&units(), &f);
            assert_eq!(s.pass(&id.digest(), "a", &keys["a"]), None);
        })
        .unwrap();
    }

    #[derive(Clone, Debug)]
    enum Op {
        /// A run of the gate stage at tree T (0..2), with each unit passing or not and the job ending as given.
        Run(u8, bool, bool, bool),
        Restart,
        Prune,
    }

    fn op() -> impl Strategy<Value = Op> {
        prop_oneof![
            (0u8..2, any::<bool>(), any::<bool>(), any::<bool>())
                .prop_map(|(t, a, b, r)| Op::Run(t, a, b, r)),
            Just(Op::Restart),
            Just(Op::Prune),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(48))]
        // [D] property: over any sequence of runs, restarts and prunes, `green(tree)` holds exactly when the store has a
        // gate pass for every unit of the stage's latest listing at the tree
        #[test]
        fn green_holds_exactly_when_the_store_has_a_gate_pass_for_every_unit(
            ops in proptest::collection::vec(op(), 1..12)
        ) {
            let dir = tempfile::tempdir().unwrap();
            let mut s = opened(dir.path());
            let id = stage(Role::Gate);
            let trees = [files("a1", "b1"), files("a2", "b2")];
            // the model: (tree, unit) -> the time of its pass; and the trees with a listing
            let mut model: std::collections::BTreeMap<(usize, &str), u64> =
                std::collections::BTreeMap::new();
            let mut listed = [false; 2];
            let mut n = 0u32;
            let mut now = 1_000u64;
            for op in ops {
                match op {
                    Op::Run(t, a, b, red) => {
                        n += 1;
                        now += 10;
                        let t = usize::from(t);
                        let v = if red { Verdict::Red } else { Verdict::Pass };
                        let name = format!("xj{n}");
                        ran(&mut s, &name, &id, &format!("t{t}"), &trees[t], (v, a, b), now);
                        listed[t] = true;
                        if a { model.insert((t, "a"), now); }
                        if b { model.insert((t, "b"), now); }
                    }
                    Op::Restart => s = reopened(dir.path()),
                    Op::Prune => {
                        // nothing is old enough to go: the cutoff is before the first run
                        s.prune(500).unwrap();
                    }
                }
                for t in 0..2 {
                    let got = s.green(&id, &format!("t{t}"), &trees[t], now, None);
                    if !listed[t] {
                        prop_assert_eq!(got, None);
                        continue;
                    }
                    let missing: Vec<String> = ["a", "b"]
                        .iter()
                        .filter(|u| !model.contains_key(&(t, **u)))
                        .map(|u| u.to_string())
                        .collect();
                    prop_assert_eq!(got, Some(missing));
                }
            }
        }
    }
}
