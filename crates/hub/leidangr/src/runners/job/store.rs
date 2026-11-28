//! The job store: every job's one truth, the `job` table of `runtime.db`, with its artifacts' rows (`job_artifact`) and
//! each job's phase history (`job_event`), and the one writer. [`Store::apply`] runs [`super::transition`] and keeps its
//! result, with what it causes to the jobs that need it, in one transaction. Nothing is kept in memory: every read is a
//! query on the store's own connection.

use super::phase::{End, Held, How, Job, Phase};
use super::transition::{self, Ctx, Effect, Event};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, VecDeque};
use std::path::Path;

/// An artifact's row: what it is, the job that builds it, and where it was evicted. Where it is comes from its
/// builder's phase ([`Store::artifact`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ArtifactRow {
    pub key: String,
    pub kind: String,
    pub size: u64,
    pub builder: String,
    pub evicted_on: BTreeSet<String>,
    pub pins: Vec<String>,
    pub last_used: u64,
}

/// Where an artifact is, as its builder's phase says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Artifact {
    Absent,
    Building(String),
    Present(String),
}

/// One transaction's rows: the jobs it wrote.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Write {
    pub put: Vec<Job>,
}

/// One row of a job's phase history (`job_event`): when its phase (or the reason in it) changed, and to what.
#[derive(Clone, Debug, PartialEq)]
pub struct JobEvent {
    pub at: u64,
    pub phase: Phase,
}

/// The store: a connection to `runtime.db` that only it writes the `job`, `job_artifact` and `job_event` tables
/// through.
pub struct Store {
    c: urdr::Connection,
    /// The transactions since the last [`Store::take_writes`] (the tests read what one transaction held).
    #[cfg(test)]
    writes: Vec<Write>,
}

fn db(e: impl std::fmt::Display) -> villa::Error {
    villa::Error::io(format!("runtime.db: {e}"))
}

fn encode<T: Serialize>(v: &T) -> villa::Result<String> {
    serde_json::to_string(v).map_err(db)
}

fn decode<T: for<'de> Deserialize<'de>>(s: &str) -> villa::Result<T> {
    serde_json::from_str(s).map_err(db)
}

/// Writes job J, and a history row when its phase differs from WAS.
fn put(tx: &urdr::Connection, j: &Job, was: Option<&Phase>, at: u64) -> villa::Result<()> {
    let ended = j.phase.ended().map(|e| e.at as i64);
    tx.execute(
        "insert or replace into job(id, phase, ended_at, body) values (?1, ?2, ?3, ?4)",
        (&j.id, j.phase.word(), ended, encode(j)?),
    )
    .map_err(db)?;
    if was != Some(&j.phase) {
        tx.execute(
            "insert into job_event(job, at, phase) values (?1, ?2, ?3)",
            (&j.id, at as i64, encode(&j.phase)?),
        )
        .map_err(db)?;
    }
    Ok(())
}

impl Store {
    /// The store on the `runtime.db` at PATH (made and migrated when needed).
    pub fn open(path: &Path) -> villa::Result<Store> {
        let c = urdr::open_store(&urdr::StoreSpec {
            path: path.to_path_buf(),
            mode: urdr::Mode::ReadWrite {
                file_mode: 0o600,
                synchronous_full: true,
            },
            migrations: vitni::runtime_db::MIGRATIONS,
        })
        .map_err(db)?;
        Ok(Store {
            c,
            #[cfg(test)]
            writes: vec![],
        })
    }

    fn query(&self, sql: &str, arg: Option<&str>) -> villa::Result<Vec<Job>> {
        let mut st = self.c.prepare(sql).map_err(db)?;
        let bodies: Vec<String> = match arg {
            Some(a) => st
                .query_map([a], |r| r.get::<_, String>(0))
                .map_err(db)?
                .collect::<Result<_, _>>(),
            None => st
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(db)?
                .collect::<Result<_, _>>(),
        }
        .map_err(db)?;
        bodies.iter().map(|b| decode(b)).collect()
    }

    /// Job ID.
    pub fn get(&self, id: &str) -> Option<Job> {
        self.query("select body from job where id = ?1", Some(id))
            .ok()?
            .pop()
    }

    /// Every job, by id.
    pub fn jobs(&self) -> Vec<Job> {
        self.query("select body from job order by id", None)
            .unwrap_or_default()
    }

    /// The jobs that have not ended, by id.
    pub fn live(&self) -> Vec<Job> {
        self.query(
            "select body from job where phase != 'ended' order by id",
            None,
        )
        .unwrap_or_default()
    }

