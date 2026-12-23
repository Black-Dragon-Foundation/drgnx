//! What a start reads of `jobs.db`, once, before the owner's first message: every derived field of the store's memory has
//! one rebuild rule here (hub supervisor design, "S3b-2 stage 2", table "The state type"). After this the owner reads the
//! file no more; the writer reads it for the owner when something outside the memory is asked ([`super::store::Store::later`]).

use super::super::attempts::Attempt;
use super::super::fitness::Fitness;
use super::super::sync::Frozen;
use super::passes::Listed;
use super::phase::{Job, Phase};
use super::publish::{Outcome, STORE};
use super::store::{Boot, Entry, JobEvent, Kept, bad_row, db, decode};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

/// The state of the file, as the store holds it in memory.
pub(super) struct Loaded {
    pub instance: String,
    /// The last owner start the file knows (the store's epoch is one more).
    pub epoch: u64,
    pub version: u64,
    pub jobs: BTreeMap<String, Entry>,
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

/// The jobs set aside, by id, each with why: one bad row of a job must not take the queue from every other job.
type Unread = BTreeMap<String, String>;

/// What GOT gives of job ID's row in TABLE; none when the row is bad (its job goes to UNREAD, with the first reason). An
/// error of the file itself is no bad row: it stays an error, so no hub starts with jobs missing.
fn readable<T>(
    got: villa::Result<T>,
    table: &str,
    id: &str,
    unread: &mut Unread,
) -> villa::Result<Option<T>> {
    match got {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.kind() == villa::Kind::Invalid => {
            unread
                .entry(id.to_string())
                .or_insert_with(|| format!("its row in `{table}` cannot be read: {}", e.message()));
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// Every row of TABLE, a table with one body for a job, as its job and the body it holds (bytes that are no text are a bad
/// row).
fn bodies(
    c: &urdr::Connection,
    table: &str,
) -> villa::Result<Vec<(String, villa::Result<String>)>> {
    let mut st = c
        .prepare(&format!("select job, body from {table}"))
        .map_err(db)?;
    let rows = st
        .query_map([], |r| {
            let body = r.get_ref(1)?.as_str().map(String::from).map_err(bad_row);
            Ok((r.get::<_, String>(0)?, body))
        })
        .map_err(db)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(db)
}

/// The two columns of every row SQL selects on C.
fn pairs(c: &urdr::Connection, sql: &str) -> villa::Result<Vec<(String, String)>> {
    let mut st = c.prepare(sql).map_err(db)?;
    let rows = st
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(db)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(db)
}

/// Reads every field of the store's memory from C. A job with a row that cannot be read is left out of all of them and is in
/// `unread` with the reason, which the log says once; its rows stay in the file.
pub(super) fn load(c: &urdr::Connection) -> villa::Result<Loaded> {
    let instance = urdr::version::instance(c).map_err(db)?;
    let epoch = urdr::meta(c, "epoch")
        .map_err(db)?
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let version = super::publish::version_of(c);
    // the jobs, each with its rev
    let mut jobs = BTreeMap::new();
    let mut unread = Unread::new();
    // each list a job's row names, read once
    let mut lists = HashMap::new();
    {
        let mut st = c
            .prepare("select id, body, rev, due_at from job order by id")
            .map_err(db)?;
        let rows = st
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get_ref(1)?.as_str().map(String::from).map_err(bad_row),
                    r.get::<_, i64>(2)?,
                    r.get::<_, Option<i64>>(3)?,
                ))
            })
            .map_err(db)?;
        for r in rows {
            let (id, body, rev, due) = r.map_err(db)?;
            let job = body.and_then(|b| super::blobs::decode_job(c, &b, &mut lists));
            let Some(job): Option<Job> = readable(job, "job", &id, &mut unread)? else {
                continue;
            };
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
    for (job, body) in bodies(c, "job_units")? {
        if live(&job) {
            let files = body.and_then(|b| decode::<Vec<forseti::passkey::TreeFile>>(&b));
            if let Some(files) = readable(files, "job_units", &job, &mut unread)? {
                units.insert(job, Arc::new(files));
            }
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
                let body = r.get_ref(0).map_err(db)?.as_str().map_err(bad_row);
                let plan = body.and_then(decode::<Listed>);
                if let Some(plan) = readable(plan, "job_listing", id, &mut unread)? {
                    plans.insert(id.clone(), plan);
                }
            }
        }
    }
    let mut frozen = HashMap::new();
    for (job, body) in bodies(c, "job_input")? {
        if live(&job) {
            let input = body.and_then(|b| decode::<Frozen>(&b));
            if let Some(input) = readable(input, "job_input", &job, &mut unread)? {
                frozen.insert(job, Arc::new(input));
            }
        }
    }
    let mut attempts = attempts_in(c, &mut unread)?;
    // a job is whole or set aside: what was read of one set aside goes from the memory
    for (id, why) in &unread {
        tracing::warn!(
            "runners: job {id} is set aside: {why}; its rows stay in jobs.db as they are, and the other jobs go on"
        );
        jobs.remove(id);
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
    let checks = pairs(c, "select id, id from job_check")?
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    let untold = super::check::untold_in(c)?;
    let art = super::super::artifact::store::ArtState::load(c)?;
    let boot = Boot {
        retained_at: super::retention::ran_at(c).map_err(db)?,
        allow: super::tables::allow_rows_in(c)?,
        attempts,
    };
    Ok(Loaded {
        instance,
        epoch,
        version,
        jobs,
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

/// Every attempt kept on C that can be read, by job and number; the job of a bad one goes to UNREAD.
fn attempts_in(
    c: &urdr::Connection,
    unread: &mut Unread,
) -> villa::Result<Vec<(String, u32, Attempt)>> {
    let mut st = c
        .prepare("select job, n, body from attempt order by job, n")
        .map_err(db)?;
    let rows = st
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get_ref(2)?.as_str().map(String::from).map_err(bad_row),
            ))
        })
        .map_err(db)?;
    let mut out = vec![];
    for r in rows {
        let (job, n, body) = r.map_err(db)?;
        let attempt = body.and_then(|b| decode::<Attempt>(&b));
        if let Some(attempt) = readable(attempt, "attempt", &job, unread)? {
            out.push((job, n.max(0) as u32, attempt));
        }
    }
    Ok(out)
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
