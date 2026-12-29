//! What a start reads of `jobs.db`, once, before the owner's first message: every derived field of the store's memory has
//! one rebuild rule here (hub supervisor design, "S3b-2 stage 2", table "The state type"). After this the owner reads the
//! file no more; the writer reads it for the owner when something outside the memory is asked ([`super::store::Store::later`]).
//!
//! Every table is read by the one reader of [`super::rows`]: a bad row is left out or gets the safe value that its query
//! names, and is one warning.

use super::super::attempts::Attempt;
use super::super::fitness::Fitness;
use super::super::sync::Frozen;
use super::gone::Gone;
use super::passes::Listed;
use super::phase::Phase;
use super::publish::{Outcome, STORE};
use super::rows::{BadRow, Rows, read, start_number};
use super::store::{Boot, Entry, JobEvent, Kept, db, decode};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

/// The state of the file, as the store holds it in memory.
pub(super) struct Loaded {
    pub instance: String,
    /// The last owner start the file knows (the store's epoch is one more).
    pub epoch: u64,
    pub version: u64,
    /// The jobs that have not ended.
    pub jobs: BTreeMap<String, Entry>,
    /// What stays of the ended jobs: each is packed as it is read, so a start holds no more than the hub does later.
    pub ended: BTreeMap<String, Arc<Gone>>,
    /// The packs of their artifact lists.
    pub shelf: super::listed::Shelf,
    /// The jobs set aside, each with why: a row of it cannot be read.
    pub unread: BTreeMap<String, String>,
    pub cmds: HashMap<(String, String), Kept>,
    pub waiting_on: BTreeMap<String, BTreeSet<String>>,
    pub fitness: BTreeMap<String, Fitness>,
    pub units: HashMap<String, Arc<Vec<forseti::passkey::TreeFile>>>,
    pub plans: HashMap<String, Listed>,
    pub frozen: HashMap<String, Arc<Frozen>>,
    pub checks: BTreeSet<String>,
    pub untold: Vec<runstav::methods::runners::CheckEnded>,
    pub art: super::super::artifact::store::ArtState,
    pub boot: Boot,
}

/// What the hub does without a row of a job: one bad row of a job must not take the queue from every other job.
const ASIDE: &str = "its job is set aside";

/// The body of each live job (LIVE says) in TABLE, a table with one body for a job. The job of a bad one goes to ASIDE.
fn bodies<T: for<'de> serde::Deserialize<'de>>(
    c: &urdr::Connection,
    table: &'static str,
    live: &dyn Fn(&str) -> bool,
    aside: &mut Vec<BadRow>,
) -> villa::Result<Vec<(String, T)>> {
    let q = Rows {
        table,
        keys: 1,
        sql: &format!("select job, body from {table}"),
        then: ASIDE,
    };
    let got = read(c, &q, &[], aside, |r| {
        let job: String = r.col(0)?;
        if !live(&job) {
            return Ok(None);
        }
        Ok(Some((job, decode(&r.col::<String>(1)?)?)))
    })?;
    Ok(got.into_iter().flatten().collect())
}

