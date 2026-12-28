//! What each attempt on a runner did on the machine's disk (`rq_disk`): when it ran, whether its key said at its start that
//! it is a disk job, and the minutes that its runner measured (`result.disk_minutes`). `drgnx jobs disk` reads them, and
//! the number that limits a machine's disk jobs is computed from them ([`super::disk_limit`]).
//!
//! The rows are written and read by the store's writer only, and the queue keeps none of them in memory. Each write of a
//! result or an end computes the limit again.
//!
//! A row is made when the attempt starts and ends with it, so an attempt whose result never comes (lost, killed with its
//! runner) has a row with its times and with `facts` 0, and never leaves a gap that nobody sees. One whose `started` was
//! lost with its link gets its row at the next hello, or from its result, and `late` marks it.
//!
//! A write that fails loses that fact and nothing else: it is logged and counted ([`Core::disk_fails`]), and never ends the
//! job store.

use super::*;
use forseti::disk_learn::{self, Minute, Rule, Run};
use std::collections::BTreeSet;
use std::sync::atomic::Ordering::Relaxed;

/// The recorded runs of a time.
pub struct DiskRuns {
    /// By machine, the oldest first.
    pub of: BTreeMap<String, Vec<Run>>,
    /// How many writes of the recording failed since the hub started.
    pub failed: u64,
    /// By machine, the controller's targets as the settings say them now.
    pub targets: BTreeMap<String, forseti::control::Targets>,
    /// By machine, the times that a disk job waited for a place there.
    pub waited: BTreeMap<String, Vec<(u64, u64)>>,
    /// By machine that the hub knows, the number that limits its disk jobs now; none: switched off.
    pub limits: BTreeMap<String, u32>,
}

/// What the hub knows of an attempt when it starts.
struct Start {
    job: String,
    attempt: u32,
    machine: String,
    priority: u8,
    disk_job: bool,
    /// Seconds since the epoch, by its runner's clock.
    started: u64,
    /// Its `started` never came: STARTED is when the hub heard of it, until its result says the time.
    late: bool,
}

impl Start {
    /// Its row, if it has none. A `started` that comes after the hello that named the attempt says the time of its start.
    fn write(&self, c: &urdr::Connection) -> Result<(), urdr::Error> {
        c.execute(
            "insert into rq_disk(job, attempt, machine, priority, started, disk_job, late) \
             values (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
             on conflict(job, attempt) do update set started = excluded.started, late = 0 \
             where late = 1 and excluded.late = 0",
            (
                &self.job,
                self.attempt,
                &self.machine,
                self.priority,
                self.started as i64,
                self.disk_job,
                self.late,
            ),
        )?;
        Ok(())
    }
}

impl Queue {
    /// OP on the recording's rows. An error of it is the recording's own: only one that took the whole transaction with it
    /// (a full disk) is the store's too.
    pub(super) fn record_disk(
        st: &mut Core,
        op: impl FnOnce(&urdr::Connection) -> Result<(), urdr::Error> + Send + 'static,
    ) {
        let fails = st.disk_fails.clone();
        Self::persist(
            st,
            Box::new(move |c| {
                let Err(e) = op(c) else { return Ok(()) };
                fails.fetch_add(1, Relaxed);
                tracing::warn!("runners: a fact of the disk's recording is lost: {e}");
                if c.is_autocommit() { Err(e) } else { Ok(()) }
            }),
        );
    }

    fn disk_start(st: &Core, runner: &str, r: &JobRef, started: u64, late: bool) -> Option<Start> {
        if is_canary(&r.job) {
            return None;
        }
        let j = st.job(&r.job)?;
        let key = forseti::history_key(&j.spec);
        let rows = st.history.get(&key).and_then(|m| m.get(runner));
        let io: Vec<u64> = rows.into_iter().flatten().map(|h| h.io_mib).collect();
        // the priority that its runner knows: with what waits for the job
        let told = st
            .runners
            .get(runner)
            .and_then(|x| x.prio_told.get(&r.job))
            .map(|(_, p)| *p);
        Some(Start {
            job: r.job.clone(),
            attempt: r.attempt,
            machine: runner.to_string(),
            priority: told.unwrap_or(j.own).number(),
            disk_job: disk_learn::is_disk_job(&io, &Rule::default()),
            started,
            late,
        })
    }

    /// Attempt R runs on RUNNER since STARTED (its runner's clock, which its minutes have too). LATE: its `started` did not
    /// come, and a hello names it; it has a row already if only the link was lost.
    pub(super) fn disk_run_started(
        st: &mut Core,
        runner: &str,
        r: &JobRef,
        started: u64,
        late: bool,
    ) {
        if let Some(s) = Self::disk_start(st, runner, r, started, late) {
            Self::record_disk(st, move |c| s.write(c));
        }
    }

