//! The job store: every job's one truth, the `job` table of `runtime.db`, with its artifacts' rows (`job_artifact`) and
//! each job's phase history (`job_event`), and the one writer. [`Store::apply`] runs [`super::transition`] and keeps its
//! result, with what it causes to the jobs that need it, in one transaction. Every read is a query on the store's own
//! connection, but two: the look of one tick ([`Store::begin_view`], dropped at its end) and the set of busy jobs
//! ([`Store::any_busy`]); both are written through by the writes themselves.

use super::super::attempts::Attempt;
use super::super::health::Health;
use super::super::sync::Frozen;
use super::phase::{End, Held, How, Job, Kind, Phase};
use super::transition::{self, Ctx, Effect, Event};
use forseti::Role;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;
#[cfg(any(test, feature = "test-support"))]
use std::sync::atomic::{AtomicU64, Ordering};

/// An artifact's row, one per project, key and role (one key in two projects is two artifacts): what it is, the job that
/// builds it, its pins and when it was last used. Where it is comes from the runners' presence and its builder's phase
/// ([`Store::artifact`]): nothing else says it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ArtifactRow {
    pub key: String,
    /// The role it is built in: a gate's consumer takes only a gate's build ([`serving`]).
    pub role: Role,
    pub project: String,
    /// `image` or `command`.
    pub kind: String,
    /// The first use that asked for it: `ro`, `seed`, `image` or `toolchain`.
    #[serde(rename = "use")]
    pub use_: String,
    pub size: u64,
    pub builder: String,
    /// Why it may not go: each pin's reason (a task's open evidence, the user's pin).
    pub pins: BTreeSet<String>,
    pub last_used: u64,
}

/// The roles whose builds serve a consumer of ROLE, best first: a gate takes only a gate's (an author's run built from
/// a tip pack), an author either, the gate's first.
pub fn serving(role: Role) -> &'static [Role] {
    match role {
        Role::Gate => &[Role::Gate],
        Role::Author => &[Role::Gate, Role::Author],
    }
}

/// Where an artifact is, as its builder's phase says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Artifact {
    Absent,
    Building(String),
    Present(String),
}

/// One transaction's rows: the jobs it wrote, and the `synchronous` level its commit ran at (1 NORMAL, 2 FULL; read
/// in the tests only, else 0).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Write {
    pub put: Vec<Job>,
    pub sync: i64,
}

/// The commit an outward, at-most-once effect follows (a placing: the launch here, the offer sent to a runner) is
/// durable before the effect runs (data-flow design §8.1): `synchronous = FULL` while this lives, NORMAL again after.
/// Its fsync carries the NORMAL commits before it too. So a runner never reports a job a hub that lost power doesn't
/// hold, and what a power loss may drop was followed by nothing outward (the restart story holds).
struct Durable<'a>(&'a urdr::Connection);

impl<'a> Durable<'a> {
    fn on(c: &'a urdr::Connection) -> villa::Result<Durable<'a>> {
        c.pragma_update(None, "synchronous", "FULL").map_err(db)?;
        Ok(Durable(c))
    }
}

impl Drop for Durable<'_> {
    fn drop(&mut self) {
        if let Err(e) = self.0.pragma_update(None, "synchronous", "NORMAL") {
            tracing::warn!("runtime.db: synchronous back to NORMAL: {e}");
        }
    }
}

/// The `synchronous` level a commit on C runs at now (the tests read it; elsewhere 0).
#[cfg(test)]
fn sync_of(c: &urdr::Connection) -> i64 {
    c.pragma_query_value(None, "synchronous", |r| r.get::<_, i64>(0))
        .unwrap_or(-1)
}

#[cfg(not(test))]
fn sync_of(_c: &urdr::Connection) -> i64 {
    0
}

/// One row of a job's phase history (`job_event`): when its phase (or the reason in it) changed, and to what.
#[derive(Clone, Debug, PartialEq)]
pub struct JobEvent {
    pub at: u64,
    pub phase: Phase,
}

/// A read-only look at the job table, on a connection of its own: what the job layer's sync readers (a session's
/// `jobs`, which cannot wait for the queue's owner) read while the owner works. It writes nothing and holds no
/// state of the queue: the file is the one truth, read as it was last committed.
pub struct JobReader(urdr::Connection);

impl JobReader {
    /// The reader of the `runtime.db` at PATH, which the store opened before.
    pub fn open(path: &Path) -> villa::Result<JobReader> {
        urdr::open_store(&urdr::StoreSpec {
            path: path.to_path_buf(),
            mode: urdr::Mode::ReadOnly,
            schema: Some(&vitni::runtime_db::SCHEMA),
        })
        .map(JobReader)
        .map_err(db)
    }

