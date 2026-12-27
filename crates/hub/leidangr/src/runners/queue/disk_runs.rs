//! What each attempt on a runner did on the machine's disk (`rq_disk`): when it ran, whether its key said at its start that
//! it is a disk job, and the minutes that its runner measured (`result.disk_minutes`). `drgnx jobs disk` reads them.
//!
//! **A recording: nothing here decides.** The rows are written and read by the store's writer only. No placement, start
//! rule or learned figure reads them, and the queue keeps none of them in memory.
//!
//! A row is made when the attempt starts and ends with it, so an attempt whose result never comes (lost, killed with its
//! runner) has a row with its times and with `facts` 0, and never leaves a gap that nobody sees.

use super::*;
use forseti::disk_learn::{self, Minute, Rule, Run};

impl Queue {
    /// Attempt R runs on RUNNER since STARTED (its runner's clock, which its minutes have too).
    pub(super) fn disk_run_started(st: &mut Core, runner: &str, r: &JobRef, started: u64) {
        if is_canary(&r.job) {
            return;
        }
        let Some(j) = st.job(&r.job) else {
            return;
        };
        let key = forseti::history_key(&j.spec);
        let rows = st.history.get(&key).and_then(|m| m.get(runner));
        let io: Vec<u64> = rows.into_iter().flatten().map(|h| h.io_mib).collect();
        let disk_job = disk_learn::is_disk_job(&io, &Rule::default());
        // the priority that its runner knows: with what waits for the job
        let told = st
            .runners
            .get(runner)
            .and_then(|x| x.prio_told.get(&r.job))
            .map(|(_, p)| *p);
        let priority = told.unwrap_or(j.own).number();
        let (job, attempt, machine) = (r.job.clone(), r.attempt, runner.to_string());
        Self::persist(
            st,
            Box::new(move |c| {
                c.execute(
                    "insert or ignore into rq_disk(job, attempt, machine, priority, started, disk_job) \
                     values (?1, ?2, ?3, ?4, ?5, ?6)",
                    (job, attempt, machine, priority, started as i64, disk_job),
                )?;
                Ok(())
            }),
        );
    }

    /// The RESULT of attempt R came at NOW: what it did on the disk. An older runner says no minutes, and the row stays with
    /// its times only. The end is the command's, by the runner's clock: the work after it is not the job's.
    pub(super) fn disk_run_facts(st: &mut Core, r: &JobRef, result: &Value, now: u64) {
        let minutes = result["disk_minutes"].is_array().then(|| {
            serde_json::from_value::<Vec<Minute>>(result["disk_minutes"].clone())
                .ok()
                .and_then(|m| serde_json::to_string(&m).ok())
        });
        let minutes = minutes.flatten();
        let io = result["io_mib"].as_u64().unwrap_or(0);
        let written = result["written_mib"].as_u64().unwrap_or(0).min(io);
        let wall = result["wall_s"].as_f64().filter(|w| *w > 0.0);
        let (job, attempt) = (r.job.clone(), r.attempt);
        Self::persist(
            st,
            Box::new(move |c| {
                let hand = paused_by_hand(c, &job);
                c.execute(
                    "update rq_disk set ended = coalesce(started + ?3, ended, ?4), by_hand = ?5, facts = ?6, \
                     read_mib = ?7, written_mib = ?8, minutes = ?9 where job = ?1 and attempt = ?2",
                    (
                        &job,
                        attempt,
                        wall.map(|w| w.ceil() as i64),
                        now as i64,
                        hand,
                        minutes.is_some(),
                        (io - written) as i64,
                        written as i64,
                        minutes.unwrap_or_else(|| "[]".into()),
                    ),
                )?;
                Ok(())
            }),
        );
    }

    /// The attempt of JOB that ran is over at NOW, whatever ended it. One whose result came has its end already.
    pub(super) fn disk_run_ended(st: &mut Core, job: &str, now: u64) {
        // an offer that came back never ran: no write for it
        let ran = matches!(
            st.store.phase(job),
            Some(
                Phase::Running { .. }
                    | Phase::Detached { .. }
                    | Phase::Frozen { .. }
                    | Phase::Stopping { .. }
            )
        );
        if !ran || is_canary(job) {
            return;
        }
        let job = job.to_string();
        Self::persist(
            st,
            Box::new(move |c| {
                let hand = paused_by_hand(c, &job);
                c.execute(
                    "update rq_disk set ended = ?2, by_hand = ?3 where job = ?1 and ended is null",
                    (&job, now as i64, hand),
                )?;
                Ok(())
            }),
        );
    }

    /// The runs that ended since SINCE or run now, by machine, the oldest first.
    pub async fn disk_runs(&self, since: u64) -> villa::Result<BTreeMap<String, Vec<Run>>> {
        ask_rows(self, move |c| {
            let mut st = c.prepare(
                "select machine, job, priority, started, ended, disk_job, by_hand, facts, read_mib, written_mib, minutes \
                 from rq_disk where ended is null or ended >= ?1 order by started, rowid",
            )?;
            let rows = st.query_map([since as i64], |r| {
                let n = |i: usize| r.get::<_, i64>(i).map(|n| n.max(0) as u64);
                let facts: bool = r.get(7)?;
                let minutes: String = r.get(10)?;
                let run = Run {
                    job: r.get(1)?,
                    priority: r.get(2)?,
                    started: n(3)?,
                    ended: r.get::<_, Option<i64>>(4)?.map(|n| n.max(0) as u64),
                    disk_job: r.get(5)?,
                    by_hand: r.get(6)?,
                    io_mib: if facts { Some((n(8)?, n(9)?)) } else { None },
                    minutes: facts.then(|| serde_json::from_str(&minutes).ok()).flatten(),
                };
                Ok((r.get::<_, String>(0)?, run))
            })?;
            let mut out: BTreeMap<String, Vec<Run>> = BTreeMap::new();
            for row in rows {
                let (machine, run) = row?;
                out.entry(machine).or_default().push(run);
            }
            Ok(out)
        })
        .await
    }
}

/// Whether the user paused JOB by hand, while it waited or while it ran: its phase history says it.
fn paused_by_hand(c: &urdr::Connection, job: &str) -> bool {
    let events = jb::load::events_in(c, job).unwrap_or_default();
    events.iter().any(|e| {
        matches!(
            &e.phase,
            Phase::Held(Held::Paused { .. })
                | Phase::Frozen {
                    why: jb::phase::FrozenWhy::User { .. },
                    ..
                }
        )
    })
}