    /// Job ID's phase history, oldest first.
    pub fn events(&self, id: &str) -> Vec<JobEvent> {
        let read = || -> villa::Result<Vec<JobEvent>> {
            let mut st = self
                .c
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
        };
        read().unwrap_or_default()
    }

    /// The jobs held for job ID.
    fn waiting_for(&self, id: &str) -> villa::Result<Vec<Job>> {
        Ok(self
            .query(
                "select body from job where phase = 'held' order by id",
                None,
            )?
            .into_iter()
            .filter(
                |j| matches!(&j.phase, Phase::Held(Held::Needs(n)) if n.iter().any(|n| n == id)),
            )
            .collect())
    }

    /// The transactions made since the last call, in order.
    #[cfg(test)]
    pub fn take_writes(&mut self) -> Vec<Write> {
        std::mem::take(&mut self.writes)
    }

    #[cfg(test)]
    fn wrote(&mut self, w: Write) {
        self.writes.push(w);
    }

    #[cfg(not(test))]
    fn wrote(&mut self, _w: Write) {}

    /// JOB enters: held for the needs not ended, ended at once when one failed, else ready. A need the store doesn't
    /// hold is refused, naming it; so is an id it holds, unless that one has ended (a build's id is its key's: a new
    /// build of it starts over).
    pub fn submit(&mut self, mut job: Job, ctx: &Ctx) -> villa::Result<Vec<(String, Effect)>> {
        if self.get(&job.id).is_some_and(|j| j.phase.ended().is_none()) {
            return Err(villa::Error::invalid(format!(
                "job {} is in the queue already",
                job.id
            )));
        }
        let mut left = vec![];
        let mut failed = None;
        for n in &job.spec.needs {
            let Some(need) = self.get(&n.0) else {
                return Err(villa::Error::invalid(format!(
                    "job {} needs job {}, which the hub doesn't know",
                    job.id, n.0
                )));
            };
            match need.phase.ended() {
                Some(e) if !transition::passed(&e.verdict) => {
                    failed.get_or_insert((n.0.clone(), e.verdict.clone()));
                }
                Some(_) => {}
                None => left.push(n.0.clone()),
            }
        }
        job.attempt = 0;
        job.submitted = ctx.now;
        let mut fx = vec![];
        job.phase = if let Some((need, verdict)) = failed {
            let text = format!("needed job {need} ended {verdict}");
            fx.push((
                job.id.clone(),
                Effect::Ended(forseti::Verdict::Infra(text.clone())),
            ));
            Phase::Ended(End {
                verdict: forseti::Verdict::Infra(text),
                at: ctx.now,
                how: How::Need { job: need, verdict },
            })
        } else if left.is_empty() {
            transition::ready(&job, super::phase::Why::New(None), ctx)
        } else {
            Phase::Held(Held::Needs(left))
        };
        let tx = self.c.unchecked_transaction().map_err(db)?;
        tx.execute("delete from job_event where job = ?1", [&job.id])
            .map_err(db)?;
        put(&tx, &job, None, ctx.now)?;
        tx.commit().map_err(db)?;
        self.wrote(Write { put: vec![job] });
        Ok(fx)
    }

    /// EV happens to job ID: its transition, and what an end causes to the jobs held for it, in one transaction. An
    /// event its phase can't take is refused and nothing is written.
    pub fn apply(
        &mut self,
        id: &str,
        ev: Event,
        ctx: &Ctx,
    ) -> villa::Result<Vec<(String, Effect)>> {
        let job = self
            .get(id)
            .ok_or_else(|| villa::Error::not_found(format!("no job {id}")))?;
        if let Event::Placed { site, .. } = &ev
            && let Some(hosts) = self.hosts_of(&job)
            && !hosts.contains(site.name())
        {
            return Err(villa::Error::invalid(format!(
                "job {id} can't run on {}: an artifact it uses is not there",
                site.name()
            )));
        }
        let tx = self.c.unchecked_transaction().map_err(db)?;
        let mut out = vec![];
        let mut written = vec![];
        let mut todo = VecDeque::from([(job, ev)]);
        while let Some((mut j, ev)) = todo.pop_front() {
            let (phase, fx) = transition::transition(&j, &ev, ctx)?;
            if phase == j.phase && fx.is_empty() {
                continue;
            }
            let ended = phase.ended().cloned().filter(|_| j.phase.ended().is_none());
            if let Some(n) = attempt_of(&phase) {
                j.attempt = n;
            }
            let was = std::mem::replace(&mut j.phase, phase);
            put(&tx, &j, Some(&was), ctx.now)?;
            out.extend(fx.into_iter().map(|e| (j.id.clone(), e)));
            if let Some(End { verdict, .. }) = ended {
                for c in self.waiting_for(&j.id)? {
                    let ev = Event::NeedEnded {
                        job: j.id.clone(),
                        verdict: verdict.clone(),
                    };
                    todo.push_back((c, ev));
                }
            }
            written.push(j);
        }
        tx.commit().map_err(db)?;
        if !written.is_empty() {
            self.wrote(Write { put: written });
        }
        Ok(out)
    }

