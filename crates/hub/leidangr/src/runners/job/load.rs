//! What a start reads of `jobs.db`, once, before the owner's first message: every derived field of the store's memory has
//! one rebuild rule here (hub supervisor design, "S3b-2 stage 2", table "The state type"). After this the owner reads the
//! file no more; the writer reads it for the owner when something outside the memory is asked ([`super::store::Store::later`]).

use super::super::attempts::Attempt;
use super::super::fitness::Fitness;
use super::super::sync::Frozen;
use super::passes::Listed;
use super::phase::{Job, Phase};
use super::publish::{Outcome, STORE};
use super::store::{Boot, Entry, JobEvent, Kept, db, decode};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

/// The state of the file, as the store holds it in memory.
pub(super) struct Loaded {
    pub instance: String,
    /// The last owner start the file knows (the store's epoch is one more).
    pub epoch: u64,
    pub version: u64,
    pub jobs: BTreeMap<String, Entry>,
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

/// The two columns of every row SQL selects on C.
fn pairs(c: &urdr::Connection, sql: &str) -> villa::Result<Vec<(String, String)>> {
    let mut st = c.prepare(sql).map_err(db)?;
    let rows = st
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(db)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(db)
}

/// Reads every field of the store's memory from C.
pub(super) fn load(c: &urdr::Connection) -> villa::Result<Loaded> {
    let instance = urdr::version::instance(c).map_err(db)?;
    let epoch = urdr::meta(c, "epoch")
        .map_err(db)?
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let version = super::publish::version_of(c);
    // the jobs, each with its rev
    let mut jobs = BTreeMap::new();
    // each list a job's row names, read once
    let mut lists = HashMap::new();
    {
        let mut st = c
            .prepare("select body, rev, due_at from job order by id")
            .map_err(db)?;
        let rows = st
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                ))
            })
            .map_err(db)?;
        for r in rows {
            let (body, rev, due) = r.map_err(db)?;
            let job: Job = super::blobs::decode_job(c, &body, &mut lists)?;
            jobs.insert(
                job.id.clone(),
                Entry {
                    job: Arc::new(job),
                    rev: rev.max(0) as u64,
                    due,
                },
            );
        }
    }
    let live = |id: &str| {
        jobs.get(id)
            .is_some_and(|e: &Entry| e.job.phase.ended().is_none())
    };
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
    let mut cmds = HashMap::new();
    for (actor, req, body, at) in urdr::req::all(c, STORE).map_err(db)? {
        let outcome: Outcome = decode(&body)?;
        cmds.insert(
            (actor, req),
            Kept {
                outcome,
                batch: 0,
                at,
            },
        );
    }
    let mut fitness = BTreeMap::new();
    for (name, body) in pairs(c, "select name, fitness from runner_health")? {
        fitness.insert(name, decode::<Fitness>(&body)?);
    }
    let mut units = HashMap::new();
    for (job, body) in pairs(c, "select job, body from job_units")? {
        if live(&job) {
            units.insert(
                job,
                Arc::new(decode::<Vec<forseti::passkey::TreeFile>>(&body)?),
            );
        }
    }
    // the listings stay with the ended jobs (`jobs green` reads them), so each live job's is asked for by its key: the
    // others are most of the table, and no start needs them
    let mut plans = HashMap::new();
    {
        let mut st = c
            .prepare("select body from job_listing where job = ?1")
            .map_err(db)?;
        for id in jobs.keys().filter(|id| live(id)) {
            let mut rows = st.query([id]).map_err(db)?;
            if let Some(r) = rows.next().map_err(db)? {
                let body: String = r.get(0).map_err(db)?;
                plans.insert(id.clone(), decode::<Listed>(&body)?);
            }
        }
    }
    let mut frozen = HashMap::new();
    for (job, body) in pairs(c, "select job, body from job_input")? {
        if live(&job) {
            frozen.insert(job, Arc::new(decode::<Frozen>(&body)?));
        }
    }
    let checks = pairs(c, "select id, id from job_check")?
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    let untold = super::check::untold_in(c)?;
    let art = super::super::artifact::store::ArtState::load(c)?;
    let boot = Boot {
        retained_at: super::retention::ran_at(c).map_err(db)?,
        allow: super::tables::allow_rows_in(c)?,
        attempts: attempts_in(c)?,
    };
    Ok(Loaded {
        instance,
        epoch,
        version,
        jobs,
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

/// Every attempt kept on C, by job and number.
pub(super) fn attempts_in(c: &urdr::Connection) -> villa::Result<Vec<(String, u32, Attempt)>> {
    let mut st = c
        .prepare("select job, n, body from attempt order by job, n")
        .map_err(db)?;
    let rows = st
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .map_err(db)?;
    rows.map(|r| {
        let (job, n, body) = r.map_err(db)?;
        Ok((job, n.max(0) as u32, decode(&body)?))
    })
    .collect()
}

/// Job ID's phase history on C, oldest first.
pub(super) fn events_in(c: &urdr::Connection, id: &str) -> villa::Result<Vec<JobEvent>> {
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