    /// The RESULT of attempt R of RUNNER came at NOW: what it did on the disk. An older runner says no minutes, and the row
    /// stays with its times only. A result that comes again writes the same row; one with no minutes takes none away. The end is the command's, by the runner's clock: the work after it is not the job's.
    pub(super) fn disk_run_facts(
        st: &mut Core,
        runner: &str,
        r: &JobRef,
        result: &Value,
        now: u64,
    ) {
        let minutes = result["disk_minutes"].is_array().then(|| {
            serde_json::from_value::<Vec<Minute>>(result["disk_minutes"].clone())
                .ok()
                .and_then(|m| serde_json::to_string(&m).ok())
        });
        let minutes = minutes.flatten();
        let io = result["io_mib"].as_u64().unwrap_or(0);
        let written = result["written_mib"].as_u64().unwrap_or(0).min(io);
        let wall = result["wall_s"].as_f64().filter(|w| *w > 0.0);
        let wall = wall.map(|w| w.ceil() as u64);
        let launched = result["launched_at"].as_u64();
        // an attempt that never ran (it was stopped before its start) has no row
        let late = wall
            .map(|w| launched.unwrap_or(now.saturating_sub(w)))
            .and_then(|at| Self::disk_start(st, runner, r, at, true));
        let (job, attempt) = (r.job.clone(), r.attempt);
        Self::record_disk(st, move |c| {
            if let Some(s) = late {
                s.write(c)?;
            }
            let hand = paused_by_hand(c, &job);
            c.execute(
                "update rq_disk set started = coalesce(?3, started), \
                 ended = coalesce(coalesce(?3, started) + ?4, ended, ?5), by_hand = ?6, facts = ?7, \
                 read_mib = ?8, written_mib = ?9, minutes = ?10 where job = ?1 and attempt = ?2 and (?7 or not facts)",
                (
                    &job,
                    attempt,
                    launched.map(|s| s as i64),
                    wall.map(|w| w as i64),
                    now as i64,
                    hand,
                    minutes.is_some(),
                    (io - written) as i64,
                    written as i64,
                    minutes.unwrap_or_else(|| "[]".into()),
                ),
            )?;
            Ok(())
        });
        // the job's end computes the numbers; a result that comes after it has none to wait for
        if st.job(&r.job).is_none() {
            st.disk_limit.due = Some(now);
        }
    }

    /// The attempts of JOB are over at NOW, whatever ended them. One whose result came has its end already, and one that
    /// never ran has no row.
    pub(super) fn disk_run_ended(st: &mut Core, job: &str, now: u64) {
        if is_canary(job) {
            return;
        }
        let job = job.to_string();
        Self::record_disk(st, move |c| {
            let open: bool = c.query_row(
                "select exists(select 1 from rq_disk where job = ?1 and ended is null)",
                [&job],
                |r| r.get(0),
            )?;
            if open {
                let hand = paused_by_hand(c, &job);
                c.execute(
                    "update rq_disk set ended = ?2, by_hand = ?3 where job = ?1 and ended is null",
                    (&job, now as i64, hand),
                )?;
            }
            Ok(())
        });
        st.disk_limit.due = Some(now);
    }

    /// The runs that ended since SINCE or run now. From a reader of the file: no write waits for it, and it for none.
    pub async fn disk_runs(&self, since: u64) -> villa::Result<DiskRuns> {
        let (reader, open, failed, limits) = self
            .ask_owner(move |_, _, st| {
                let limits: BTreeMap<String, u32> = st
                    .runners
                    .iter()
                    .filter_map(|(name, r)| {
                        let rd = r.ready.as_ref()?;
                        Some((name.clone(), st.disk_limit_of(name, rd)?))
                    })
                    .collect();
                (
                    st.store.reader(),
                    st.open_attempts(),
                    st.disk_fails.load(Relaxed),
                    limits,
                )
            })
            .await?;
        let reader =
            reader.ok_or_else(|| villa::Error::unavailable("the job store has no reader"))?;
        let (of, waited) = reader
            .read(move |c| {
                Ok((
                    read_runs(c, since, &open)?,
                    super::disk_limit::read_waited(c)?,
                ))
            })
            .await
            .map_err(|e| villa::Error::io(format!("jobs.db: {e}")))?;
        let targets = |m: &String| (m.clone(), self.local.sizing_of(m).control);
        let targets = of.keys().map(targets).collect();
        Ok(DiskRuns {
            of,
            failed,
            targets,
            waited,
            limits,
        })
    }
}

impl Core {
    /// The attempts that the queue holds as running: a row of one of them with no end runs now.
    pub(super) fn open_attempts(&self) -> BTreeSet<(String, u32)> {
        let open = self.attempts.attempts().filter(|(_, a)| a.state.open());
        open.map(|(k, _)| k.clone()).collect()
    }
}

/// The rows of C since SINCE. OPEN: the attempts that the queue holds as running.
pub(super) fn read_runs(
    c: &urdr::Connection,
    since: u64,
    open: &BTreeSet<(String, u32)>,
) -> Result<BTreeMap<String, Vec<Run>>, urdr::Error> {
    let mut st = c.prepare(
        "select machine, job, priority, started, ended, disk_job, by_hand, facts, read_mib, written_mib, minutes, \
         attempt, late from rq_disk where ended is null or ended >= ?1 order by started, rowid",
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
            late: r.get(12)?,
            // a result with no minutes says what the job moved; a row that no result filled has 0
            io_mib: Some((n(8)?, n(9)?)).filter(|(r, w)| facts || r + w > 0),
            minutes: facts.then(|| serde_json::from_str(&minutes).ok()).flatten(),
        };
        Ok((r.get::<_, String>(0)?, r.get::<_, u32>(11)?, run))
    })?;
    let mut out: BTreeMap<String, Vec<Run>> = BTreeMap::new();
    for row in rows {
        let (machine, attempt, mut run) = row?;
        // no end was written and nothing runs: its facts are missing. It ran no longer than its job's last phase began, and
        // a job beside it for ever would spoil every later look
        if run.ended.is_none() && !open.contains(&(run.job.clone(), attempt)) {
            let last = jb::load::events_in(c, &run.job)
                .ok()
                .and_then(|e| e.last().map(|e| e.at));
            run.ended = Some(last.unwrap_or(0).max(run.started));
        }
        out.entry(machine).or_default().push(run);
    }
    Ok(out)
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