    /// The hub started again: every live job's [`Event::HubRestarted`] (each in its own transaction), ALIVE saying
    /// which jobs here still run. A second call changes nothing.
    pub fn restart(
        &mut self,
        alive: &dyn Fn(&str) -> bool,
        ctx: &Ctx,
    ) -> villa::Result<Vec<(String, Effect)>> {
        let mut out = vec![];
        for j in self.live() {
            let ev = Event::HubRestarted {
                alive: alive(&j.id),
            };
            out.extend(self.apply(&j.id, ev, ctx)?);
        }
        Ok(out)
    }

    /// Drops the jobs that ended before CUTOFF, with their history (`jobs.ended-days`).
    pub fn prune(&mut self, cutoff: u64) -> villa::Result<usize> {
        let tx = self.c.unchecked_transaction().map_err(db)?;
        tx.execute(
            "delete from job_event where job in (select id from job where phase = 'ended' and ended_at < ?1)",
            [cutoff as i64],
        )
        .map_err(db)?;
        let n = tx
            .execute(
                "delete from job where phase = 'ended' and ended_at < ?1",
                [cutoff as i64],
            )
            .map_err(db)?;
        tx.commit().map_err(db)?;
        Ok(n)
    }

    /// Adds artifact ROW (its build job enters).
    pub fn put_artifact(&mut self, row: &ArtifactRow) -> villa::Result<()> {
        self.c
            .execute(
                "insert or replace into job_artifact(key, builder, body) values (?1, ?2, ?3)",
                (&row.key, &row.builder, encode(row)?),
            )
            .map_err(db)?;
        Ok(())
    }

    /// Artifact KEY's row.
    pub fn artifact_row(&self, key: &str) -> Option<ArtifactRow> {
        let body: String = self
            .c
            .query_row("select body from job_artifact where key = ?1", [key], |r| {
                r.get(0)
            })
            .ok()?;
        decode(&body).ok()
    }

    /// Every artifact's row, by key.
    pub fn artifact_rows(&self) -> Vec<ArtifactRow> {
        let read = || -> villa::Result<Vec<ArtifactRow>> {
            let mut st = self
                .c
                .prepare("select body from job_artifact order by key")
                .map_err(db)?;
            let rows = st.query_map([], |r| r.get::<_, String>(0)).map_err(db)?;
            rows.map(|r| decode(&r.map_err(db)?)).collect()
        };
        read().unwrap_or_default()
    }

    /// Where artifact KEY is: present where its builder passed (unless evicted there), building while its builder
    /// lives, else absent.
    pub fn artifact(&self, key: &str) -> Artifact {
        let Some(row) = self.artifact_row(key) else {
            return Artifact::Absent;
        };
        let Some(b) = self.get(&row.builder) else {
            return Artifact::Absent;
        };
        match &b.phase {
            Phase::Ended(End {
                verdict,
                how: How::Ran(site),
                ..
            }) if transition::passed(verdict) && !row.evicted_on.contains(site.name()) => {
                Artifact::Present(site.name().to_string())
            }
            Phase::Ended(_) => Artifact::Absent,
            _ => Artifact::Building(b.id.clone()),
        }
    }

    /// The machines that hold every artifact JOB uses (their intersection); none when it uses none.
    pub fn hosts_of(&self, job: &Job) -> Option<BTreeSet<String>> {
        let mut all: Option<BTreeSet<String>> = None;
        for k in &job.uses() {
            let here: BTreeSet<String> = match self.artifact(k) {
                Artifact::Present(m) => [m].into(),
                _ => BTreeSet::new(),
            };
            all = Some(match all {
                None => here,
                Some(a) => a.intersection(&here).cloned().collect(),
            });
        }
        all
    }

    /// Artifact KEY was evicted on MACHINE.
    pub fn evicted(&mut self, key: &str, machine: &str) -> villa::Result<()> {
        let Some(mut row) = self.artifact_row(key) else {
            return Ok(());
        };
        row.evicted_on.insert(machine.to_string());
        self.put_artifact(&row)
    }
}

/// The attempt PHASE is about, if any.
fn attempt_of(p: &Phase) -> Option<u32> {
    match p {
        Phase::Offered { attempt, .. }
        | Phase::Running { attempt, .. }
        | Phase::Detached { attempt, .. }
        | Phase::Stopping { attempt, .. } => Some(*attempt),
        _ => None,
    }
}