/// Reads every field of the store's memory from C. A job with a row that cannot be read is left out of all of them and is in
/// `unread` with the reason, which the log says once; its rows stay in the file. The other tables' bad rows are said once
/// each. An error of the file itself is no bad row: it stays an error, so no hub starts with jobs missing.
pub(super) fn load(c: &urdr::Connection) -> villa::Result<Loaded> {
    let instance = urdr::version::instance(c).map_err(db)?;
    let epoch = start_number(c, "meta", "epoch", "select value from meta where key = ?1")?;
    let version = start_number(
        c,
        "version",
        STORE,
        "select value from version where store = ?1",
    )?;
    let mut aside = vec![];
    let mut bad = vec![];
    // the jobs, each with its rev; each list a job's row names is read once
    let mut lists = HashMap::new();
    let mut shelf = super::listed::Shelf::default();
    let q = Rows {
        table: "job",
        keys: 1,
        sql: "select id, body, rev, due_at from job order by id",
        then: ASIDE,
    };
    let rows = read(c, &q, &[], &mut aside, |r| {
        let job = super::blobs::decode_job(c, &r.col::<String>(1)?, &mut lists)?;
        let (id, rev) = (job.id.clone(), r.col::<i64>(2)?.max(0) as u64);
        let row = if job.phase.ended().is_some() {
            Err(Gone::of(job, rev, &mut shelf))
        } else {
            Ok(Entry {
                job: Arc::new(job),
                rev,
                due: r.col(3)?,
            })
        };
        Ok((id, row))
    })?;
    let (mut jobs, mut ended) = (BTreeMap::new(), BTreeMap::new());
    for (id, row) in rows {
        match row {
            Ok(entry) => drop(jobs.insert(id, entry)),
            Err(gone) => drop(ended.insert(id, gone)),
        }
    }
    let live = |id: &str| jobs.contains_key(id);
    let q = Rows {
        table: "req",
        keys: 2,
        sql: "select actor, req, body, at from req where store = ?1",
        then: "a repeat of this request is refused",
    };
    let cmds = read(c, &q, &[STORE], &mut bad, |r| {
        let outcome = r.part(r.col::<String>(2).and_then(|b| decode::<Outcome>(&b)))?;
        let kept = Kept {
            outcome,
            batch: 0,
            // a time that cannot be read is not old: the refusal stays
            at: r.or(r.col(3), i64::MAX)?.max(0) as u64,
        };
        Ok(((r.col(0)?, r.col(1)?), kept))
    })?
    .into_iter()
    .collect();
    let q = Rows {
        table: "runner_health",
        keys: 1,
        sql: "select name, fitness from runner_health",
        then: "the runner is unproven until its check passes, and a bench of it is lost",
    };
    let fitness = read(c, &q, &[], &mut bad, |r| {
        let kept = r.col::<String>(1).and_then(|b| decode::<Fitness>(&b));
        Ok((r.col(0)?, r.or(kept, Fitness::default())?))
    })?
    .into_iter()
    .collect();
    let mut units: HashMap<String, _> =
        bodies::<Vec<forseti::passkey::TreeFile>>(c, "job_units", &live, &mut aside)?
            .into_iter()
            .map(|(job, files)| (job, Arc::new(files)))
            .collect();
    // the listings stay with the ended jobs (`jobs green` reads them), so each live job's is asked for by its key: the
    // others are most of the table, and no start needs them
    let mut plans: HashMap<String, Listed> = HashMap::new();
    let q = Rows {
        table: "job_listing",
        keys: 1,
        sql: "select job, body from job_listing where job = ?1",
        then: ASIDE,
    };
    for id in jobs.keys().filter(|id| live(id)) {
        let got: Vec<(String, Listed)> = read(c, &q, &[id.as_str()], &mut aside, |r| {
            Ok((r.col(0)?, decode(&r.col::<String>(1)?)?))
        })?;
        plans.extend(got);
    }
    let mut frozen: HashMap<String, _> = bodies::<Frozen>(c, "job_input", &live, &mut aside)?
        .into_iter()
        .map(|(job, input)| (job, Arc::new(input)))
        .collect();
    let q = Rows {
        table: "attempt",
        keys: 1,
        sql: "select job, n, body from attempt order by job, n",
        then: ASIDE,
    };
    let mut attempts = read(c, &q, &[], &mut aside, |r| {
        let attempt: Attempt = decode(&r.col::<String>(2)?)?;
        Ok((r.col::<String>(0)?, r.col::<i64>(1)?.max(0) as u32, attempt))
    })?;
    // a job is whole or set aside, with the first reason: what was read of one set aside goes from the memory
    let mut unread = BTreeMap::new();
    for b in aside {
        unread
            .entry(b.keys.concat())
            .or_insert_with(|| format!("its row in `{}` cannot be read: {}", b.table, b.why));
    }
    for (id, why) in &unread {
        tracing::warn!(
            "runners: job {id} is set aside: {why}; its rows stay in jobs.db as they are, and the other jobs go on"
        );
        jobs.remove(id);
        ended.remove(id);
        units.remove(id);
        plans.remove(id);
        frozen.remove(id);
    }
    attempts.retain(|(job, _, _)| !unread.contains_key(job));
    // the held jobs that wait for each job
    let mut waiting_on: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for e in jobs.values() {
        if let Phase::Held(h) = &e.job.phase {
            for need in h.needs() {
                waiting_on
                    .entry(need.clone())
                    .or_default()
                    .insert(e.job.id.clone());
            }
        }
    }
    let checks = super::check::ids_in(c, &mut bad)?;
    let untold = super::check::untold_in(c, &mut bad)?;
    let art = super::super::artifact::store::ArtState::load(c, &mut bad)?;
    let mut lost = vec![];
    let allow = super::tables::allow_rows_in(c, &mut lost)?;
    for b in bad.iter().chain(&lost) {
        b.warn();
    }
    let boot = Boot {
        retained_at: super::retention::ran_at(c).map_err(db)?,
        allow,
        lost_allow: lost,
        attempts,
    };
    Ok(Loaded {
        instance,
        epoch,
        version,
        jobs,
        ended,
        shelf,
        unread,
        cmds,
        waiting_on,
        fitness,
        units,
        plans,
        frozen,
        checks,
        untold,
        art,
        boot,
    })
}

/// Job ID's phase history on C, oldest first.
pub(in crate::runners) fn events_in(
    c: &urdr::Connection,
    id: &str,
) -> villa::Result<Vec<JobEvent>> {
    let mut st = c
        .prepare("select at, phase from job_event where job = ?1 order by id")
        .map_err(db)?;
    let rows = st
        .query_map([id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
        .map_err(db)?;
    rows.map(|r| {
        let (at, phase) = r.map_err(db)?;
        Ok(JobEvent {
            at: at.max(0) as u64,
            phase: decode(&phase)?,
        })
    })
    .collect()
}
