//! The check entity (runners rebuild, item 6). A check is the user's one request for several stages; its state is a view
//! of its stages' ends and nothing else:
//!
//! - [`CheckState::Open`] names the stage jobs that have not ended (its reason: what it waits for);
//! - [`CheckState::Ended`] is the check's end, with every stage's row, written in the same transaction as the end of the
//!   last stage job ([`Store::apply`]), together with the effect that tells it (the outbox's `check-ended`, delivered at
//!   least once, acknowledged by [`Store::told`]).
//!
//! A check the hub refused before it made a job (`CheckRec::refused`, a typed reason) has no stages: it is `Ended` from
//! the transaction that opens it, its verdict fail and its reason in its end.
//!
//! The one writer is the store: [`Store::open_check`] and the end of a stage job. Stopping a check is stopping its stage
//! jobs; it ends when they have. A restart reads the open checks back from the store and ends each whose stages all
//! ended meanwhile.

use super::super::checks::{CheckRec, JobEnd, StageRec, all_ended, finish};
use super::phase::Job;
use super::rows::{BadRow, Rows, read};
use super::store::{Store, attempt_of, db, decode, encode};
use super::testrows::{self, At};
use super::transition::Ctx;
use runstav::methods::runners::{CheckEnded, CheckRole, TestRow};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

#[cfg(test)]
use super::super::check::{wire_verdict, worst};

/// What a check row keeps of it: the check, and the ends of the stages a reused pass answered.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Held {
    rec: CheckRec,
    reused: BTreeMap<String, JobEnd>,
}

/// The kind of the outbox effect that tells a check's end; its payload is the check's id.
pub(super) const TOLD: &str = "check-ended";

/// When job ID ran and how it ended, as read in C: what its check's row shows without its test rows. None while it goes
/// on.
struct JobTimes {
    verdict: forseti::Verdict,
    machine: String,
    started: u64,
    ended: u64,
}