    /// Every job, by id.
    pub fn jobs(&self) -> Vec<Job> {
        query_on(&self.0, "select body from job order by id", None).unwrap_or_default()
    }
}

/// The jobs SQL selects on C (ARG is its one parameter).
fn query_on(c: &urdr::Connection, sql: &str, arg: Option<&str>) -> villa::Result<Vec<Job>> {
    let mut st = c.prepare(sql).map_err(db)?;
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

/// The store: a connection to `runtime.db` that only it writes the `job`, `job_artifact` and `job_event` tables
/// through.
pub struct Store {
    pub(super) c: urdr::Connection,
    /// The door each commit's version is sent on ([`Store::publish_to`]).
    pub(super) changes: super::publish::Changes,
    /// What the open found in the outbox, until [`Store::started`] takes it.
    pub(super) found: Option<urdr::outbox::Start>,
    /// The transactions since the last [`Store::take_writes`] (the tests read what one transaction held).
    #[cfg(test)]
    writes: Vec<Write>,
    /// How often each read ran ([`Store::reads`]).
    #[cfg(any(test, feature = "test-support"))]
    reads: ReadCount,
    /// The live jobs one tick looks at ([`Store::begin_view`]): open only while the tick runs.
    view: Option<TickView>,
    /// Whether the view that ended last equalled the store's live jobs.
    #[cfg(test)]
    view_ok: Option<bool>,
    /// The ids of the live jobs (a canary left out) that are anywhere but running here ([`Store::any_busy`]).
    busy: BTreeSet<String>,
}

/// One tick's look at the live jobs, read once at its start ([`Store::begin_view`]) and dropped at its end: not a cache.
/// Each write of the tick puts the jobs it wrote back ([`TickView::put`]), so it never differs from the store.
struct TickView {
    /// Every live job, a canary too, by id.
    jobs: BTreeMap<String, Job>,
}

impl TickView {
    fn of(jobs: Vec<Job>) -> TickView {
        TickView {
            jobs: jobs.into_iter().map(|j| (j.id.clone(), j)).collect(),
        }
    }

    /// JOB as written: in the view while it has not ended.
    fn put(&mut self, job: &Job) {
        if job.phase.ended().is_none() {
            self.jobs.insert(job.id.clone(), job.clone());
        } else {
            self.jobs.remove(&job.id);
        }
    }

    /// The jobs, in the store's order (by id).
    fn all(&self) -> Vec<Job> {
        self.jobs.values().cloned().collect()
    }

    /// The jobs as the store keeps them (a test compares two views by it).
    #[cfg(test)]
    fn encoded(&self) -> Vec<String> {
        self.jobs.values().filter_map(|j| encode(j).ok()).collect()
    }
}

/// How many times each read of the store ran: a test reads it before and after a tick.
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StoreReads {
    /// Calls of [`Store::live_all`] itself.
    pub live_all: u64,
    /// Calls of [`Store::live`].
    pub live: u64,
    /// Calls of [`Store::input`].
    pub input: u64,
}

#[cfg(any(test, feature = "test-support"))]
#[derive(Default)]
struct ReadCount {
    live_all: AtomicU64,
    live: AtomicU64,
    input: AtomicU64,
}

pub(super) fn db(e: impl std::fmt::Display) -> villa::Error {
    villa::Error::io(format!("runtime.db: {e}"))
}

pub(super) fn encode<T: Serialize>(v: &T) -> villa::Result<String> {
    serde_json::to_string(v).map_err(db)
}

pub(super) fn decode<T: for<'de> Deserialize<'de>>(s: &str) -> villa::Result<T> {
    serde_json::from_str(s).map_err(db)
}

/// The tables that hold rows of one job (by `job`), which go with it.
const JOB_TABLES: [&str; 7] = [
    "job_event",
    "job_input",
    "job_units",
    "attempt",
    "job_listing",
    "job_tests",
    "job_unit_pass",
];

/// Writes the effects FX as outbox rows (data-flow design §8.1), in the transaction TX that causes them.
pub(super) fn effect_rows(
    tx: &urdr::Connection,
    fx: &[(String, Effect)],
    at: u64,
) -> villa::Result<()> {
    for (job, e) in fx {
        super::publish::effect_row(tx, job, e, at)?;
    }
    Ok(())
}

/// When the clock next changes something in a job in phase P: a ready job's deadline passes (the clock acts when `now >
/// deadline`), a detached job's grace ends, a stop on a runner has waited its time (`STOP_WAIT_S`). One stopping here
/// is never due: it ends at its process's exit.
pub(super) fn due_of(p: &Phase, stop_wait_s: u64) -> Option<i64> {
    match p {
        Phase::Ready {
            deadline: Some(d), ..
        } => Some(*d as i64 + 1),
        Phase::Detached { grace_until, .. } => Some(*grace_until as i64),
        Phase::Stopping {
            site: super::phase::Site::Runner(_),
            since,
            ..
        } => Some((*since + stop_wait_s) as i64),
        _ => None,
    }
}

/// What a write of a job does with its `due_at`.
pub(super) enum Due {
    /// The phase is unchanged: leave it.
    Keep,
    Set(Option<i64>),
}

/// Writes job J (its version one more), and a history row when its phase differs from WAS in kind: another phase, or
/// another reason in it (a reason whose numbers move, a free MiB or a last-heard time, is the same step:
/// [`super::render::kind`]).
fn put(
    tx: &urdr::Connection,
    j: &Job,
    was: Option<&Phase>,
    at: u64,
    due: Due,
) -> villa::Result<()> {
    use super::render::{kind, phase};
    let ended = j.phase.ended().map(|e| e.at as i64);
    match due {
        Due::Set(d) => tx.execute(
            "insert into job(id, phase, ended_at, due_at, rev, body) values (?1, ?2, ?3, ?4, 1, ?5) \
             on conflict(id) do update set phase = excluded.phase, ended_at = excluded.ended_at, \
             due_at = excluded.due_at, rev = job.rev + 1, body = excluded.body",
            (&j.id, j.phase.word(), ended, d, encode(j)?),
        ),
        Due::Keep => tx.execute(
            "insert into job(id, phase, ended_at, due_at, rev, body) values (?1, ?2, ?3, null, 1, ?4) \
             on conflict(id) do update set phase = excluded.phase, ended_at = excluded.ended_at, \
             rev = job.rev + 1, body = excluded.body",
            (&j.id, j.phase.word(), ended, encode(j)?),
        ),
    }
    .map_err(db)?;
    let step = |p: &Phase| (p.word(), kind(&phase(p)));
    if was.map(step) != Some(step(&j.phase)) {
        tx.execute(
            "insert into job_event(job, at, phase) values (?1, ?2, ?3)",
            (&j.id, at as i64, encode(&j.phase)?),
        )
        .map_err(db)?;
    }
    Ok(())
}

/// The `runtime.db` file beside the hub's `exec` folder EXEC_ROOT (`<state>/hub/exec`): the hub migrated it before the
/// runner opens.
pub fn file_beside(exec_root: &Path) -> std::path::PathBuf {
    exec_root.with_file_name("runtime.db")
}

impl Store {
    /// The store on the `runtime.db` at PATH (made and migrated when needed). Its commits are WAL with `synchronous =
    /// NORMAL`: the file is whole after any crash, and a power loss may drop the last commits; the one an outward
    /// effect follows is made durable first ([`Durable`]).
    pub fn open(path: &Path) -> villa::Result<Store> {
        let c = urdr::open_store(&urdr::StoreSpec {
            path: path.to_path_buf(),
            mode: urdr::Mode::ReadWrite {
                file_mode: 0o600,
                synchronous_full: false,
            },
            schema: Some(&vitni::runtime_db::SCHEMA),
        })
        .map_err(db)?;
        let found = urdr::outbox::on_start(&c, super::publish::STORE).map_err(db)?;
        let mut store = Store {
            c,
            changes: Default::default(),
            found: Some(found),
            #[cfg(test)]
            writes: vec![],
            #[cfg(any(test, feature = "test-support"))]
            reads: ReadCount::default(),
            view: None,
            #[cfg(test)]
            view_ok: None,
            busy: BTreeSet::new(),
        };
        // the busy set starts from the file, and is written through from then on
        for j in store.read_live() {
            store.note(&j);
        }
        Ok(store)
    }

    /// How often the store's reads ran since it opened.
    #[cfg(any(test, feature = "test-support"))]
    pub fn reads(&self) -> StoreReads {
        StoreReads {
            live_all: self.reads.live_all.load(Ordering::Relaxed),
            live: self.reads.live.load(Ordering::Relaxed),
            input: self.reads.input.load(Ordering::Relaxed),
        }
    }

    /// A tick's look at the live jobs begins: one read of them ([`StoreReads::live_all`]), which [`Store::live`] and
    /// [`Store::live_all`] answer from until [`Store::end_view`]. Every write puts the jobs it wrote back in it.
    pub fn begin_view(&mut self) {
        debug_assert!(self.view.is_none(), "a view is open already");
        #[cfg(any(test, feature = "test-support"))]
        self.reads.live_all.fetch_add(1, Ordering::Relaxed);
        self.view = Some(TickView::of(self.read_live()));
    }

    /// The tick's look ends: the view is dropped, never kept for the next tick.
    pub fn end_view(&mut self) {
        let Some(view) = self.view.take() else {
            return;
        };
        #[cfg(test)]
        {
            self.view_ok = Some(view.encoded() == TickView::of(self.read_live()).encoded());
        }
        #[cfg(not(test))]
        drop(view);
    }

    /// Whether the view that ended last held what the store reads then (a test reads it after a tick).
    #[cfg(test)]
    pub fn view_matched(&self) -> Option<bool> {
        self.view_ok
    }

    /// JOB was written: the view and the busy set take it as it is now (write-through, in the transaction's own
    /// place).
    fn note(&mut self, job: &Job) {
        if let Some(v) = &mut self.view {
            v.put(job);
        }
        let busy = job.kind != Kind::Canary
            && job.phase.ended().is_none()
            && !matches!(
                job.phase,
                Phase::Running {
                    site: super::phase::Site::Local,
                    ..
                }
            );
        if busy {
            self.busy.insert(job.id.clone());
        } else {
            self.busy.remove(&job.id);
        }
    }

    /// Whether a live job (a canary left out) is anywhere but running here: kept as the jobs are written, so a look
    /// decodes none.
    pub fn any_busy(&self) -> bool {
        !self.busy.is_empty()
    }

    fn query(&self, sql: &str, arg: Option<&str>) -> villa::Result<Vec<Job>> {
        query_on(&self.c, sql, arg)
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

    /// The jobs that have not ended, by id, but a runner's canary: that is its health check's, never placed, counted or
    /// shown with the user's jobs ([`Store::live_all`] has it).
    pub fn live(&self) -> Vec<Job> {
        let all = match &self.view {
            Some(v) => v.all(),
            None => {
                #[cfg(any(test, feature = "test-support"))]
                self.reads.live.fetch_add(1, Ordering::Relaxed);
                self.read_live()
            }
        };
        all.into_iter().filter(|j| j.kind != Kind::Canary).collect()
    }

    /// Every job that has not ended, by id: a canary too.
    pub fn live_all(&self) -> Vec<Job> {
        if let Some(v) = &self.view {
            return v.all();
        }
        #[cfg(any(test, feature = "test-support"))]
        self.reads.live_all.fetch_add(1, Ordering::Relaxed);
        self.read_live()
    }

    /// The query behind [`Store::live`] and [`Store::live_all`].
    fn read_live(&self) -> Vec<Job> {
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

    /// How many `kv` rows the file holds (the tests read it: the runners' state is not in `kv`).
    #[cfg(test)]
    pub(super) fn kv_count(&self) -> i64 {
        self.c
            .query_row("select count(*) from kv", [], |r| r.get(0))
            .unwrap_or(-1)
    }

    /// How many unit passes the store holds (the tests read it).
    #[cfg(test)]
    pub fn pass_count(&self) -> i64 {
        self.c
            .query_row("select count(*) from job_unit_pass", [], |r| r.get(0))
            .unwrap_or(-1)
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
    pub fn submit(&mut self, job: Job, ctx: &Ctx) -> villa::Result<Vec<(String, Effect)>> {
        self.enter(job, None, ctx)
    }

    /// [`Store::submit`] with the inputs frozen for it (kept in `job_input` in the same transaction).
    pub fn enter(
        &mut self,
        mut job: Job,
        inputs: Option<&Frozen>,
        ctx: &Ctx,
    ) -> villa::Result<Vec<(String, Effect)>> {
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
        // a job id is content-keyed: the same job submitted again is the same id, and a runner keeps the folder of each
        // attempt it ran, so the number only goes up (an offer of attempt 1 again was refused there)
        job.attempt = self.get(&job.id).map_or(0, |j| j.attempt);
        job.submitted = ctx.now;
        job.input = inputs.map(|f| f.input_key.clone());
        let mut fx = vec![];
        job.phase = if let Some((need, verdict)) = failed {
            let text = format!("needed job {need} failed");
            fx.push((
                job.id.clone(),
                Effect::Ended(forseti::Verdict::Infra(text.clone())),
            ));
            Phase::Ended(End {
                verdict: forseti::Verdict::Infra(text),
                at: ctx.now,
                how: How::Need { job: need, verdict },
                failure: None,
            })
        } else if left.is_empty() {
            transition::ready(&job, super::phase::Why::New(None), ctx)
        } else {
            Phase::Held(Held::Needs(left))
        };
        let tx = self.c.unchecked_transaction().map_err(db)?;
        for t in JOB_TABLES {
            tx.execute(&format!("delete from {t} where job = ?1"), [&job.id])
                .map_err(db)?;
        }
        if let Some(f) = inputs {
            tx.execute(
                "insert into job_input(job, body) values (?1, ?2)",
                (&job.id, encode(f)?),
            )
            .map_err(db)?;
        }
        // a unit-keyed stage's file listing is kept beside the job, never in its row (which every look reads)
        if let Some(files) = job
            .place
            .pack
            .as_ref()
            .and_then(|p| p.units.as_ref())
            .and_then(|u| u.files.as_ref())
        {
            tx.execute(
                "insert into job_units(job, body) values (?1, ?2)",
                (&job.id, encode(&**files)?),
            )
            .map_err(db)?;
        }
        let due = due_of(&job.phase, ctx.stop_wait_s);
        put(&tx, &job, None, ctx.now, Due::Set(due))?;
        effect_rows(&tx, &fx, ctx.now)?;
        super::publish::transition(&self.changes, tx, std::slice::from_ref(&job.id), |_, _| {
            Ok(())
        })?;
        let sync = sync_of(&self.c);
        self.note(&job);
        self.wrote(Write {
            put: vec![job],
            sync,
        });
        Ok(fx)
    }

    /// Server JOB enters running here at once, as a [`Kind::Server`]: never placed, it takes no room and waits on no
    /// machine; each change after is [`Store::apply`]'s, as any job's (a stop, its end, a restart).
    pub fn serve(&mut self, mut job: Job, ctx: &Ctx) -> villa::Result<Vec<(String, Effect)>> {
        job.kind = super::phase::Kind::Server;
        job.spec.needs.clear();
        job.spec.artifacts.clear();
        let id = job.id.clone();
        let mut fx = self.enter(job, None, ctx)?;
        fx.extend(self.apply(
            &id,
            Event::Placed {
                site: super::phase::Site::Local,
                attempt: self.get(&id).map_or(0, |j| j.attempt) + 1,
                room: None,
            },
            ctx,
        )?);
        Ok(fx)
    }

    /// A runner's health check's canary JOB enters offered to RUNNER at once, as a [`Kind::Canary`]: the check places it
    /// itself, so the tick never does; each change after is [`Store::apply`]'s (its verdict, a stop when the runner
    /// refused it or the link was lost, a hub restart that ends it).
    pub fn canary(
        &mut self,
        mut job: Job,
        runner: &str,
        ctx: &Ctx,
    ) -> villa::Result<Vec<(String, Effect)>> {
        job.kind = Kind::Canary;
        job.spec.needs.clear();
        job.spec.artifacts.clear();
        let id = job.id.clone();
        let mut fx = self.enter(job, None, ctx)?;
        fx.extend(self.apply(
            &id,
            Event::Placed {
                site: super::phase::Site::Runner(runner.into()),
                attempt: self.get(&id).map_or(0, |j| j.attempt) + 1,
                room: None,
            },
            ctx,
        )?);
        Ok(fx)
    }

    /// JOB enters ended as END (the queue refused it at its entry: an artifact nothing says how to build): its end is
    /// kept as any other.
    pub fn submit_ended(&mut self, mut job: Job, end: End) -> villa::Result<Vec<(String, Effect)>> {
        if self.get(&job.id).is_some_and(|j| j.phase.ended().is_none()) {
            return Err(villa::Error::invalid(format!(
                "job {} is in the queue already",
                job.id
            )));
        }
        let at = end.at;
        let fx = vec![(job.id.clone(), Effect::Ended(end.verdict.clone()))];
        job.attempt = self.get(&job.id).map_or(0, |j| j.attempt);
        job.submitted = at;
        job.phase = Phase::Ended(end);
        let tx = self.c.unchecked_transaction().map_err(db)?;
        tx.execute("delete from job_event where job = ?1", [&job.id])
            .map_err(db)?;
        put(&tx, &job, None, at, Due::Set(None))?;
        effect_rows(&tx, &fx, at)?;
        super::publish::transition(&self.changes, tx, std::slice::from_ref(&job.id), |_, _| {
            Ok(())
        })?;
        let sync = sync_of(&self.c);
        self.note(&job);
        self.wrote(Write {
            put: vec![job],
            sync,
        });
        Ok(fx)
    }

    /// Job ID's frozen inputs.
    pub fn input(&self, id: &str) -> Option<Frozen> {
        #[cfg(any(test, feature = "test-support"))]
        self.reads.input.fetch_add(1, Ordering::Relaxed);
        let body: String = self
            .c
            .query_row("select body from job_input where job = ?1", [id], |r| {
                r.get(0)
            })
            .ok()?;
        decode(&body).ok()
    }

    /// Job ID's frozen file listing (`(path, git blob id)`), when it is a unit-keyed stage's: what its units' keys are
    /// computed from ([`super::super::unitcache::UnitCache::files`]).
    pub fn unit_files(&self, id: &str) -> Option<std::sync::Arc<Vec<(String, String)>>> {
        let body: String = self
            .c
            .query_row("select body from job_units where job = ?1", [id], |r| {
                r.get(0)
            })
            .ok()?;
        decode(&body).ok().map(std::sync::Arc::new)
    }

    /// Job ID's data besides its phase, changed by F (a bump, a move, why it was placed): refused when F changes its
    /// id, phase or attempt, which only [`Store::apply`] writes.
    pub fn edit(&mut self, id: &str, f: impl FnOnce(&mut Job)) -> villa::Result<Job> {
        let mut j = self
            .get(id)
            .ok_or_else(|| villa::Error::not_found(format!("no job {id}")))?;
        let (was_id, was_phase, was_attempt) = (j.id.clone(), j.phase.clone(), j.attempt);
        f(&mut j);
        if j.id != was_id || j.phase != was_phase || j.attempt != was_attempt {
            return Err(villa::Error::invalid(format!(
                "job {id}: an edit may not change its phase"
            )));
        }
        let tx = self.c.unchecked_transaction().map_err(db)?;
        put(&tx, &j, Some(&was_phase), 0, Due::Keep)?;
        super::publish::transition(
            &self.changes,
            tx,
            std::slice::from_ref(&j.id),
            |_, _| Ok(()),
        )?;
        self.note(&j);
        self.wrote(Write {
            put: vec![j.clone()],
            sync: sync_of(&self.c),
        });
        Ok(j)
    }

    /// Keeps job JOB's attempts as the attempt protocol has them now (written through, [`super::super::attempts`]).
    pub fn put_attempts(&mut self, job: &str, rows: &[(u32, Attempt)]) -> villa::Result<()> {
        let tx = self.c.unchecked_transaction().map_err(db)?;
        for (n, a) in rows {
            tx.execute(
                "insert or replace into attempt(job, n, body) values (?1, ?2, ?3)",
                (job, *n, encode(a)?),
            )
            .map_err(db)?;
        }
        tx.commit().map_err(db)?;
        Ok(())
    }

    /// Drops job JOB's attempts (the protocol forgot them).
    pub fn drop_attempts(&mut self, job: &str) -> villa::Result<()> {
        self.c
            .execute("delete from attempt where job = ?1", [job])
            .map_err(db)?;
        Ok(())
    }

    /// Every attempt kept, by job and number.
    pub fn attempt_rows(&self) -> Vec<(String, u32, Attempt)> {
        let read = || -> villa::Result<Vec<(String, u32, Attempt)>> {
            let mut st = self
                .c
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
        };
        read().unwrap_or_default()
    }

    /// EV happens to job ID: its transition, and what an end causes to the jobs held for it, in one transaction. An
    /// event its phase can't take is refused and nothing is written.
    pub fn apply(
        &mut self,
        id: &str,
        ev: Event,
        ctx: &Ctx,
    ) -> villa::Result<Vec<(String, Effect)>> {
        Ok(self.apply_cmd(id, ev, ctx, None, None, None)?.effects)
    }

    /// [`Store::apply`] as a command (`cmd`: a duplicate returns its first outcome; `expect`: the job's version the asker
    /// read, a job that moved is a conflict). EVIDENCE: the units the job ran, whose passes are written in the
    /// transaction that ends it.
    pub(super) fn apply_cmd(
        &mut self,
        id: &str,
        ev: Event,
        ctx: &Ctx,
        cmd: Option<&super::publish::Cmd>,
        expect: Option<u64>,
        evidence: Option<&super::passes::Evidence>,
    ) -> villa::Result<super::publish::Outcome> {
        if let Some(c) = cmd
            && let Some(first) = self.outcome_of(c)
        {
            return Ok(first);
        }
        let job = self
            .get(id)
            .ok_or_else(|| villa::Error::not_found(format!("no job {id}")))?;
        if let Some(seen) = expect
            && self.rev(id) != Some(seen)
        {
            return Err(villa::Error::conflict(format!(
                "job {id} changed since you read it"
            )));
        }
        if let Event::Placed { site, .. } = &ev
            && let Some(hosts) = self.hosts_of(&job)
            && !hosts.contains(site.name())
        {
            return Err(villa::Error::invalid(format!(
                "job {id} can't run on {}: an artifact it uses is not there",
                site.name()
            )));
        }
        // a placing is followed by its launch or its offer: durable first
        let durable = match &ev {
            Event::Placed { .. } => Some(Durable::on(&self.c)?),
            _ => None,
        };
        let tx = self.c.unchecked_transaction().map_err(db)?;
        let mut out = vec![];
        let mut written = vec![];
        let mut todo = VecDeque::from([(job, ev)]);
        while let Some((mut j, ev)) = todo.pop_front() {
            let (phase, fx) = transition::transition(&j, &ev, ctx)?;
            // the process facts are the job's data beside its phase, written by this one transition
            let process = matches!(ev, Event::Launched(_) | Event::Exited(_));
            if phase == j.phase && fx.is_empty() && !process {
                continue;
            }
            match &ev {
                Event::Launched(p) => j.proc = Some(p.clone()),
                Event::Exited(code) => j.exit = *code,
                // the attempt's grant stays with the job, in the transaction that decides its next one
                Event::Oom(run) if j.phase.ended().is_none() => j.oom_grants.push(run.grant),
                _ => {}
            }
            let ended = phase.ended().cloned().filter(|_| j.phase.ended().is_none());
            if let Some(n) = attempt_of(&phase) {
                j.attempt = n;
            }
            // what a job placed here holds is the placing's, kept with its phase
            if let Event::Placed { room, .. } = &ev {
                j.room = *room;
            }
            // back in the queue (a requeue): no placement, so neither its room nor why it was placed there
            if phase.queued() {
                j.room = None;
                j.placed_why = None;
            }
            let was = std::mem::replace(&mut j.phase, phase);
            let due = due_of(&j.phase, ctx.stop_wait_s);
            put(&tx, &j, Some(&was), ctx.now, Due::Set(due))?;
            // a job past its end needs its frozen inputs no more (megabytes of manifests): they go in the transaction
            // that ends it, and a job entering again writes them anew
            if j.phase.ended().is_some() && was.ended().is_none() {
                tx.execute("delete from job_input where job = ?1", [&j.id])
                    .map_err(db)?;
            }
            // a build that passed leaves the artifact on the machine it ran on
            if let (
                Some(key),
                Some(End {
                    verdict,
                    how: How::Ran(site),
                    ..
                }),
            ) = (&j.builds, j.phase.ended())
                && transition::passed(verdict)
            {
                super::presence::hold(&tx, site.name(), &j.spec.project.0, key, j.spec.role)?;
            }
            // the units it ran, passed at their keys: the job's pass index, written with its end
            if let (Some(evidence), Some(stage), Some(end)) = (evidence, &j.stage, j.phase.ended())
                && j.id == id
                && matches!(end.verdict, forseti::Verdict::Pass | forseti::Verdict::Red)
            {
                super::passes::record(&tx, &stage.digest, &j.id, end.at, evidence)?;
            }
            // a placing is followed by its launch or its offer: at most once
            if let Event::Placed { site, attempt, .. } = &ev {
                super::publish::start_row(&tx, &j.id, *attempt, site, ctx.now)?;
            }
            let fx: Vec<(String, Effect)> = fx.into_iter().map(|e| (j.id.clone(), e)).collect();
            effect_rows(&tx, &fx, ctx.now)?;
            out.extend(fx);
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
        // the checks whose last stage ended here end in the same transaction
        let ended: Vec<String> = written
            .iter()
            .filter(|j| j.phase.ended().is_some())
            .map(|j| j.id.clone())
            .collect();
        super::check::end_checks(&tx, &ended)?;
        let ids: Vec<String> = written.iter().map(|j| j.id.clone()).collect();
        let mut outcome = super::publish::Outcome {
            effects: out,
            version: 0,
        };
        super::publish::transition(&self.changes, tx, &ids, |tx, version| {
            outcome.version = version;
            match cmd {
                Some(c) => super::publish::keep_outcome(tx, c, &outcome, ctx.now),
                None => Ok(()),
            }
        })?;
        let sync = sync_of(&self.c);
        drop(durable);
        // every job the transaction wrote, a cascade's too
        for j in &written {
            self.note(j);
        }
        if !written.is_empty() {
            self.wrote(Write { put: written, sync });
        }
        Ok(outcome)
    }

    /// The hub started again: every live job's [`Event::HubRestarted`] (each in its own transaction), ALIVE saying
    /// which jobs here still run. A second call changes nothing.
    pub fn restart(
        &mut self,
        alive: &dyn Fn(&str) -> bool,
        ctx: &Ctx,
    ) -> villa::Result<Vec<(String, Effect)>> {
        let mut out = vec![];
        for j in self.live_all() {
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
        for t in JOB_TABLES {
            tx.execute(
                &format!(
                    "delete from {t} where job in (select id from job where phase = 'ended' and ended_at < ?1)"
                ),
                [cutoff as i64],
            )
            .map_err(db)?;
        }
        let n = tx
            .execute(
                "delete from job where phase = 'ended' and ended_at < ?1",
                [cutoff as i64],
            )
            .map_err(db)?;
        tx.commit().map_err(db)?;
        Ok(n)
    }

    /// Keeps artifact ROW (its build is claimed, or its pins or last use changed).
    pub fn put_artifact(&mut self, row: &ArtifactRow) -> villa::Result<()> {
        self.c
            .execute(
                "insert or replace into job_artifact(project, key, role, builder, body) \
                 values (?1, ?2, ?3, ?4, ?5)",
                (
                    &row.project,
                    &row.key,
                    row.role.name(),
                    &row.builder,
                    encode(row)?,
                ),
            )
            .map_err(db)?;
        Ok(())
    }

    /// The row of PROJECT's artifact KEY in ROLE.
    pub fn artifact_row(&self, project: &str, key: &str, role: Role) -> Option<ArtifactRow> {
        let body: String = self
            .c
            .query_row(
                "select body from job_artifact where project = ?1 and key = ?2 and role = ?3",
                [project, key, role.name()],
                |r| r.get(0),
            )
            .ok()?;
        decode(&body).ok()
    }

    /// Every artifact's row, by project, key and role.
    pub fn artifact_rows(&self) -> Vec<ArtifactRow> {
        let read = || -> villa::Result<Vec<ArtifactRow>> {
            let mut st = self
                .c
                .prepare("select body from job_artifact order by project, key, role")
                .map_err(db)?;
            let rows = st.query_map([], |r| r.get::<_, String>(0)).map_err(db)?;
            rows.map(|r| decode(&r.map_err(db)?)).collect()
        };
        read().unwrap_or_default()
    }

    /// Where PROJECT's artifact KEY built in ROLE is: present where a runner holds it, building while its builder lives,
    /// else absent (never built, failed, or its builder pruned). Another project's artifact of the same key is absent.
    pub fn artifact(&self, project: &str, key: &str, role: Role) -> Artifact {
        if let Some(m) = self.holders(project, key, role).into_iter().next() {
            return Artifact::Present(m);
        }
        let Some(row) = self.artifact_row(project, key, role) else {
            return Artifact::Absent;
        };
        match self.get(&row.builder) {
            Some(b) if b.phase.ended().is_none() => Artifact::Building(b.id),
            _ => Artifact::Absent,
        }
    }

    /// The machine a build of PROJECT's KEY that serves a consumer of ROLE is present on ([`serving`]: the best role
    /// first), and the role it was built in.
    pub fn present(&self, project: &str, key: &str, role: Role) -> Option<(String, Role)> {
        serving(role)
            .iter()
            .find_map(|r| Some((self.holders(project, key, *r).into_iter().next()?, *r)))
    }

    /// The machines that hold every artifact JOB uses that the store has a row of for its role (no artifact moves
    /// between machines): the job runs there or nowhere (an empty set: they are on different machines, or one is
    /// gone). None when it uses none the store has a row of.
    pub fn hosts_of(&self, job: &Job) -> Option<BTreeSet<String>> {
        self.hosts_for(&job.spec)
    }

    /// [`Store::hosts_of`] for a job of SPEC: its own project's artifacts only.
    pub fn hosts_for(&self, spec: &forseti::JobSpec) -> Option<BTreeSet<String>> {
        let mut all: Option<BTreeSet<String>> = None;
        let role = spec.role;
        let p = spec.project.0.as_str();
        for k in spec.artifacts.iter().map(|a| a.key.0.clone()) {
            // known: a runner holds it, or a build of it was claimed
            let known = serving(role).iter().any(|r| {
                self.artifact_row(p, &k, *r).is_some() || !self.holders(p, &k, *r).is_empty()
            });
            if !known {
                continue;
            }
            let here: BTreeSet<String> = serving(role)
                .iter()
                .map(|r| self.holders(p, &k, *r))
                .find(|h| !h.is_empty())
                .unwrap_or_default();
            all = Some(match all {
                None => here,
                Some(a) => a.intersection(&here).cloned().collect(),
            });
        }
        all
    }

    /// Runner NAME's health (its `runner_health` row): unproven when no row says otherwise.
    pub fn health(&self, name: &str) -> Health {
        self.c
            .query_row(
                "select body from runner_health where name = ?1",
                [name],
                |r| r.get::<_, String>(0),
            )
            .ok()
            .and_then(|v| decode(&v).ok())
            .unwrap_or(Health::Unproven)
    }

    /// Runner NAME's health is H now (none: the runner is gone, and its row with it).
    pub fn set_health(&mut self, name: &str, h: Option<&Health>) -> villa::Result<()> {
        match h {
            Some(h) => self.c.execute(
                "insert into runner_health(name, body) values (?1, ?2) \
                 on conflict(name) do update set body = excluded.body",
                (name, encode(h)?),
            ),
            None => self
                .c
                .execute("delete from runner_health where name = ?1", [name]),
        }
        .map_err(db)?;
        Ok(())
    }
}

/// The attempt PHASE is about, if any.
pub(super) fn attempt_of(p: &Phase) -> Option<u32> {
    match p {
        Phase::Offered { attempt, .. }
        | Phase::Running { attempt, .. }
        | Phase::Detached { attempt, .. }
        | Phase::Stopping { attempt, .. } => Some(*attempt),
        _ => None,
    }
}