/// The end of job ID as read in C (the transaction that ends it, or the store's own connection): the machine its last
/// attempt ran on and when that attempt started are in its phase history.
fn job_times_in(c: &urdr::Connection, id: &str) -> Option<JobTimes> {
    let job = job_bare_in(c, id)?;
    let end = job.phase.ended()?;
    let events: Vec<(u64, super::phase::Phase)> = {
        let mut st = c
            .prepare("select at, phase from job_event where job = ?1 order by id")
            .ok()?;
        st.query_map([id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
            .ok()?
            .filter_map(|r| r.ok())
            .filter_map(|(at, p)| Some((at.max(0) as u64, decode(&p).ok()?)))
            .collect()
    };
    let last = events.iter().rev().find_map(|(_, p)| attempt_of(p));
    let started = events
        .iter()
        .find(|(_, p)| last.is_some() && attempt_of(p) == last)
        .map_or(end.at, |(at, _)| *at);
    let machine = match &end.how {
        super::phase::How::Ran(site) => site.name().to_string(),
        _ => events
            .iter()
            .rev()
            .find_map(|(_, p)| p.site())
            .map(|s| s.name().to_string())
            .unwrap_or_default(),
    };
    Some(JobTimes {
        verdict: end.verdict.clone(),
        machine,
        started,
        ended: end.at,
    })
}

/// How job ID ended, with its test rows: [`job_times_in`] and what its tests said. None while it goes on.
fn job_end_in(c: &urdr::Connection, id: &str) -> Option<JobEnd> {
    let times = job_times_in(c, id)?;
    let kept = c
        .query_row(
            "select ran, failed, rows from job_tests where job = ?1",
            [id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .ok();
    let tests = kept
        .as_ref()
        .map(|(a, b, _)| (((*a).max(0)) as u32, ((*b).max(0)) as u32));
    let rows: Vec<TestRow> = kept
        .and_then(|(_, _, rows)| super::testrows::rows(c, decode(&rows).ok()?).ok())
        .unwrap_or_default();
    Some(JobEnd {
        verdict: times.verdict,
        tests,
        machine: times.machine,
        started: times.started,
        ended: times.ended,
        log: None,
        rows,
    })
}

/// The lines that `jobs check` prints and writes for stage STAGE of job JOB, on C: why its units have no pass record
/// ([`super::recorded::warnings_in`]), that the listing of its units failed (so nobody looks for a failed test), and that
/// no test matched FILTER, the selector that the check asked for.
pub fn said_in(c: &urdr::Connection, job: &str, stage: &str, filter: Option<&str>) -> Vec<String> {
    let mut lines: Vec<String> = no_evidence_in(c, job, filter)
        .map(|why| format!("{stage}: {why}"))
        .into_iter()
        .collect();
    lines.extend(super::recorded::warnings_in(c, job, stage));
    lines
}

/// Why job JOB is red with no evidence at all, on C: its listing failed (the runner's words), or no test matched FILTER.
fn no_evidence_in(c: &urdr::Connection, job: &str, filter: Option<&str>) -> Option<String> {
    use forseti::Verdict as V;
    let row = job_bare_in(c, job)?;
    let end = row.phase.ended()?;
    if let Some(super::phase::Failure::Step { tail, .. }) = &end.failure
        && tail
            .first()
            .is_some_and(|l| l.starts_with(forseti::classify::LISTING))
    {
        return Some(tail.join(": "));
    }
    // its own reason says it: no test could run
    if matches!(
        end.failure,
        Some(super::phase::Failure::DoesNotCompile { .. })
    ) {
        return None;
    }
    let filter = filter?;
    if row.spec.expect.min_ran.is_none() || !matches!(end.verdict, V::Red | V::Suspect(_)) {
        return None;
    }
    let ran = c.query_row("select ran from job_tests where job = ?1", [job], |r| {
        r.get::<_, i64>(0)
    });
    (ran.unwrap_or(0) == 0).then(|| format!("no test ran with the filter `{filter}`"))
}

/// The state of check H as C reads it: its end when every stage ended, else the stages still going on.
fn state_in(c: &urdr::Connection, h: &Held) -> CheckState {
    // a refused check made no job: it ends where it opens, with its reason
    if h.rec.refused.is_some() {
        return CheckState::Ended(finish(&h.rec, &BTreeMap::new()));
    }
    match all_ended(&h.rec, &h.reused, &|j| job_end_in(c, j)) {
        Some(ends) => CheckState::Ended(finish(&h.rec, &ends)),
        None => CheckState::Open {
            waiting: h
                .rec
                .stages
                .iter()
                .filter(|s| !h.reused.contains_key(&s.job) && job_end_in(c, &s.job).is_none())
                .map(|s| s.job.clone())
                .collect(),
        },
    }
}

/// The checks that SQL selects (`id, rec, ended`; its `?1` is ARGS) as C has them, each with its end when it has one. A
/// row that cannot be read is left out and added to BAD: the start says it once, and the other checks go on.
fn held_rows(
    c: &urdr::Connection,
    sql: &str,
    args: &[&str],
    bad: &mut Vec<BadRow>,
) -> villa::Result<Vec<(Held, Option<CheckEnded>)>> {
    let q = Rows {
        table: "job_check",
        keys: 1,
        sql,
        then: "the check is not shown, and its end is not told",
    };
    read(c, &q, args, bad, |r| {
        let held = testrows::read_in(c, At::Rec, &r.col::<String>(1)?)?;
        let ended = r.col::<Option<String>>(2)?;
        let ended = ended.map(|e| testrows::read_in(c, At::Ended, &e));
        Ok((held, ended.transpose()?))
    })
}

/// The open checks, the oldest first.
const OPEN: &str = "select id, rec, ended from job_check where ended is null order by seq";

/// The id of every check on C. The open ones are read too, so that a start says which of them cannot be (BAD).
pub(super) fn ids_in(
    c: &urdr::Connection,
    bad: &mut Vec<BadRow>,
) -> villa::Result<BTreeSet<String>> {
    held_rows(c, OPEN, &[], bad)?;
    let q = Rows {
        table: "job_check",
        keys: 1,
        sql: "select id from job_check",
        then: "the check is not known",
    };
    Ok(read(c, &q, &[], bad, |r| r.col(0))?.into_iter().collect())
}

/// Job ID as the store's row on C has it, without its artifact lists ([`super::blobs::decode_job_bare`]); none for a row
/// that is gone or cannot be read, which the log says.
fn job_bare_in(c: &urdr::Connection, id: &str) -> Option<Job> {
    job_bare_of(c, id)
        .inspect_err(|e| tracing::warn!("job {id}: its row was not read: {e}"))
        .ok()
        .flatten()
}

/// [`job_bare_in`] for a list of jobs. None for a job with no row; a row that cannot be read is an error. A job read
/// here is never written back: its lists are empty.
pub(super) fn job_bare_of(c: &urdr::Connection, id: &str) -> villa::Result<Option<Job>> {
    use urdr::sql::OptionalExtension;
    let body: Option<String> = c
        .query_row("select body from job where id = ?1", [id], |r| r.get(0))
        .optional()
        .map_err(db)?;
    body.map(|body| super::blobs::decode_job_bare(c, &body))
        .transpose()
}

/// The jobs to stop because one of ENDED (which ended in transaction TX) says that its tree does not compile: the stages of
/// its OPEN checks with the same `compiles` ([`crate::runners::check::PackJob::compiles`]) that go on, the last one first (a
/// stage follows those it needs, so none starts because of a stop). Not of a gate, which shows everything in one run, and
/// not a job that another open check waits for.
fn early_stops(
    tx: &urdr::Connection,
    ended: &[String],
    open: &[(Held, Option<CheckEnded>)],
) -> Vec<(String, super::phase::By)> {
    let mut out: Vec<(String, super::phase::By)> = vec![];
    for id in ended {
        let of: Vec<&Held> = open
            .iter()
            .map(|(h, _)| h)
            .filter(|h| h.rec.stages.iter().any(|s| s.job == *id))
            .collect();
        if of.is_empty() {
            continue;
        }
        let Some(red) = job_bare_in(tx, id).filter(|j| {
            let failure = j.phase.ended().and_then(|e| e.failure.as_ref());
            matches!(failure, Some(super::phase::Failure::DoesNotCompile { .. }))
                && !j.compiles().is_empty()
        }) else {
            continue;
        };
        for h in of.iter().filter(|h| h.rec.role != CheckRole::Gate) {
            let Some(said) = h.rec.stages.iter().find(|s| s.job == *id) else {
                continue;
            };
            for s in h.rec.stages.iter().rev() {
                let shared_with = |(o, _): &(Held, Option<CheckEnded>)| {
                    o.rec.check != h.rec.check && o.rec.stages.iter().any(|x| x.job == s.job)
                };
                if h.reused.contains_key(&s.job)
                    || out.iter().any(|(j, _)| *j == s.job)
                    || open.iter().any(shared_with)
                {
                    continue;
                }
                if job_bare_in(tx, &s.job)
                    .is_some_and(|j| j.phase.ended().is_none() && j.compiles() == red.compiles())
                {
                    out.push((
                        s.job.clone(),
                        super::phase::By::DoesNotCompile {
                            stage: said.stage.clone(),
                            job: id.clone(),
                        },
                    ));
                }
            }
        }
    }
    out
}

/// The jobs ENDED ended in transaction TX: every open check one of them is a stage of, whose stages have all ended now,
/// ends in the same transaction, with the effect that tells it (the outbox's `check-ended`).
///
/// This runs in the writer's transaction. The ends it makes are given to the owner through SHARED, which the owner takes
/// after the ack of the batch that holds them.
pub(super) fn end_checks(
    tx: &urdr::Connection,
    ended: &[String],
    shared: &super::writer::Shared,
) -> villa::Result<()> {
    if ended.is_empty() {
        return Ok(());
    }
    let open = held_rows(tx, OPEN, &[], &mut vec![])?;
    for (job, by) in early_stops(tx, ended, &open) {
        shared.push_stop(job, by);
    }
    for (h, _) in open {
        if !h.rec.stages.iter().any(|s| ended.contains(&s.job)) {
            continue;
        }
        shared.touch(&h.rec.check);
        if let CheckState::Ended(done) = state_in(tx, &h) {
            tx.execute(
                "update job_check set ended = ?2 where id = ?1",
                (&h.rec.check, testrows::keep_in(tx, At::Ended, &done)?),
            )
            .map_err(db)?;
            urdr::outbox::put(
                tx,
                super::publish::STORE,
                TOLD,
                &encode(&h.rec.check)?,
                urdr::outbox::Delivery::AtLeastOnce,
                done.stages.iter().map(|s| s.ended).max().unwrap_or(0),
            )
            .map_err(db)?;
            shared.push_ended(done);
        }
    }
    Ok(())
}

/// A check as `jobs/check-state` shows it: its record, its state, how each stage's job ended (by job id), and the warning
/// lines of each stage's recording (by job id: where the declared key misses reads, recorded keys).
pub type CheckView = (
    CheckRec,
    CheckState,
    BTreeMap<String, Option<JobEnd>>,
    BTreeMap<String, Vec<String>>,
    // the phase rows of each stage's job, as lines (by job id; `super::phase_rows`)
    BTreeMap<String, Vec<String>>,
);

/// The checks that ended and were not told yet, on C, oldest first: what a start reads. An effect that names no check, or
/// a check that cannot be read, goes to BAD.
pub(super) fn untold_in(
    c: &urdr::Connection,
    bad: &mut Vec<BadRow>,
) -> villa::Result<Vec<CheckEnded>> {
    let q = Rows {
        table: "outbox",
        keys: 2,
        sql: "select kind, effect_id, payload from outbox \
              where store = ?1 and kind = ?2 and state = 'pending' order by effect_id",
        then: "the end of its check is not told",
    };
    let ids = read(c, &q, &[super::publish::STORE, TOLD], bad, |r| {
        decode::<String>(&r.col::<String>(2)?)
    })?;
    let mut out = vec![];
    for id in ids {
        if let Some((_, CheckState::Ended(done))) = one_in(c, &id, bad)? {
            out.push(done);
        }
    }
    Ok(out)
}

/// Check ID on C, with its state; none when no row has the id, or the row goes to BAD.
fn one_in(
    c: &urdr::Connection,
    id: &str,
    bad: &mut Vec<BadRow>,
) -> villa::Result<Option<(Held, CheckState)>> {
    let sql = "select id, rec, ended from job_check where id = ?1";
    let one = held_rows(c, sql, &[id], bad)?.pop();
    Ok(one.map(|(held, ended)| {
        let state = ended.map_or_else(|| state_in(c, &held), CheckState::Ended);
        (held, state)
    }))
}

/// [`one_in`] for a reader that has the start's word on the bad rows.
#[cfg(any(test, feature = "test-support"))]
pub(super) fn check_in(c: &urdr::Connection, id: &str) -> Option<(CheckRec, CheckState)> {
    let (held, state) = one_in(c, id, &mut vec![]).ok()??;
    Some((held.rec, state))
}

/// What the hub says of each stage of check H beside its verdict, on C, by job (a stage with nothing to say is left out):
/// the lines of [`said_in`], then how many tests ran and how many the pass records hold.
fn said_of(c: &urdr::Connection, h: &Held) -> BTreeMap<String, Vec<String>> {
    h.rec
        .stages
        .iter()
        .map(|s| {
            let mut lines = said_in(c, &s.job, &s.stage, s.filter.as_deref());
            let reused = h.reused.contains_key(&s.job).then_some(&*h.rec.tree);
            // the counts are those of an end: a job that goes on has its listing already and its tests not yet
            let ended = "select ended_at is not null from job where id = ?1";
            if c.query_row(ended, [&s.job], |r| r.get(0)).unwrap_or(false) {
                lines.extend(super::passes::counted_in(c, &s.job, &s.stage, reused));
            }
            (s.job.clone(), lines)
        })
        .filter(|(_, lines)| !lines.is_empty())
        .collect()
}

/// The row operation that opens check REC: its row, and its end at once when no stage is left to wait for.
fn open_op(
    rec: CheckRec,
    reused: BTreeMap<String, JobEnd>,
    at: u64,
    shared: Arc<super::writer::Shared>,
) -> villa::Result<super::writer::RowOp> {
    let held = Held { rec, reused };
    Ok(super::store::row_op(move |tx| {
        let body = testrows::keep_in(tx, At::Rec, &held)?;
        tx.execute(
            "insert into job_check(id, seq, rec, ended) \
             values (?1, (select coalesce(max(seq), 0) + 1 from job_check), ?2, null)",
            (&held.rec.check, &body),
        )
        .map_err(db)?;
        shared.touch(&held.rec.check);
        if let CheckState::Ended(done) = state_in(tx, &held) {
            tx.execute(
                "update job_check set ended = ?2 where id = ?1",
                (&held.rec.check, testrows::keep_in(tx, At::Ended, &done)?),
            )
            .map_err(db)?;
            urdr::outbox::put(
                tx,
                super::publish::STORE,
                TOLD,
                &encode(&held.rec.check)?,
                urdr::outbox::Delivery::AtLeastOnce,
                at,
            )
            .map_err(db)?;
            shared.push_ended(done);
        }
        Ok(())
    }))
}

/// One stage of a check as the checks list reads it.
#[derive(Clone, Debug, PartialEq)]
pub struct ListedStage {
    pub stage: String,
    pub job: String,
    pub needs: Vec<String>,
    /// A reused pass answered it: no job ran.
    pub reused: bool,
    /// How it ended: its wire verdict, when it started and when it ended; none while it goes on.
    pub end: Option<(runstav::methods::runners::Verdict, u64, u64)>,
}

/// One check as the checks list reads it: its record and each stage's end.
#[derive(Clone, Debug, PartialEq)]
pub struct Listed {
    pub rec: CheckRec,
    pub open: bool,
    pub stages: Vec<ListedStage>,
}

/// What the list reads of a check row's record. The test rows of a reused end are not read: they are most of the text
/// of a check, and a list shows none.
#[derive(Deserialize)]
struct HeldTimes {
    rec: CheckRec,
    reused: BTreeMap<String, ReusedTimes>,
}

#[derive(Deserialize)]
struct ReusedTimes {
    verdict: forseti::Verdict,
    started: u64,
    ended: u64,
}

/// The same of a check's end.
#[derive(Deserialize)]
struct EndedTimes {
    stages: Vec<StageTimes>,
}

#[derive(Deserialize)]
struct StageTimes {
    job: String,
    verdict: runstav::methods::runners::Verdict,
    started: u64,
    ended: u64,
}

/// Every open check of C and the last LIMIT ended ones, newest first within each.
pub(super) fn listing_in(c: &urdr::Connection, limit: usize) -> villa::Result<Vec<Listed>> {
    let mut out = vec![];
    for (open, n) in [(true, i64::MAX), (false, limit as i64)] {
        let sql = format!(
            "select id, rec, ended from job_check where ended is {} null order by seq desc limit {n}",
            if open { "" } else { "not" }
        );
        let q = Rows {
            table: "job_check",
            keys: 1,
            sql: &sql,
            then: "the check is not shown",
        };
        let rows = read(c, &q, &[], &mut vec![], |r| {
            let held: HeldTimes = decode(&r.col::<String>(1)?)?;
            let done = r.col::<Option<String>>(2)?;
            let done: Option<EndedTimes> = done.map(|e| decode(&e)).transpose()?;
            Ok((held, done))
        })?;
        for (held, done) in rows {
            let stages = held
                .rec
                .stages
                .iter()
                .map(|s| {
                    let reused = held.reused.get(&s.job);
                    let end = match &done {
                        Some(d) => d
                            .stages
                            .iter()
                            .find(|x| x.job == s.job)
                            .map(|x| (x.verdict, x.started, x.ended)),
                        None => reused
                            .map(|e| (e.verdict.clone(), e.started, e.ended))
                            .or_else(|| {
                                job_times_in(c, &s.job).map(|t| (t.verdict, t.started, t.ended))
                            })
                            .map(|(v, started, ended)| {
                                (super::super::check::wire_verdict(&v), started, ended)
                            }),
                    };
                    ListedStage {
                        stage: s.stage.clone(),
                        job: s.job.clone(),
                        needs: s.needs.clone(),
                        reused: reused.is_some(),
                        end,
                    }
                })
                .collect();
            out.push(Listed {
                rec: held.rec,
                open,
                stages,
            });
        }
    }
    Ok(out)
}

/// A check's one state.
#[derive(Clone, Debug, PartialEq)]
pub enum CheckState {
    /// The stage jobs not ended yet (at least one).
    Open { waiting: Vec<String> },
    /// Every stage ended: the check's end.
    Ended(CheckEnded),
}

impl Store {
    /// Job JOB's test rows: RAN of them ran, FAILED did not pass, ROWS each by name and verdict. Kept beside the job,
    /// for its stage's row.
    pub fn put_tests(
        &mut self,
        job: &str,
        ran: u32,
        failed: u32,
        rows: &[TestRow],
    ) -> villa::Result<()> {
        let (job, rows) = (job.to_string(), rows.to_vec());
        self.stage_op(super::store::row_op(move |tx| {
            let body = encode(&testrows::keep(tx, &rows)?)?;
            tx.execute(
                "insert or replace into job_tests(job, ran, failed, rows) values (?1, ?2, ?3, ?4)",
                (&job, ran, failed, &body),
            )
            .map_err(db)?;
            Ok(())
        }));
        Ok(())
    }

    /// How job ID ended, as a check's stage row says it (none while it goes on): its end, the machine its last attempt
    /// ran on and when that attempt started (its phase history), and its test rows. The writer reads it, after the commit
    /// of the batch before it.
    pub fn job_end_later(&mut self, id: &str) -> super::store::Later<Option<JobEnd>> {
        let id = id.to_string();
        self.later(move |c| job_end_in(c, &id))
    }

    /// A check REC is under way. REUSED: the stages a pass answered (no job ran them), by job id. It ends at once when no
    /// stage is left to wait for. A check whose id the store holds is refused.
    pub fn open_check(
        &mut self,
        rec: &CheckRec,
        reused: &BTreeMap<String, JobEnd>,
        ctx: &Ctx,
    ) -> villa::Result<()> {
        if self.checks.contains(&rec.check) {
            return Err(villa::Error::invalid(format!(
                "check {} is in the store already",
                rec.check
            )));
        }
        let op = open_op(
            rec.clone(),
            reused.clone(),
            ctx.now,
            self.writer_shared().clone(),
        )?;
        self.note_check(&rec.check);
        self.stage_op(op);
        Ok(())
    }

    /// Job AGAIN builds again what the check of job FOR's stage lost: it is a stage of each open check that has FOR, so the
    /// check shows it and waits for it. A check that has it already keeps it.
    pub fn build_again(&mut self, for_: &str, lost: &str, again: &str) {
        let (for_, lost, again) = (for_.to_string(), lost.to_string(), again.to_string());
        let shared = self.writer_shared().clone();
        self.stage_op(super::store::row_op(move |tx| {
            for (mut h, _) in held_rows(tx, OPEN, &[], &mut vec![])? {
                let has = |id: &str| h.rec.stages.iter().any(|s| s.job == id);
                if !has(&for_) || has(&again) {
                    continue;
                }
                let first = h.rec.stages.iter().find(|s| s.job == lost);
                let row = StageRec {
                    stage: first.map_or_else(
                        || "build-again".to_string(),
                        |s| format!("{}-again", s.stage),
                    ),
                    job: again.clone(),
                    command: first.and_then(|s| s.command.clone()),
                    filter: first.and_then(|s| s.filter.clone()),
                    needs: vec![],
                };
                h.rec.stages.push(row);
                tx.execute(
                    "update job_check set rec = ?2 where id = ?1",
                    (&h.rec.check, testrows::keep_in(tx, At::Rec, &h)?),
                )
                .map_err(db)?;
                shared.touch(&h.rec.check);
            }
            Ok(())
        }));
    }

    /// Check ID, with its state and how each of its stages' jobs ended, read by the writer after the commit of the batch
    /// before it.
    pub fn check_later(&mut self, id: &str) -> super::store::Later<Option<CheckView>> {
        let id = id.to_string();
        self.later(move |c| {
            let (held, state) = one_in(c, &id, &mut vec![]).ok()??;
            let warnings = said_of(c, &held);
            let rec = held.rec;
            let ends = rec
                .stages
                .iter()
                .map(|s| (s.job.clone(), job_end_in(c, &s.job)))
                .collect();
            let now = crate::clock::wall_secs() as u64;
            let phases = rec
                .stages
                .iter()
                .map(|s| (s.job.clone(), super::phase_rows::lines_in(c, &s.job, now)))
                .filter(|(_, p)| !p.is_empty())
                .collect();
            Some((rec, state, ends, warnings, phases))
        })
    }

    /// Every open check and the last LIMIT ended ones, with how each stage's job ended, read by the writer after the
    /// commit of the batch before it.
    pub fn listing_later(&mut self, limit: usize) -> super::store::Later<Vec<Listed>> {
        self.later(move |c| match listing_in(c, limit) {
            Ok(l) => l,
            Err(e) => {
                tracing::warn!("runners: the checks list: {}", e.message());
                vec![]
            }
        })
    }

    /// Check ID's end was told: acknowledged. A second call changes nothing.
    pub fn told(&mut self, id: &str) -> villa::Result<()> {
        self.forget_untold(id);
        self.settle_row(TOLD, &encode(&id)?)
    }

    /// Whether the store holds check ID (opened here, in memory).
    pub fn has_check(&self, id: &str) -> bool {
        self.checks.contains(id)
    }
}

/// The readers the tests of the store itself use: the writer answers after the batches before.
#[cfg(any(test, feature = "test-support"))]
impl Store {
    /// How job ID ended, as a check's stage row says it.
    pub fn job_end(&self, id: &str) -> Option<JobEnd> {
        let id = id.to_string();
        self.read_sync(move |c| job_end_in(c, &id))
    }

    /// Check ID, with its state.
    pub fn check(&self, id: &str) -> Option<(CheckRec, CheckState)> {
        let id = id.to_string();
        self.read_sync(move |c| check_in(c, &id))
    }

    /// The checks the store holds that have not ended, by id.
    pub fn open_checks(&self) -> Vec<(CheckRec, CheckState)> {
        self.read_sync(|c| {
            held_rows(c, OPEN, &[], &mut vec![])
                .unwrap_or_default()
                .into_iter()
                .map(|(h, _)| {
                    let state = state_in(c, &h);
                    (h.rec, state)
                })
                .collect()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::phase::Site;
    use super::super::testkit::*;
    use super::super::transition::Event;
    use super::*;
    use forseti::Verdict;
    use proptest::prelude::*;
    use runstav::methods::runners::{CheckRole, Verdict as Wire};

    fn rec(check: &str, jobs: &[&str]) -> CheckRec {
        CheckRec {
            check: check.into(),
            project: "p1".into(),
            tree: "t1".into(),
            commit: None,
            worktree: None,
            tag: None,
            role: CheckRole::Gate,
            stages: jobs
                .iter()
                .map(|j| StageRec {
                    stage: format!("s-{j}"),
                    job: j.to_string(),
                    command: None,
                    filter: None,
                    needs: vec![],
                })
                .collect(),
            artifacts: vec![],
            submitter: "user".into(),
            pipeline: vec![],
            refused: None,
        }
    }

    fn ready(s: &mut Store, ids: &[&str]) {
        for id in ids {
            s.submit(job(id, &[]), &ctx(100)).unwrap();
            s.apply(id, placed(Site::Local, 1, 101), &ctx(101)).unwrap();
        }
    }

    fn end(s: &mut Store, id: &str, v: Verdict, at: u64) {
        s.apply(id, Event::verdict(v), &ctx(at)).unwrap();
    }

    fn waiting(s: &Store, check: &str) -> Option<Vec<String>> {
        match s.check(check)?.1 {
            CheckState::Open { waiting } => Some(waiting),
            CheckState::Ended(_) => None,
        }
    }

    // [D] pure (a file, D8): the change a stage job's commit publishes names its check too, the end of the last stage
    // included; a job of no check names none
    #[test]
    fn a_check_change_names_the_check_on_the_bus() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let mut s = store(b, dir.path());
            let bus = straumr::Bus::new(straumr::Limits::default());
            s.publish_to(bus.clone());
            let mut sub = bus.subscribe([straumr::Cursor {
                store: straumr::StoreId::from(super::super::publish::STORE),
                instance_id: s.instance_id(),
                version: 0,
            }]);
            let checks_heard = |sub: &mut straumr::Subscription| -> Vec<Vec<String>> {
                std::iter::from_fn(|| sub.try_next())
                    .filter_map(|d| match d {
                        straumr::Delivery::Change(c) => match c.delta {
                            straumr::Delta::Jobs { checks, .. } => {
                                Some(checks.into_iter().collect())
                            }
                            _ => None,
                        },
                        straumr::Delivery::Resync(_) => None,
                    })
                    .collect()
            };
            ready(&mut s, &["xj0", "xj1"]);
            assert!(
                checks_heard(&mut sub).iter().all(Vec::is_empty),
                "no check yet"
            );
            s.open_check(&rec("c1", &["xj0"]), &BTreeMap::new(), &ctx(101))
                .unwrap();
            end(&mut s, "xj0", Verdict::Pass, 110);
            let got = checks_heard(&mut sub);
            assert!(
                got.iter().any(|c| c == &["c1".to_string()]),
                "the end of its stage names the check: {got:?}"
            );
            end(&mut s, "xj1", Verdict::Pass, 111);
            let got = checks_heard(&mut sub);
            assert!(
                got.iter().all(Vec::is_empty),
                "a job of no check names none: {got:?}"
            );
        })
        .unwrap();
    }

    // [D] pure (a file): the state is a view of the stages' ends, written with the end of the last one
    #[test]
    fn a_check_ends_in_the_transaction_that_ends_its_last_stage() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let mut s = store(b, dir.path());
            ready(&mut s, &["xj0", "xj1"]);
            s.open_check(&rec("c1", &["xj0", "xj1"]), &BTreeMap::new(), &ctx(101))
                .unwrap();
            assert_eq!(
                waiting(&s, "c1"),
                Some(vec!["xj0".to_string(), "xj1".to_string()])
            );
            end(&mut s, "xj0", Verdict::Pass, 110);
            assert_eq!(waiting(&s, "c1"), Some(vec!["xj1".to_string()]));
            assert!(s.untold().is_empty(), "not over yet");
            s.put_tests("xj1", 5, 2, &[]).unwrap();
            end(&mut s, "xj1", Verdict::Red, 120);
            let (_, state) = s.check("c1").unwrap();
            let CheckState::Ended(done) = state else {
                panic!("the last stage ended: {state:?}");
            };
            assert_eq!(done.verdict, Wire::Fail, "the worst of its stages");
            assert_eq!(
                done.stages
                    .iter()
                    .map(|r| (r.job.as_str(), r.verdict, r.tests))
                    .collect::<Vec<_>>(),
                vec![("xj0", Wire::Pass, None), ("xj1", Wire::Fail, Some((5, 2)))]
            );
            assert_eq!(done.stages[1].machine, "local");
            assert_eq!((done.stages[1].started, done.stages[1].ended), (101, 120));
            assert_eq!(s.untold(), vec![done.clone()]);
            s.told("c1").unwrap();
            s.told("c1").unwrap();
            assert!(s.untold().is_empty(), "told once");
            assert!(s.open_checks().is_empty());
        })
        .unwrap();
    }

    // [D] pure (a file): a stage's end carries each test by name, the command and the filter of the stage, and the hash
    // of the names it listed (the same names in any order are one set)
    #[test]
    fn a_stage_row_carries_its_tests_by_name_its_command_and_its_filter() {
        saman::entry(|b| {
            use runstav::methods::runners::TestVerdict;
            let dir = tempfile::tempdir().unwrap();
            let mut s = store(b, dir.path());
            ready(&mut s, &["xj0", "xj1", "xj2"]);
            let row = |n: &str, v| TestRow {
                name: n.into(),
                verdict: v,
            };
            let rows = vec![
                row("a::b", TestVerdict::Pass),
                row("c::d", TestVerdict::Fail),
            ];
            let mut r = rec("c1", &["xj0"]);
            r.stages[0].command = Some("cargo nextest run".into());
            r.stages[0].filter = Some("test(b)".into());
            s.open_check(&r, &BTreeMap::new(), &ctx(101)).unwrap();
            s.put_tests("xj0", 2, 1, &rows).unwrap();
            end(&mut s, "xj0", Verdict::Red, 120);
            // the same two names the other way round, and another set
            s.open_check(&rec("c2", &["xj1"]), &BTreeMap::new(), &ctx(101))
                .unwrap();
            let reversed: Vec<TestRow> = rows.iter().rev().cloned().collect();
            s.put_tests("xj1", 2, 1, &reversed).unwrap();
            end(&mut s, "xj1", Verdict::Red, 121);
            s.open_check(&rec("c3", &["xj2"]), &BTreeMap::new(), &ctx(101))
                .unwrap();
            s.put_tests("xj2", 1, 0, &rows[..1]).unwrap();
            end(&mut s, "xj2", Verdict::Pass, 122);
            let ended = |c: &str| match s.check(c).unwrap().1 {
                CheckState::Ended(e) => e.stages[0].clone(),
                CheckState::Open { .. } => panic!("{c} is open"),
            };
            let first = ended("c1");
            assert_eq!(first.rows, rows);
            assert_eq!(first.command.as_deref(), Some("cargo nextest run"));
            assert_eq!(first.filter.as_deref(), Some("test(b)"));
            let set = first.test_set.clone().expect("the hash of the names");
            assert_eq!(ended("c2").test_set.as_deref(), Some(set.as_str()));
            assert_ne!(ended("c3").test_set, Some(set));
            assert!(ended("c3").command.is_none());
        })
        .unwrap();
    }

    // [D] pure (a file): a stage a pass answered has no job; a check of such stages only ends at once
    #[test]
    fn reused_stages_answer_without_a_job_and_a_check_of_only_those_ends_at_once() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let mut s = store(b, dir.path());
            let reused = |v| JobEnd {
                verdict: v,
                tests: Some((3, 0)),
                machine: "r1".into(),
                started: 50,
                ended: 60,
                log: None,
                rows: vec![],
            };
            let only = BTreeMap::from([("xj9".to_string(), reused(Verdict::Pass))]);
            s.open_check(&rec("c1", &["xj9"]), &only, &ctx(101))
                .unwrap();
            let state = s.check("c1").unwrap().1;
            assert!(matches!(state, CheckState::Ended(ref e) if e.verdict == Wire::Pass));
            assert_eq!(s.untold().len(), 1);
            // a mix: it waits for the job only
            ready(&mut s, &["xj0"]);
            let mix = BTreeMap::from([("xj8".to_string(), reused(Verdict::Pass))]);
            s.open_check(&rec("c2", &["xj8", "xj0"]), &mix, &ctx(102))
                .unwrap();
            assert_eq!(waiting(&s, "c2"), Some(vec!["xj0".to_string()]));
            end(&mut s, "xj0", Verdict::Pass, 110);
            assert!(matches!(s.check("c2").unwrap().1, CheckState::Ended(_)));
            assert!(
                s.open_check(&rec("c2", &["xj0"]), &BTreeMap::new(), &ctx(111))
                    .is_err(),
                "a check's id is its own"
            );
        })
        .unwrap();
    }

    // [D] pure (a file): what a check says of its stages has the count of the tests that ran; a stage with none says nothing
    #[test]
    fn a_check_says_how_many_tests_its_stages_ran() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let mut s = store(b, dir.path());
            ready(&mut s, &["xj0", "xj1"]);
            s.open_check(&rec("c1", &["xj0", "xj1"]), &BTreeMap::new(), &ctx(101))
                .unwrap();
            end(&mut s, "xj0", Verdict::Pass, 110);
            s.put_tests("xj1", 5, 0, &[]).unwrap();
            end(&mut s, "xj1", Verdict::Pass, 120);
            let said =
                s.read_sync(|c| said_of(c, &one_in(c, "c1", &mut vec![]).unwrap().unwrap().0));
            let want = [("xj1".to_string(), vec!["s-xj1: 5 tests ran".to_string()])];
            assert_eq!(said, BTreeMap::from(want));
        })
        .unwrap();
    }

    // [D] pure (a file; runner faults 6): a check the hub refused before it made a job ends in the transaction that opens
    // it: verdict fail, the typed reason in its end, its end told once; a restart reads it back ended, never open
    #[test]
    fn a_refused_check_ends_at_once_with_its_typed_reason_and_stays_ended_after_a_restart() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let why = runstav::methods::runners::Refusal::ReadsAWrite {
                reader: "xtask-bin".into(),
                writer: "lock".into(),
                path: "Cargo.lock".into(),
            };
            {
                let mut s = store(b, dir.path());
                let mut r = rec("c1", &[]);
                r.refused = Some(why.clone());
                s.open_check(&r, &BTreeMap::new(), &ctx(101)).unwrap();
                match s.check("c1").unwrap().1 {
                    CheckState::Ended(e) => {
                        assert_eq!(e.verdict, Wire::Fail);
                        assert_eq!(e.refused.as_deref(), Some(&why));
                        assert!(e.stages.is_empty());
                    }
                    CheckState::Open { waiting } => panic!("open, waiting for {waiting:?}"),
                }
                assert_eq!(s.untold().len(), 1);
            }
            let s = store(b, dir.path());
            assert!(s.open_checks().is_empty(), "a refused check is never open");
            assert!(
                matches!(s.check("c1").unwrap().1, CheckState::Ended(ref e) if e.refused.as_deref() == Some(&why))
            );
        })
        .unwrap();
    }

    // [D] pure (a file): the restart story: an open check is read back and ends when its stages do; an end not told is
    // told again, one told is not
    #[test]
    fn a_restart_reads_the_open_checks_back_and_tells_an_end_once() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            {
                let mut s = store(b, dir.path());
                ready(&mut s, &["xj0", "xj1", "xj2"]);
                s.open_check(&rec("c1", &["xj0", "xj1"]), &BTreeMap::new(), &ctx(101))
                    .unwrap();
                s.open_check(&rec("c2", &["xj2"]), &BTreeMap::new(), &ctx(101))
                    .unwrap();
                end(&mut s, "xj0", Verdict::Pass, 110);
                end(&mut s, "xj2", Verdict::Pass, 111);
                s.told("c2").unwrap();
            }
            let mut s = reload(b, dir.path());
            assert_eq!(
                s.open_checks()
                    .iter()
                    .map(|(r, _)| r.check.as_str())
                    .collect::<Vec<_>>(),
                vec!["c1"]
            );
            assert!(s.untold().is_empty(), "c2 was told");
            end(&mut s, "xj1", Verdict::Pass, 120);
            assert_eq!(
                s.untold()
                    .iter()
                    .map(|e| e.check.as_str())
                    .collect::<Vec<_>>(),
                vec!["c1"]
            );
            // a second restart changes nothing
            let mut s = reload(b, dir.path());
            assert_eq!(s.untold().len(), 1);
            assert!(s.open_checks().is_empty());
        })
        .unwrap();
    }

    // [D] pure (a file): stopping a check is stopping its stages: it ends stopped, from any state of them
    #[test]
    fn stopping_every_stage_ends_the_check_stopped() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let mut s = store(b, dir.path());
            ready(&mut s, &["xj0"]);
            s.submit(job("xj1", &[]), &ctx(100)).unwrap();
            s.open_check(&rec("c1", &["xj0", "xj1"]), &BTreeMap::new(), &ctx(101))
                .unwrap();
            let stop = |at| {
                Event::Stop(super::super::phase::Stop {
                    by: "you".into(),
                    at,
                })
            };
            s.apply("xj1", stop(110), &ctx(110)).unwrap();
            assert_eq!(waiting(&s, "c1"), Some(vec!["xj0".to_string()]));
            s.apply("xj0", stop(111), &ctx(111)).unwrap();
            s.apply("xj0", Event::verdict(Verdict::Cancelled), &ctx(112))
                .unwrap();
            let CheckState::Ended(done) = s.check("c1").unwrap().1 else {
                panic!("both stages ended");
            };
            assert_eq!(done.verdict, Wire::Stopped);
        })
        .unwrap();
    }

    #[derive(Clone, Debug)]
    enum Op {
        Place(usize),
        Verdict(usize, u8),
        Stop(usize),
        Told(usize),
        Restart,
    }

    fn op() -> impl Strategy<Value = Op> {
        prop_oneof![
            (0usize..4).prop_map(Op::Place),
            (0usize..4, 0u8..4).prop_map(|(i, v)| Op::Verdict(i, v)),
            (0usize..4).prop_map(Op::Stop),
            (0usize..2).prop_map(Op::Told),
            Just(Op::Restart),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(48))]
        // [D] property: over any sequence of placings, verdicts, stops, tellings and restarts, a check is open exactly
        // while one of its stages has not ended (each open check waits for those, and for no other), its end is the worst
        // of the stages' ends, it is told once, and a restart changes nothing; once every stage is stopped it has ended
        #[test]
        fn a_check_is_open_exactly_while_a_stage_goes_on(
            ops in proptest::collection::vec(op(), 1..30)
        ) {
            let dir = tempfile::tempdir().unwrap();
            let mut s = opened(dir.path());
            let ids = ["xj0", "xj1", "xj2", "xj3"];
            for id in ids {
                s.submit(job(id, &[]), &ctx(100)).unwrap();
            }
            // c0 has stages 0 and 1; c1 has stages 1 (shared), 2 and 3
            let checks = [vec!["xj0", "xj1"], vec!["xj1", "xj2", "xj3"]];
            for (i, c) in checks.iter().enumerate() {
                s.open_check(&rec(&format!("c{i}"), c), &BTreeMap::new(), &ctx(100)).unwrap();
            }
            let mut now = 100u64;
            let mut told = [0u32; 2];
            for op in ops {
                now += 1;
                match op {
                    Op::Place(i) => {
                        let n = s.get(ids[i]).unwrap().attempt + 1;
                        tried(&mut s, ids[i], placed(Site::Local, n, now), &ctx(now));
                    }
                    Op::Verdict(i, v) => {
                        let v = match v { 0 => Verdict::Pass, 1 => Verdict::Red, 2 => Verdict::Infra("x".into()), _ => Verdict::Cancelled };
                        tried(&mut s, ids[i], Event::verdict(v), &ctx(now));
                    }
                    Op::Stop(i) => {
                        let stop = Event::Stop(super::super::phase::Stop { by: "you".into(), at: now });
                        tried(&mut s, ids[i], stop, &ctx(now));
                    }
                    Op::Told(c) => {
                        if matches!(s.check(&format!("c{c}")).map(|x| x.1), Some(CheckState::Ended(_)))
                            && s.untold().iter().any(|e| e.check == format!("c{c}"))
                        {
                            told[c] += 1;
                        }
                        s.told(&format!("c{c}")).unwrap();
                    }
                    Op::Restart => {
                        let before: Vec<_> = (0..2).map(|c| s.check(&format!("c{c}"))).collect();
                        s = reopened(dir.path());
                        let after: Vec<_> = (0..2).map(|c| s.check(&format!("c{c}"))).collect();
                        prop_assert_eq!(before, after);
                    }
                }
                for (i, c) in checks.iter().enumerate() {
                    let name = format!("c{i}");
                    let (_, state) = s.check(&name).expect("a check is never forgotten");
                    let still: Vec<String> = c
                        .iter()
                        .filter(|j| s.get(j).unwrap().phase.ended().is_none())
                        .map(|j| j.to_string())
                        .collect();
                    match state {
                        CheckState::Open { waiting } => {
                            prop_assert!(!waiting.is_empty(), "an open check has its reason");
                            prop_assert_eq!(waiting, still);
                        }
                        CheckState::Ended(done) => {
                            prop_assert!(still.is_empty(), "ended with {still:?} going on");
                            let verdicts: Vec<Wire> = c
                                .iter()
                                .map(|j| wire_verdict(&s.get(j).unwrap().phase.ended().unwrap().verdict))
                                .collect();
                            prop_assert_eq!(done.verdict, worst(&verdicts));
                            prop_assert_eq!(done.stages.len(), c.len());
                        }
                    }
                }
            }
            // stop works from every state: stop what goes on, and every check has ended
            for id in ids {
                now += 1;
                if s.get(id).unwrap().phase.ended().is_none() {
                    let stop = Event::Stop(super::super::phase::Stop { by: "you".into(), at: now });
                    tried(&mut s, id, stop, &ctx(now));
                    // a stop here ends at its process's exit
                    tried(&mut s, id, Event::verdict(Verdict::Cancelled), &ctx(now));
                }
            }
            for i in 0..2 {
                prop_assert!(
                    matches!(s.check(&format!("c{i}")).unwrap().1, CheckState::Ended(_)),
                    "c{i} has ended"
                );
            }
            // each end was told at most once by this run's tellings
            prop_assert!(told.iter().all(|n| *n <= 1));
        }
    }
}
