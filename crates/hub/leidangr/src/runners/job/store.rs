//! The job store: every job's one truth. The queue's owner thread decides from this state in memory ([`Store`]: the jobs
//! with their revs, the store's version and epoch, the outcomes kept for duplicate commands, the runners' fitness, the
//! artifact tables), and what each owner turn writes is one [`Batch`] of row operations that the file's urdr store commits
//! on its thread ([`super::writer`], store batch 6c). The owner reads no file: what is not in memory is read on the store
//! thread after the commit of the batch before it ([`Store::later`]).
//!
//! [`Store::apply`] runs [`super::transition`] and keeps its result, with what it causes to the jobs that need it, in the
//! open batch: one transaction on the disk, one version for the whole batch. A [`Store::open`] store (the tests of the store
//! itself) commits each call at once, on the caller's thread.

use super::super::attempts::Attempt;
use super::super::fitness::Fitness;
use super::super::sync::Frozen;
use super::gone::Gone;
use super::passes::{Listed, StageRef};
use super::phase::{End, Held, Job, Kind, Phase, RedEnd};
use super::publish::{Cmd, Outcome, Request, STORE};
use super::transition::{self, Ctx, Effect, Event};
#[cfg(any(test, feature = "test-support"))]
use super::writer::Pause;
use super::writer::{Batch, Post, RowOp, Sent, Shared, Sink, Writer};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// The writer's stall bound: no ack for this long while a batch waits is a stall of "jobs.db's writer" (M12).
pub const WRITER_ACK_BOUND: std::time::Duration = std::time::Duration::from_secs(2);

/// How long the stop and the rebuild wait for the writer to commit what it holds, in all: ten times the stall bound.
pub const CLOSE_BOUND: std::time::Duration = std::time::Duration::from_secs(10 * 2);

/// The end of the one writer of a `jobs.db`: its thread joined, its connection closed, its lease free. Made only by
/// [`Store::ended`]; the next writer of the file opens with it ([`Store::open_writer_after`], `Queue::open_after`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ended {
    path: PathBuf,
    must_exist: bool,
}

/// How far the store is behind the owner: batches sent and not acknowledged, the age of the oldest of them, and how many
/// requests wait in the store's queue.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Behind {
    pub depth: u64,
    pub age_ms: u64,
    pub queued: usize,
}

impl Behind {
    /// Whether the owner holds new starts back (`WaitReason::StoreBehind`) under the bounds S (`jobs.sizing.store`):
    /// more than `depth-max` batches wait for the writer, the oldest waits longer than `age-max-s`, or the store's queue
    /// is half full (one bound, so a full queue is `StoreBehind`, never a blocked owner). HELD: the hold is on now; it
    /// lets go only once the depth and the age are at half their bounds or less (the hysteresis: a writer at the bound
    /// does not flip the hold at each batch).
    pub fn holds_starts(&self, held: bool, s: &forseti::sizing::StoreBounds) -> bool {
        let age_max_ms = s.age_max_s.saturating_mul(1000);
        let (depth_max, age_max_ms) = if held {
            (s.depth_max / 2, age_max_ms / 2)
        } else {
            (s.depth_max, age_max_ms)
        };
        self.depth > depth_max || self.age_ms > age_max_ms || self.queued * 2 >= urdr::QUEUE
    }

    /// Whether the writer stalls: a batch waits past [`WRITER_ACK_BOUND`].
    pub fn stalled(&self) -> bool {
        self.depth > 0 && u128::from(self.age_ms) > WRITER_ACK_BOUND.as_millis()
    }
}

/// What [`Store::derived`] reads.
#[cfg(test)]
#[derive(Debug, PartialEq)]
pub(super) struct Derived {
    pub version: u64,
    pub revs: BTreeMap<String, u64>,
    pub waiting_on: BTreeMap<String, BTreeSet<String>>,
    pub cmds: BTreeMap<(String, String), Outcome>,
}

/// The hub's clock now, in milliseconds since its origin (the owner's report reads the same: `saman::owner`).
pub fn clock_ms() -> u64 {
    u64::try_from(
        crate::clock::now()
            .saturating_duration_since(stund::Instant::ORIGIN)
            .as_millis(),
    )
    .unwrap_or(u64::MAX)
}

/// One row of a job's phase history (`job_event`): when its phase (or the reason in it) changed, and to what.
#[derive(Clone, Debug, PartialEq)]
pub struct JobEvent {
    pub at: u64,
    pub phase: Phase,
}

/// A job in memory with its own count: one more for every change to it, assigned by the owner.
#[derive(Clone, Debug)]
pub struct Entry {
    pub job: Arc<Job>,
    pub rev: u64,
    /// When the clock next changes something in it ([`due_of`]), the same as its row's `due_at`.
    pub due: Option<i64>,
}

/// The first outcome of a command, with the number of the batch that holds it (0: committed before this start) and its time.
#[derive(Clone, Debug)]
pub struct Kept {
    /// Why it is not known, when its row cannot be read: the command was made, so its repeat is refused.
    pub outcome: Result<Outcome, String>,
    pub batch: u64,
    pub at: u64,
}

/// The jobs that ended, by id, each with the number of the batch that ended it (0: ended before this start). They never
/// change but by a new entry of the id or by [`Store::prune`], so they are one map that the owner and the readers share, and
/// the owner's next write of a live job copies none of it.
pub type EndedMap = BTreeMap<String, (u64, Arc<Gone>)>;

/// The live map and the shared ended map, as [`Store::both`] hands them to a reader.
pub type BothMaps = (Arc<BTreeMap<String, Entry>>, Arc<Mutex<EndedMap>>);

/// What the readers that cannot ask the owner see ([`Store::views`]): the live jobs as the owner decided them, and as the
/// last acknowledged batch left them, and the ended ones.
#[derive(Clone, Default)]
pub struct Views {
    pub mem: Arc<BTreeMap<String, Entry>>,
    pub acked: Arc<BTreeMap<String, Entry>>,
    pub ended: Arc<Mutex<EndedMap>>,
    /// The last batch the writer acknowledged as the owner published it: an ended job shows in [`Views::jobs`] `acked` from
    /// the batch that ended it.
    pub acked_seq: u64,
    /// How many records the readers of these views were given, for the test that a change of the store reads no ended job.
    #[cfg(any(test, feature = "test-support"))]
    pub given: Arc<std::sync::atomic::AtomicUsize>,
}

impl Views {
    /// Every job, by id: as the owner decided them, or ACKED as the last acknowledged batch left them. An ended job's
    /// record is unpacked for the reader: one that needs some of them says which ([`Views::jobs_where`]).
    pub fn jobs(&self, acked: bool) -> Vec<Arc<Job>> {
        self.jobs_where(acked, |_, _| true)
    }

    /// [`Views::jobs`] of the jobs that KEEP takes, by their id and whether they ended: only those records are unpacked.
    /// KEEP may read files: no lock is held while it runs.
    pub fn jobs_where(&self, acked: bool, keep: impl Fn(&str, bool) -> bool) -> Vec<Arc<Job>> {
        let live = if acked { &self.acked } else { &self.mem };
        let ended: Vec<(String, Arc<Gone>)> = saman::lock(&self.ended)
            .iter()
            .filter(|(_, (seq, _))| !acked || *seq <= self.acked_seq)
            .map(|(id, (_, g))| (id.clone(), g.clone()))
            .collect();
        let mut out: BTreeMap<&str, Arc<Job>> = live
            .iter()
            .filter(|(id, e)| keep(id, e.job.phase.ended().is_some()))
            .map(|(id, e)| (id.as_str(), e.job.clone()))
            .collect();
        // an ended job is the newer word of its id (a snapshot of the live jobs may still hold it)
        for (id, g) in &ended {
            out.remove(id.as_str());
            if keep(id, true)
                && let Some(j) = g.job()
            {
                out.insert(id, Arc::new(j));
            }
        }
        self.gave(out.into_values().collect())
    }

    /// The jobs that have not ended, by id, as the owner decided them: what is read often reads no ended job.
    pub fn live_jobs(&self) -> Vec<Arc<Job>> {
        let ended = saman::lock(&self.ended);
        let live = self
            .mem
            .iter()
            .filter(|(id, e)| e.job.phase.ended().is_none() && !ended.contains_key(*id))
            .map(|(_, e)| e.job.clone())
            .collect();
        self.gave(live)
    }

    fn gave(&self, records: Vec<Arc<Job>>) -> Vec<Arc<Job>> {
        #[cfg(any(test, feature = "test-support"))]
        self.given
            .fetch_add(records.len(), std::sync::atomic::Ordering::SeqCst);
        records
    }

    /// Whether the store holds job ID, ended or not, as the owner decided it.
    pub fn has(&self, id: &str) -> bool {
        self.mem.contains_key(id) || saman::lock(&self.ended).contains_key(id)
    }
}

/// A page of the ended jobs that a session started, as (id, session), by id, and whether more follow.
pub type EndedPage = (Vec<(String, String)>, bool);

/// The slot the owner publishes [`Views`] in.
pub type ViewSlot = Arc<Mutex<Views>>;

/// A read of the file the writer makes after the commit of the open batch: its answer.
pub type Later<R> = tokio::sync::oneshot::Receiver<R>;

/// The answer of a read the writer makes ([`Store::later`]): `Cancelled` when the writer ended before it answered.
pub async fn answered<R>(later: Later<R>) -> villa::Result<R> {
    later
        .await
        .map_err(|_| villa::Error::cancelled("the job store's writer ended"))
}

pub(in crate::runners) fn db(e: impl std::fmt::Display) -> villa::Error {
    villa::Error::io(format!("runtime.db: {e}"))
}

pub(in crate::runners) fn encode<T: Serialize>(v: &T) -> villa::Result<String> {
    serde_json::to_string(v).map_err(db)
}

pub(in crate::runners) fn decode<T: for<'de> Deserialize<'de>>(s: &str) -> villa::Result<T> {
    serde_json::from_str(s).map_err(bad_row)
}

/// A row that the file gave and that is not what its table holds ([`villa::Kind::Invalid`]): the row is bad, not the file
/// ([`db`] is the file's error).
pub(in crate::runners) fn bad_row(e: impl std::fmt::Display) -> villa::Error {
    villa::Error::invalid(format!("the row does not decode: {e}"))
}

/// F as a row operation: its error is the writer's to name.
pub(in crate::runners) fn row_op(
    f: impl FnOnce(&urdr::Connection) -> villa::Result<()> + Send + 'static,
) -> RowOp {
    Box::new(move |c| f(c).map_err(|e| urdr::Error::Refused(e.message().to_string())))
}

/// What [`Store::forget`] removed for one project: the pass rows and the recorded manifests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Forgotten {
    pub project: String,
    pub passes: u32,
    pub manifests: u32,
}

/// The number a rev has outside the store: the owner's epoch above its own count, so a rev read before an owner start never
/// matches the same count after it.
fn shown(epoch: u64, rev: u64) -> u64 {
    (epoch << 32) | (rev & 0xFFFF_FFFF)
}

/// The tables that hold rows of one job (by `job`), which go with it.
const JOB_TABLES: [&str; 10] = [
    "job_event",
    "job_input",
    "job_units",
    "attempt",
    "job_listing",
    "job_tests",
    "job_unit_pass",
    "job_unit_manifest",
    "job_unit_reads",
    "job_compile_verdict",
];

/// When the clock next changes something in a job in phase P: a ready job's deadline passes (the clock acts when `now >
/// deadline`), a frozen one's time box ends, a stop has waited its time (`STOP_WAIT_S`: on a runner the job ends, here its
/// kill is asked again, and the job ends at its process's exit). A detached job has none: the attempt protocol ends its
/// grace.
pub(super) fn due_of(p: &Phase, stop_wait_s: u64) -> Option<i64> {
    match p {
        Phase::Ready {
            deadline: Some(d), ..
        } => Some(*d as i64 + 1),
        // the clock ends a frozen attempt at its deadline (`now >= deadline`); one the user paused waits for the user
        Phase::Frozen { deadline, why, .. } if why.has_deadline() => Some(*deadline as i64),
        // a stop on a runner ends at its wait's end; one here asks for its kill again then (its end is its process's exit)
        Phase::Stopping { since, .. } => Some((*since + stop_wait_s) as i64),
        _ => None,
    }
}

/// What a write of a job does with its `due_at`.
pub(super) enum Due {
    /// The phase is unchanged: leave it.
    Keep,
    Set(Option<i64>),
}

/// The row operation that writes job J at REV, and a history row when its phase differs from WAS in kind: another phase, or
/// another reason in it (a reason whose numbers move, a free MiB or a last-heard time, is the same step:
/// [`super::render::kind`]).
fn put_op(j: &Job, was: Option<&Phase>, at: u64, due: Due, rev: u64) -> villa::Result<RowOp> {
    use super::render::{kind, phase};
    let mut job = j.clone();
    if job.phase.ended().is_some() {
        job.drop_work();
    }
    let (body, lists) = super::blobs::encode_job(&job)?;
    let id = j.id.clone();
    let word = j.phase.word().to_string();
    let ended = j.phase.ended().map(|e| e.at as i64);
    let step = |p: &Phase| (p.word(), kind(&phase(p)));
    let event = if was.map(step) != Some(step(&j.phase)) {
        Some(encode(&j.phase)?)
    } else {
        None
    };
    Ok(row_op(move |tx| {
        for (digest, text) in &lists {
            tx.execute(super::blobs::KEEP, (digest, text)).map_err(db)?;
        }
        match due {
            Due::Set(d) => tx.execute(
                "insert into job(id, phase, ended_at, due_at, rev, body) values (?1, ?2, ?3, ?4, ?5, ?6) \
                 on conflict(id) do update set phase = excluded.phase, ended_at = excluded.ended_at, \
                 due_at = excluded.due_at, rev = excluded.rev, body = excluded.body",
                (&id, &word, ended, d, rev as i64, &body),
            ),
            Due::Keep => tx.execute(
                "insert into job(id, phase, ended_at, due_at, rev, body) values (?1, ?2, ?3, null, ?4, ?5) \
                 on conflict(id) do update set phase = excluded.phase, ended_at = excluded.ended_at, \
                 rev = excluded.rev, body = excluded.body",
                (&id, &word, ended, rev as i64, &body),
            ),
        }
        .map_err(db)?;
        super::columns::set(tx, &job)?;
        if let Some(p) = &event {
            tx.execute(
                "insert into job_event(job, at, phase) values (?1, ?2, ?3)",
                (&id, at as i64, p),
            )
            .map_err(db)?;
        }
        Ok(())
    }))
}

/// The row of `status.degraded` when VIEWS say that the disk of a `jobs.db` is saturated by that store's own commits:
/// its writes wait.
pub(crate) fn waits_for_disk(
    views: Vec<urdr::disk::DiskView>,
) -> Option<runstav::methods::hub::Degraded> {
    let slow = views.into_iter().find(|view| {
        let ours = view.held_by.as_deref();
        ours.is_some_and(|store| store.ends_with("jobs.db"))
            && matches!(
                view.reading.pressure,
                urdr::pressure::Pressure::Saturated { .. }
            )
    })?;
    let why = slow.reading.pressure.why()?.text();
    Some(runstav::methods::hub::Degraded {
        part: "runners".into(),
        kind: "disk".into(),
        why: format!("jobs.db waits for the disk: {why}"),
    })
}

/// The `jobs.db` file in the folder that holds EXEC_ROOT: where a runner whose hooks name no file has it
/// ([`crate::exec::Hooks::store`]).
#[cfg(any(test, feature = "test-support"))]
pub fn file_beside(exec_root: &Path) -> std::path::PathBuf {
    let folder = exec_root.parent().unwrap_or(exec_root);
    runstav::stores::Stores::under(folder).file(runstav::stores::Kind::Jobs)
}

/// What a start finds in the file and nothing else needs to read again: the allow-lists, the attempts and the time of the
/// last whole retention, as the file held them.
#[derive(Default)]
pub(super) struct Boot {
    pub retained_at: u64,
    pub allow: Vec<super::tables::AllowRow>,
    /// The allow-lists that cannot be read.
    pub lost_allow: Vec<super::rows::BadRow>,
    pub attempts: Vec<(String, u32, Attempt)>,
}

/// The store: the owner's state in memory, the open batch of its turn, and the writer that commits the batches.
pub struct Store {
    sink: Sink,
    shared: Arc<Shared>,
    /// Each call commits at once (the tests of the store itself).
    auto: bool,
    pub(super) instance: String,
    epoch: u64,
    version: u64,
    /// The last batch numbered (sent to the writer).
    seq: u64,
    /// The jobs that have not ended (a canary too): the map every turn changes and every batch's snapshot shares, so it holds
    /// no ended job, whose number grows with the days the store keeps them. An ended job is in `ended`.
    pub(super) jobs: Arc<BTreeMap<String, Entry>>,
    ended: Arc<Mutex<EndedMap>>,
    /// The jobs set aside at the open, with why: one of a job's rows cannot be read ([`super::load::load`]). Their rows
    /// stay in the file as they are.
    unread: BTreeMap<String, String>,
    /// The packs of the artifact lists of the ended jobs ([`super::listed`]).
    shelf: super::listed::Shelf,
    pub(super) cmds: HashMap<(String, String), Kept>,
    /// The held jobs that wait for each job.
    waiting_on: BTreeMap<String, BTreeSet<String>>,
    /// Each runner's fitness ([`Fitness`]: its health, strikes and bench), as its `runner_health` row holds it.
    fitness: BTreeMap<String, Fitness>,
    /// The frozen file listings, plans and inputs of the live jobs.
    pub(super) units: super::unit_files::UnitFiles,
    pub(super) plans: HashMap<String, Listed>,
    pub(super) frozen: HashMap<String, Arc<Frozen>>,
    /// The checks the file holds, and the ends not told yet.
    pub(super) checks: BTreeSet<String>,
    pub(super) untold: Vec<runstav::methods::runners::CheckEnded>,
    /// The artifact tables.
    pub(in crate::runners) art: super::super::artifact::store::ArtState,
    pub(super) boot: Boot,
    /// What the open found in the outbox, until [`Store::started`] takes it.
    pub(super) found: Option<urdr::outbox::Start>,
    /// Whether the hub takes the jobs' ends, and the ends it has not taken yet ([`super::owed`]).
    pub(super) owes_ends: bool,
    pub(super) owed: super::owed::OwedEnds,
    /// The open batch: this turn's rows.
    batch: Batch,
    /// How many times a call changed or asked for something that an answer must wait for ([`Store::touched`]).
    touched: u64,
    /// How many times a call copied whole job bodies ([`Store::jobs`], [`Store::live`], [`Store::live_all`]); the test seam
    /// that proves a placement pass copies none.
    #[cfg(test)]
    copies: std::sync::atomic::AtomicU64,
    poison: bool,
    /// The store ended and did not take a batch: its writes are on no file and never will be.
    lost: bool,
    views: ViewSlot,
    snaps: VecDeque<(u64, Arc<BTreeMap<String, Entry>>)>,
    dirty: bool,
    /// The batches sent and not known as acknowledged, with when each was sent ([`clock_ms`]): how far the writer is behind.
    sent: VecDeque<(u64, u64)>,
    /// The file its writer thread writes ([`Store::reopen`]); none for an inline store.
    path: Option<PathBuf>,
    /// The file must be there at each open ([`urdr::StoreSpec::must_exist`]).
    must_exist: bool,
}

/// What a late frame of an attempt asks of its job ([`Store::late_facts`]): the frame may come long after the job ended,
/// so the owner keeps this much of an ended job.
pub(in crate::runners) struct LateFacts {
    pub ended: bool,
    /// The names of the job's keys: its logs may hold them.
    pub keys: Vec<String>,
    /// A later attempt runs only the rows that are left ([`crate::runners::queue::selects_rows`]).
    pub selects_rows: bool,
}

/// Where one job's record is read from ([`Store::record_at`]).
pub(in crate::runners) enum RecordAt {
    /// A job that has not ended, an end that is not committed yet, or no job: the owner has the answer.
    Here(Option<Box<Job>>),
    /// A committed end: a reader of the file has it ([`records_in`]).
    InFile(urdr::Handle),
}

/// The records of the ended jobs IDS, one answer for each, from a reader of the file: it waits for no write. None for a
/// job that the file no longer holds; an error for a row that cannot be read. They are for a list, which shows no
/// artifact list: theirs are empty (a list of a few hundred jobs read some hundred megabytes of them).
pub(in crate::runners) async fn records_in(
    reader: urdr::Handle,
    ids: Vec<String>,
) -> villa::Result<Vec<villa::Result<Option<Job>>>> {
    reader
        .read(move |c| {
            #[cfg(test)]
            read_fails()?;
            Ok(ids
                .iter()
                .map(|id| super::check::job_bare_of(c, id))
                .collect::<Vec<_>>())
        })
        .await
        .map_err(super::writer::of_store)
}

/// Test: the records of ended jobs that the lists asked for ([`crate::runners::queue::Queue::ended_records`]) in this process (a test is its
/// own process).
#[cfg(test)]
pub(crate) static RECORDS_ASKED: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Test: how many of the next reads of an ended job's record fail (a test is its own process).
#[cfg(test)]
pub(crate) static FAILED_READS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
fn read_fails() -> Result<(), urdr::Error> {
    use std::sync::atomic::Ordering::SeqCst;
    match FAILED_READS.try_update(SeqCst, SeqCst, |n| n.checked_sub(1)) {
        Ok(_) => Err(urdr::Error::Refused("the test fails this read".into())),
        Err(_) => Ok(()),
    }
}

/// N rows of the store's memory read: one unit each of the control plane's work meter (prevention D, the scale check),
/// so an owner turn that reads every job counts the jobs. The SQL reads run on the writer thread, in no owner turn.
fn rows_read(n: usize) {
    saman::plane::spend(n as u64);
}

/// What [`Store::open`] makes a store of.
#[cfg(any(test, feature = "test-support"))]
pub(super) struct Opened {
    pub c: urdr::Connection,
    pub found: urdr::outbox::Start,
}

#[cfg(any(test, feature = "test-support"))]
fn open_connection(b: &saman::Blocking, path: &Path) -> villa::Result<Opened> {
    let c = urdr::open_store(
        b,
        &urdr::StoreSpec {
            path: path.to_path_buf(),
            mode: urdr::Mode::ReadWrite { file_mode: 0o600 },
            must_exist: false,
            schema: Some(&crate::jobs_db::SCHEMA),
        },
    )
    .map_err(db)?;
    let found = urdr::outbox::on_start(&c, STORE).map_err(db)?;
    Ok(Opened { c, found })
}

impl Store {
    /// The store on the `jobs.db` at PATH (made and migrated when needed) on a disks register of its own: for the tests,
    /// which have no hub. The hub opens it on its own disks ([`Store::open_writer_at`]).
    #[cfg(any(test, feature = "test-support"))]
    pub fn open_writer(b: &saman::Blocking, path: &Path) -> villa::Result<Store> {
        Store::open_writer_on(b, path, &urdr::disk::Disks::default())
    }

    /// [`Store::open_writer_at`] that makes a missing file: a test's.
    #[cfg(any(test, feature = "test-support"))]
    pub fn open_writer_on(
        b: &saman::Blocking,
        path: &Path,
        disks: &urdr::disk::Disks,
    ) -> villa::Result<Store> {
        Store::open_writer_at(b, path, false, disks)
    }

    /// The store on the `jobs.db` at PATH (migrated when needed; one that is missing is made, or refused when it
    /// MUST_EXIST, also at each open again), committed by the file's urdr store on DISKS (the
    /// hub's: its pressure is the disk's one state). Every commit is WAL with `synchronous = FULL` (`Commit::Durable`):
    /// what the store acknowledged is on the disk. The epoch is one more, written in the store's first write. Refused
    /// (`Conflict`) while another writer of the file lives (the store's lease): one writer per file.
    pub fn open_writer_at(
        b: &saman::Blocking,
        path: &Path,
        must_exist: bool,
        disks: &urdr::disk::Disks,
    ) -> villa::Result<Store> {
        let (writer, started) = Writer::start(b, path, must_exist, disks)?;
        let super::writer::Started { mem, epoch, found } = started;
        let mut s = Store::from_parts(Sink::Thread(writer), mem, epoch, found, false);
        s.path = Some(path.to_path_buf());
        s.must_exist = must_exist;
        Ok(s)
    }

    /// The store at PATH on DISKS, opened after the store that ENDED held its file: the lease rule in the types. A file's
    /// next writer opens only with the end of the one before (`Ended`, given by [`Store::ended`] after the store's join),
    /// so no code path can open one beside a writer that has not ended; the lease stays as the last guard. Refused
    /// (`Conflict`) when ENDED is of another file.
    pub fn open_writer_after(
        b2: &saman::Blocking,
        path: &Path,
        ended: &Ended,
        disks: &urdr::disk::Disks,
    ) -> villa::Result<Store> {
        let (a, b) = (
            std::path::absolute(path).map_err(villa::Error::from)?,
            std::path::absolute(&ended.path).map_err(villa::Error::from)?,
        );
        if a != b {
            return Err(villa::Error::new(
                villa::Kind::Conflict,
                format!(
                    "the end of the writer of {} is not the end of the writer of {}",
                    b.display(),
                    a.display()
                ),
            ));
        }
        Store::open_writer_at(b2, path, ended.must_exist, disks)
    }

    /// The end of this store's urdr store: only once its thread has ended and is joined (`Ended` after [`Store::close`]
    /// or [`Store::join_writer`], or a failed group or a panic, which end it at once); none while it runs or is stuck, and
    /// none for a store with no file.
    pub fn ended(&self) -> Option<Ended> {
        match (self.sink.state(), &self.path) {
            (urdr::StoreState::Ended(_), Some(path)) => Some(Ended {
                path: path.clone(),
                must_exist: self.must_exist,
            }),
            _ => None,
        }
    }

    /// The store opened again on its file, with a new urdr store on the same disks: what a restart reads. Refused while
    /// this store's urdr store has not ended: the old and the new writer never live side by side.
    pub fn reopen(&mut self, b: &saman::Blocking) -> villa::Result<()> {
        let path = self.path.clone().ok_or_else(|| {
            villa::Error::invalid("a store with no writer thread does not open again")
        })?;
        let state = self.sink.state();
        if !state.is_end() {
            return Err(villa::Error::new(
                villa::Kind::Conflict,
                format!("the store's writer has not ended ({state:?}): it does not open again"),
            ));
        }
        let disks =
            self.sink.disks().cloned().ok_or_else(|| {
                villa::Error::invalid("a store with no disks does not open again")
            })?;
        *self = Store::open_writer_at(b, &path, self.must_exist, &disks)?;
        Ok(())
    }

    /// The hub's disks its urdr store is on (none for a store with no file): the next store of the file opens on them.
    pub fn disks(&self) -> Option<urdr::disk::Disks> {
        self.sink.disks().cloned()
    }

    /// The state of the urdr store that commits its batches: the commit path's one state.
    pub fn store_state(&self) -> urdr::StoreState {
        self.sink.state()
    }

    /// The state of the file and the epoch of this start, written.
    pub(super) fn start_from(c: &urdr::Connection) -> villa::Result<(super::load::Loaded, u64)> {
        let mem = super::load::load(c)?;
        let epoch = mem.epoch + 1;
        urdr::set_meta(c, "epoch", &epoch.to_string()).map_err(db)?;
        Ok((mem, epoch))
    }

    fn from_parts(
        sink: Sink,
        mem: super::load::Loaded,
        epoch: u64,
        found: urdr::outbox::Start,
        auto: bool,
    ) -> Store {
        let shared = sink.shared().clone();
        let jobs = Arc::new(mem.jobs);
        let ended = Arc::new(Mutex::new(
            mem.ended.into_iter().map(|(id, g)| (id, (0, g))).collect(),
        ));
        let views = Views {
            mem: jobs.clone(),
            acked: jobs.clone(),
            ended: ended.clone(),
            acked_seq: 0,
            #[cfg(any(test, feature = "test-support"))]
            given: Default::default(),
        };
        Store {
            sink,
            shared,
            auto,
            instance: mem.instance,
            epoch,
            version: mem.version,
            seq: 0,
            jobs,
            ended,
            unread: mem.unread,
            shelf: mem.shelf,
            cmds: mem.cmds,
            waiting_on: mem.waiting_on,
            fitness: mem.fitness,
            units: mem.units,
            plans: mem.plans,
            frozen: mem.frozen,
            checks: mem.checks,
            untold: mem.untold,
            art: mem.art,
            boot: mem.boot,
            owes_ends: false,
            owed: super::owed::of_start(&found),
            found: Some(found),
            batch: Batch::default(),
            touched: 0,
            #[cfg(test)]
            copies: Default::default(),
            poison: false,
            lost: false,
            views: Arc::new(Mutex::new(views)),
            snaps: VecDeque::new(),
            dirty: false,
            sent: VecDeque::new(),
            path: None,
            must_exist: false,
        }
    }

    /// The store's own version, as a number.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// This store's instance: made with the file, new when the file is made again.
    pub fn instance_id(&self) -> String {
        self.instance.clone()
    }

    /// The owner's start count: one more at each start.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// The last batch numbered.
    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// The batch that holds every write made so far: the last one sent, or the next number while a full store queue keeps
    /// the open batch here. What the store did not take as it ended has a number that is never acknowledged.
    pub fn written_in(&self) -> u64 {
        self.seq + u64::from(self.batch_open() || self.lost)
    }

    /// The last batch the store acknowledged.
    pub fn acked(&self) -> u64 {
        self.sink.acked()
    }

    /// Why no batch commits any more: a group that failed (the store's `Ended(Failed)`), or its thread's panic.
    pub fn failure(&self) -> Option<String> {
        self.sink.failure()
    }

    /// What runs when the store acknowledges a batch or ends: it wakes the owner.
    pub fn on_ack(&self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.shared.on_ack(wake);
    }

    /// How many calls changed the open batch or asked for an ack since the store opened: an answer that follows a call
    /// that moved it waits for the ack of its batch.
    pub fn touched(&self) -> u64 {
        self.touched
    }

    /// Whether the open batch holds anything.
    pub fn batch_open(&self) -> bool {
        !self.batch.is_empty()
    }

    /// The slot the readers that cannot ask the owner read ([`Views`]).
    pub fn views(&self) -> ViewSlot {
        self.views.clone()
    }

    /// The checks that ended in commits, not told yet.
    pub fn untold(&mut self) -> Vec<runstav::methods::runners::CheckEnded> {
        for e in self.shared.take_ended() {
            if !self.untold.iter().any(|u| u.check == e.check) {
                self.untold.push(e);
            }
        }
        self.untold.clone()
    }

    /// The jobs whose tree does not compile by the word of another stage of their check, once ([`super::check::early_stops`]).
    pub fn early_stops(&self) -> Vec<(String, super::phase::By)> {
        self.shared.take_stops()
    }

    /// Whether [`Store::early_stops`] has a job.
    pub fn has_early_stops(&self) -> bool {
        self.shared.has_stops()
    }

    /// Whether a check ended and was not told (the writer's, after an ack).
    pub fn has_ended_checks(&self) -> bool {
        !self.untold.is_empty() || self.shared.has_ended()
    }

    fn stage(&mut self, op: RowOp) {
        self.batch.ops.push(op);
        self.touched += 1;
    }

    /// The version of the open batch: one more than the store's the first time a job is written in it, the same after.
    fn batch_version(&mut self) -> u64 {
        if let Some(v) = self.batch.version {
            return v;
        }
        self.version += 1;
        self.batch.version = Some(self.version);
        self.stage(row_op(|tx| {
            urdr::version::bump(tx, STORE).map(|_| ()).map_err(db)
        }));
        self.version
    }

    /// Row operation OP is part of the open batch (a write of the queue's own rows: `rq_rows`, `rq_history`, `graph_event`,
    /// the disk register's).
    pub fn write_rows(&mut self, op: RowOp) -> villa::Result<()> {
        self.stage(op);
        self.done();
        Ok(())
    }

    /// F reads the file after the commit of the open batch (and every batch before it); the answer comes on the returned
    /// receiver. The owner never reads the file itself.
    pub fn later<R: Send + 'static>(
        &mut self,
        f: impl FnOnce(&urdr::Connection) -> R + Send + 'static,
    ) -> Later<R> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let post: Post = Box::new(move |c| {
            saman::delivered(tx.send(f(c)), "a read of the job store");
        });
        self.batch.posts.push(post);
        self.touched += 1;
        self.done();
        rx
    }

    /// F runs on the writer thread after the commit of the open batch, with no answer to the owner: it sends what it
    /// finds as a message of its own (a read whose answer is a step of the owner, not a value an asker waits for).
    pub(in crate::runners) fn on_writer(
        &mut self,
        f: impl FnOnce(&urdr::Connection) + Send + 'static,
    ) {
        self.batch.posts.push(Box::new(f));
        self.touched += 1;
        self.done();
    }

    /// The turn ends: the open batch is numbered and handed to the store. An empty batch is not sent. A full store queue
    /// takes no number: the batch stays open, whole, and goes with the next seal (the owner's next turn, which the store's
    /// next ack starts: an event, never a timer, and the owner never blocks). The batch's reads go with it, and run after
    /// its commit and before its ack.
    pub fn seal(&mut self) {
        if self.poison {
            self.poison = false;
            self.batch.ops.push(Box::new(|_| Err(urdr::Error::Aborted)));
        }
        if self.batch.is_empty() {
            return;
        }
        let mut b = std::mem::take(&mut self.batch);
        b.seq = self.seq + 1;
        match self.sink.send(b) {
            Sent::Full(back) => {
                tracing::debug!(
                    "runners: the job store's queue is full: batch {} waits for the next seal",
                    back.seq
                );
                self.batch = back;
                return;
            }
            Sent::Ended => {
                // the store has ended: its state says why, and the owner learns it at its wake ([`Store::failure`])
                tracing::error!("runners: the job store has ended: a batch is not committed");
                self.lost = true;
                return;
            }
            Sent::Taken => {}
        }
        self.seq += 1;
        if self.dirty {
            self.dirty = false;
            let snap = self.jobs.clone();
            saman::lock(&self.views).mem = snap.clone();
            self.snaps.push_back((self.seq, snap));
        }
        self.sent.push_back((self.seq, clock_ms()));
        self.publish_acked();
    }

    /// How far the store is behind now: the batches sent and not acknowledged, how long the oldest of them waits, and how
    /// many requests wait in the store's queue.
    pub fn behind(&mut self) -> Behind {
        let acked = self.acked();
        while self.sent.front().is_some_and(|(n, _)| *n <= acked) {
            self.sent.pop_front();
        }
        Behind {
            depth: self.seq.saturating_sub(acked),
            age_ms: self
                .sent
                .front()
                .map_or(0, |(_, at)| clock_ms().saturating_sub(*at)),
            queued: self.sink.queued(),
        }
    }

    /// When the oldest batch that waits for the writer was sent ([`clock_ms`]), if one waits.
    pub fn oldest_sent_ms(&mut self) -> Option<u64> {
        self.behind();
        self.sent.front().map(|(_, at)| *at)
    }

    /// The acknowledged view moves to the last snapshot the writer has committed.
    pub fn publish_acked(&mut self) {
        let acked = self.acked();
        let mut last = None;
        while self.snaps.front().is_some_and(|(n, _)| *n <= acked) {
            last = self.snaps.pop_front().map(|(_, s)| s);
        }
        let mut views = saman::lock(&self.views);
        views.acked_seq = acked;
        if let Some(s) = last {
            views.acked = s;
        }
    }

    /// An `auto` store commits what its call staged.
    fn done(&mut self) {
        if self.auto {
            self.seal();
        }
    }

    /// The turn ends and this waits, at most BOUND (`jobs.sizing.store.ask-bound-s`) on the hub's clock, until the store has acknowledged every
    /// batch, the open one too (a batch that a full queue kept goes at a seal after the next ack), or has ended. Each
    /// look follows the store's wake (its ack or its end).
    pub fn flush(&mut self, b: &saman::Blocking, bound: std::time::Duration) {
        let until = crate::clock::now() + bound;
        loop {
            // the wake is asked for before the look, so an ack between the two is not lost
            let woken = self.shared.next_wake();
            self.seal();
            if (!self.batch_open() && self.acked() >= self.seq) || self.sink.state().is_end() {
                break;
            }
            let now = crate::clock::now();
            if now >= until {
                // a store that ended answers nothing: the owner learns it from the failure, not from this wait
                tracing::debug!("runners: the job store did not acknowledge a flush");
                break;
            }
            if super::writer::recv_within(b, &woken, until - now).is_none() {
                tracing::debug!("runners: the job store did not acknowledge a flush");
                break;
            }
        }
        self.publish_acked();
    }

    /// The store is told to end after every batch sent so far, and waited for within BOUND on the hub's clock: `Ended` or
    /// `Stuck` ([`super::writer::Writer::close`]). The open batch is dropped.
    pub fn close(&mut self, b: &saman::Blocking, bound: std::time::Duration) -> urdr::StoreState {
        self.batch = Batch::default();
        let state = self.sink.close(b, bound);
        self.publish_acked();
        state
    }

    /// A stuck store waited for with no bound, after the forced end was asked for (the process ends first when the
    /// thread does not): `Ended`, with the thread's own end (`StuckClose` when it gave none; never read as a panic).
    pub fn join_writer(&mut self) -> urdr::StoreState {
        let state = self.sink.join();
        self.publish_acked();
        state
    }

    /// The store thread takes no batch until the guard is dropped.
    #[cfg(any(test, feature = "test-support"))]
    pub fn pause_writer(&self, b: &saman::Blocking) -> Pause {
        self.sink.pause(b, self.seq)
    }

    /// The next batch fails in the writer (a test of the commit's failure).
    #[cfg(any(test, feature = "test-support"))]
    pub fn fail_next_batch(&mut self) {
        self.poison = true;
    }

    /// The number of the batch that holds the outcome of command CMD (0: committed before this start).
    #[cfg(test)]
    pub(super) fn outcome_batch(&self, cmd: &Cmd) -> Option<u64> {
        self.cmds
            .get(&(cmd.actor.to_string(), cmd.req.to_string()))
            .map(|k| k.batch)
    }

    /// The fields a start derives from the file, as they stand: the version, each job's rev (without the epoch), the index of
    /// the held jobs by the job they wait on (no empty set), and the outcomes kept for duplicates (test 19).
    #[cfg(test)]
    pub(super) fn derived(&self) -> Derived {
        Derived {
            version: self.version,
            revs: self
                .jobs
                .iter()
                .map(|(id, e)| (id.clone(), e.rev))
                .chain(
                    saman::lock(&self.ended)
                        .iter()
                        .map(|(id, (_, g))| (id.clone(), g.rev)),
                )
                .collect(),
            waiting_on: self
                .waiting_on
                .iter()
                .filter(|(_, held)| !held.is_empty())
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            cmds: self
                .cmds
                .iter()
                .filter_map(|(k, v)| Some((k.clone(), v.outcome.clone().ok()?)))
                .collect(),
        }
    }

    /// Job ID's entry, live or ended: an ended job's record is unpacked, so a reader of one fact takes [`Store::ask`].
    fn entry(&self, id: &str) -> Option<Entry> {
        self.jobs.get(id).cloned().or_else(|| {
            let g = self.gone(id)?;
            Some(Entry {
                job: Arc::new(g.job()?),
                rev: g.rev,
                due: None,
            })
        })
    }

    /// What stays of ended job ID.
    fn gone(&self, id: &str) -> Option<Arc<Gone>> {
        saman::lock(&self.ended).get(id).map(|(_, g)| g.clone())
    }

    /// One fact of job ID, from its record while it has not ended (LIVE), else from what stays of it (ENDED).
    fn ask<T>(
        &self,
        id: &str,
        live: impl FnOnce(&Entry) -> T,
        ended: impl FnOnce(&Gone) -> T,
    ) -> Option<T> {
        match self.jobs.get(id) {
            Some(e) => Some(live(e)),
            None => self.gone(id).map(|g| ended(&g)),
        }
    }

    /// Job ID's own count as the store keeps it.
    fn count(&self, id: &str) -> Option<u64> {
        self.ask(id, |e| e.rev, |g| g.rev)
    }

    // A reader says what it needs of a job: whether the store holds it, a live job, one short fact of any job, or the
    // whole record. An ended job's record is to leave the memory (job record design): a reader of a job that may have
    // ended long ago takes a fact, and only a reader of a live job or of an end not committed yet takes the record.

    /// Whether the store holds job ID, ended or not.
    pub fn holds(&self, id: &str) -> bool {
        self.ask(id, |_| (), |_| ()).is_some()
    }

    /// Job ID while it has not ended.
    pub fn live_job(&self, id: &str) -> Option<Job> {
        self.jobs
            .get(id)
            .filter(|e| e.job.phase.ended().is_none())
            .map(|e| (*e.job).clone())
    }

    /// How job ID ended: its verdict. None while it has not ended, and for a job the store does not hold.
    pub fn verdict(&self, id: &str) -> Option<forseti::Verdict> {
        let of = |p: &Phase| p.ended().map(|end| end.verdict.clone());
        self.ask(id, |e| of(&e.job.phase), |g| of(&g.phase))?
    }

    /// Job ID's attempt, ended or not.
    pub fn attempt(&self, id: &str) -> Option<u32> {
        self.ask(id, |e| e.job.attempt, |g| g.attempt)
    }

    /// Where job ID stands, ended or not.
    pub fn phase(&self, id: &str) -> Option<Phase> {
        self.ask(id, |e| e.job.phase.clone(), |g| g.phase.clone())
    }

    /// What kind of job ID is, ended or not.
    pub(in crate::runners) fn kind(&self, id: &str) -> Option<Kind> {
        self.ask(id, |e| e.job.kind, |g| g.kind)
    }

    /// The stage and the tree that job ID runs or ran.
    pub(in crate::runners) fn stage_ref(&self, id: &str) -> Option<StageRef> {
        self.ask(id, |e| e.job.stage.clone(), |g| g.stage.clone())?
    }

    /// The red ends of build ID ([`Job::red_ends`]); none for a job the store does not hold.
    pub(in crate::runners) fn red_ends(&self, id: &str) -> Vec<RedEnd> {
        self.ask(id, |e| e.job.red_ends(), |g| g.reds.clone())
            .unwrap_or_default()
    }

    /// The whole record of job ID, ended or not: for a reader that needs more than the facts above.
    pub fn record(&self, id: &str) -> Option<Job> {
        self.entry(id).map(|e| (*e.job).clone())
    }

    /// The ended jobs for a list: the records of those whose end is not committed yet (the owner's word, and no wait for
    /// the writer), and the facts of the others, whose records the file holds.
    pub(in crate::runners) fn ended_for_list(&self) -> (Vec<Arc<Job>>, Vec<super::EndedFacts>) {
        let acked = self.acked();
        let (mut here, mut in_file) = (Vec::new(), Vec::new());
        for (id, (seq, g)) in saman::lock(&self.ended).iter() {
            if *seq <= acked {
                in_file.push(super::EndedFacts {
                    id: id.clone(),
                    submitted: g.submitted,
                    session: g.session.clone(),
                    listed: g.listed,
                });
            } else if let Some(j) = g.job() {
                here.push(Arc::new(j));
            }
        }
        rows_read(here.len() + in_file.len());
        (here, in_file)
    }

    /// Job ID's [`LateFacts`]; none for a job the store does not hold.
    pub(in crate::runners) fn late_facts(&self, id: &str) -> Option<LateFacts> {
        self.ask(
            id,
            |e| LateFacts {
                ended: e.job.phase.ended().is_some(),
                keys: e.job.place.keys.clone(),
                selects_rows: crate::runners::queue::selects_rows(
                    &e.job.spec,
                    e.job.place.suite.as_ref(),
                ),
            },
            |g| LateFacts {
                ended: true,
                keys: g.keys.clone(),
                selects_rows: g.selects_rows,
            },
        )
    }

    /// The readers of the file ([`records_in`]); none for a store with no thread of its own.
    pub(in crate::runners) fn reader(&self) -> Option<urdr::Handle> {
        self.sink.reader()
    }

    /// Job ID's record: from the file when its end is committed, else from the owner.
    pub(in crate::runners) fn record_at(&mut self, id: &str) -> RecordAt {
        let acked = self.acked();
        let in_file = saman::lock(&self.ended)
            .get(id)
            .is_some_and(|(seq, _)| *seq <= acked);
        if !self.jobs.contains_key(id)
            && in_file
            && let Some(reader) = self.reader()
        {
            return RecordAt::InFile(reader);
        }
        RecordAt::Here(self.record(id).map(Box::new))
    }

    /// [`Store::record`] under the name the store's own tests use.
    #[cfg(test)]
    pub fn get(&self, id: &str) -> Option<Job> {
        self.record(id)
    }

    /// Job ID's own count as outside readers see it: one more for every change to it, under the owner's epoch.
    pub fn rev(&self, id: &str) -> Option<u64> {
        self.count(id).map(|rev| shown(self.epoch, rev))
    }

    /// The jobs that have not ended as they are now, to read after the owner has gone on (nothing is copied: the owner
    /// changes its own copy on the next write).
    pub fn snapshot(&self) -> Arc<BTreeMap<String, Entry>> {
        self.jobs.clone()
    }

    /// The live map and the ended map as they are now, to look up a job of any phase after the owner has gone on.
    pub fn both(&self) -> BothMaps {
        (self.jobs.clone(), self.ended.clone())
    }

    /// The ended jobs that a session started, as (id, session), by id: those after AFTER, LIMIT of them at most, and
    /// whether more follow.
    pub fn ended_sessions(&self, after: Option<&str>, limit: usize) -> EndedPage {
        use std::ops::Bound::{Excluded, Unbounded};
        let from = after.map_or(Unbounded, Excluded);
        let of = |(id, e): (&String, &Entry)| {
            let session = e.job.session.clone()?;
            e.job.phase.ended()?;
            Some((id.clone(), session))
        };
        // one more than asked for says whether more follow
        let mut out: Vec<(String, String)> = saman::lock(&self.ended)
            .range::<str, _>((from, Unbounded))
            .filter_map(|(id, (_, g))| Some((id.clone(), g.session.clone()?)))
            .take(limit.saturating_add(1))
            .collect();
        // a job that ended and has not left the live map yet
        out.extend(
            self.jobs
                .range::<str, _>((from, Unbounded))
                .filter_map(of)
                .take(limit.saturating_add(1)),
        );
        out.sort();
        out.dedup_by(|a, b| a.0 == b.0);
        let more = out.len() > limit;
        out.truncate(limit);
        rows_read(out.len());
        (out, more)
    }

    /// The ids of every job, ended or not, or of the jobs of SESSION (whose own session is none: those with none), by id.
    /// A canary is no user's job.
    pub fn job_ids(&self, session: Option<&Option<String>>) -> Vec<String> {
        let of = |kind: Kind, of: &Option<String>| {
            kind != Kind::Canary && session.is_none_or(|s| of == s)
        };
        let mut out: Vec<String> = self
            .jobs
            .values()
            .filter(|e| of(e.job.kind, &e.job.session))
            .map(|e| e.job.id.clone())
            .collect();
        out.extend(
            saman::lock(&self.ended)
                .iter()
                .filter(|(_, (_, g))| of(g.kind, &g.session))
                .map(|(id, _)| id.clone()),
        );
        out.sort();
        out.dedup();
        rows_read(out.len());
        out
    }

    /// Every job, ended or not, as the store holds it (an `Arc`, no body copied), by id.
    pub fn all_arcs(&self) -> Vec<Arc<Job>> {
        let mut all: Vec<Arc<Job>> = self.jobs.values().map(|e| e.job.clone()).collect();
        let ended: Vec<Arc<Gone>> = saman::lock(&self.ended)
            .values()
            .map(|(_, g)| g.clone())
            .collect();
        all.extend(ended.iter().filter_map(|g| g.job()).map(Arc::new));
        rows_read(all.len());
        all.sort_by(|a, b| a.id.cmp(&b.id));
        all
    }

    /// Every job, by id.
    pub fn jobs(&self) -> Vec<Job> {
        self.copied();
        self.all_arcs().iter().map(|j| (**j).clone()).collect()
    }

    /// How many jobs the owner's map holds for the writes of each turn (the jobs that have not ended), and how many ended
    /// ones the store keeps beside it.
    #[cfg(test)]
    pub(in crate::runners) fn held(&self) -> (usize, usize) {
        (self.jobs.len(), saman::lock(&self.ended).len())
    }

    /// How many calls copied whole job bodies so far.
    #[cfg(test)]
    pub(in crate::runners) fn copies(&self) -> u64 {
        self.copies.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// A call copies whole job bodies: counted for the test that proves a placement pass copies none.
    fn copied(&self) {
        #[cfg(test)]
        self.copies
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// [`Store::live`] without a copy of any body: each job as the store holds it (an `Arc`, so a pass that reads the
    /// jobs four times copies four pointers per job, not four bodies of 0.5 to 0.9 MB).
    pub fn live_arcs(&self) -> Vec<Arc<Job>> {
        rows_read(self.jobs.len());
        self.jobs
            .values()
            .filter(|e| e.job.phase.ended().is_none() && e.job.kind != Kind::Canary)
            .map(|e| e.job.clone())
            .collect()
    }

    /// Every job that has not ended, a canary too, without a copy of any body.
    pub(in crate::runners) fn unended_arcs(&self) -> Vec<Arc<Job>> {
        rows_read(self.jobs.len());
        self.jobs.values().map(|e| e.job.clone()).collect()
    }

    /// [`Store::live_all`] without a copy of any body.
    pub fn live_all_arcs(&self) -> Vec<Arc<Job>> {
        rows_read(self.jobs.len());
        self.jobs
            .values()
            .filter(|e| e.job.phase.ended().is_none())
            .map(|e| e.job.clone())
            .collect()
    }

    /// The jobs that have not ended, by id, but a runner's canary: that is its health check's, never placed, counted or
    /// shown with the user's jobs ([`Store::live_all`] has it).
    pub fn live(&self) -> Vec<Job> {
        self.copied();
        rows_read(self.jobs.len());
        self.jobs
            .values()
            .filter(|e| e.job.phase.ended().is_none() && e.job.kind != Kind::Canary)
            .map(|e| (*e.job).clone())
            .collect()
    }

    /// Every job that has not ended, by id: a canary too.
    pub fn live_all(&self) -> Vec<Job> {
        self.copied();
        rows_read(self.jobs.len());
        self.jobs
            .values()
            .filter(|e| e.job.phase.ended().is_none())
            .map(|e| (*e.job).clone())
            .collect()
    }

    /// Whether a job runs here now (starting, running or stopping on this machine): what its use of memory needs a reading
    /// for.
    pub fn any_here(&self) -> bool {
        rows_read(self.jobs.len());
        self.jobs
            .values()
            .any(|e| e.job.phase.ended().is_none() && e.job.phase.here())
    }

    /// Whether a live job (a canary left out) is anywhere but running here.
    pub fn any_busy(&self) -> bool {
        rows_read(self.jobs.len());
        self.jobs.values().any(|e| {
            let j = &e.job;
            j.kind != Kind::Canary
                && j.phase.ended().is_none()
                && !matches!(
                    j.phase,
                    Phase::Starting {
                        site: super::phase::Site::Local,
                        ..
                    } | Phase::Running {
                        site: super::phase::Site::Local,
                        ..
                    }
                )
        })
    }

    /// Runner NAME's fitness: unproven with no strike when no row says otherwise.
    pub fn fitness(&self, name: &str) -> Fitness {
        self.fitness.get(name).cloned().unwrap_or_default()
    }

    /// Job ID's frozen inputs.
    pub fn input(&self, id: &str) -> Option<Arc<Frozen>> {
        self.frozen.get(id).cloned()
    }

    /// Job ID's frozen file listing (`(path, git blob id)`), when it is a unit-keyed stage's: what its units' keys are
    /// computed from ([`super::super::unitcache::UnitCache::files`]).
    pub fn unit_files(&self, id: &str) -> Option<Arc<Vec<forseti::passkey::TreeFile>>> {
        self.units.get(id)
    }

    /// Why job ID was set aside at the open: one of its rows cannot be read. None: it was not.
    pub fn unread(&self, id: &str) -> Option<&str> {
        self.unread.get(id).map(String::as_str)
    }

    /// The error for a job ID that the store does not hold: set aside with its reason, or not known.
    fn missing(&self, id: &str) -> villa::Error {
        villa::Error::not_found(match self.unread(id) {
            Some(why) => format!("job {id}: {why}"),
            None => format!("no job {id}"),
        })
    }

    /// The allow-lists the file held at the open (read once, before the owner's first message), and the ones of it that
    /// cannot be read.
    pub(in crate::runners) fn boot_allow(
        &self,
    ) -> (Vec<super::tables::AllowRow>, &[super::rows::BadRow]) {
        (self.boot.allow.clone(), &self.boot.lost_allow)
    }

    /// When the last whole retention began, as the file held it at the open ([`super::retention`]); 0: none.
    pub(in crate::runners) fn boot_retained_at(&self) -> u64 {
        self.boot.retained_at
    }

    /// Every attempt kept at the open, by job and number. The restore takes them, once: the queue holds them from then on.
    pub fn attempt_rows(&mut self) -> Vec<(String, u32, Attempt)> {
        std::mem::take(&mut self.boot.attempts)
    }

    /// The jobs `job` waits for as an index: the held jobs that wait for job ID.
    fn waiting_for(&self, id: &str, staged: &BTreeMap<String, Job>) -> Vec<Job> {
        self.waiting_on
            .get(id)
            .into_iter()
            .flatten()
            .filter_map(|w| {
                staged.get(w).cloned().or_else(|| self.live_job(w)).filter(
                    |j| matches!(&j.phase, Phase::Held(h) if h.needs().iter().any(|n| n == id)),
                )
            })
            .collect()
    }

    /// J is now the job's state in memory (the next rev), and the held jobs index follows.
    fn keep(&mut self, j: Job, due: Due) {
        // an ended job waits for nothing and has no due time, so its record is not read back here
        let was = self.jobs.get(&j.id);
        let rev = self.next_rev(&j.id);
        let due = match due {
            Due::Set(d) => d,
            Due::Keep => was.and_then(|e| e.due),
        };
        // a dependent that waits (held for its needs, or paused with needs left) is in the index of each need
        let held = was.and_then(|e| match &e.job.phase {
            Phase::Held(h) => Some(h.clone()),
            _ => None,
        });
        if let Some(h) = held {
            for need in h.needs() {
                if let Some(set) = self.waiting_on.get_mut(need) {
                    set.remove(&j.id);
                }
            }
        }
        if let Phase::Held(h) = &j.phase {
            for need in h.needs() {
                self.waiting_on
                    .entry(need.clone())
                    .or_default()
                    .insert(j.id.clone());
            }
        }
        if j.phase.ended().is_some() {
            self.waiting_on.remove(&j.id);
            self.frozen.remove(&j.id);
            self.units.remove(&j.id);
            self.plans.remove(&j.id);
        }
        let id = j.id.clone();
        let ended = j.phase.ended().is_some();
        if ended {
            self.owe_end(&j);
            // an ended job leaves the map every turn changes (its copy at the next write is the live jobs', not the days of
            // ended ones); it shows as acknowledged from the batch that ends it, and keeps the number it had when it only changes
            let gone = Gone::of(j, rev, &mut self.shelf);
            let mut slot = saman::lock(&self.ended);
            let seq = slot.get(&id).map_or(self.seq + 1, |(seq, _)| *seq);
            slot.insert(id.clone(), (seq, gone));
            drop(slot);
            if self.jobs.contains_key(&id) {
                Arc::make_mut(&mut self.jobs).remove(&id);
                self.dirty = true;
            }
        } else {
            saman::lock(&self.ended).remove(&id);
            let entry = Entry {
                job: Arc::new(j),
                rev,
                due,
            };
            Arc::make_mut(&mut self.jobs).insert(id, entry);
            self.dirty = true;
        }
    }

    /// The rev job ID will have after its next write.
    fn next_rev(&self, id: &str) -> u64 {
        self.count(id).unwrap_or(0) + 1
    }

    /// JOB enters: held for the needs not ended, ended at once when one failed, else ready. A need the store doesn't
    /// hold is refused, naming it; so is an id it holds, unless that one has ended (a build's id is its key's: a new
    /// build of it starts over).
    pub fn submit(&mut self, job: Job, ctx: &Ctx) -> villa::Result<Vec<(String, Effect)>> {
        self.enter(job, None, ctx)
    }

    /// The job that REQUEST made before, when it did: none for a new one, an error when its name was used for something
    /// else. It holds after the job ended, for as long as the retention keeps the request.
    pub fn made_by(&mut self, request: &Request) -> Option<villa::Result<String>> {
        let kept = self
            .cmds
            .get(&(super::publish::HUB.to_string(), request.req.clone()))?;
        let answer = match &kept.outcome {
            Ok(Outcome {
                made: Some(made), ..
            }) if made.what == request.what => Ok(made.job.clone()),
            Ok(_) => Err(villa::Error::refused(format!(
                "the request {} was made before for something else: it is not made again",
                request.req
            ))),
            Err(why) => Err(villa::Error::refused(format!(
                "the request {} was made before, and its answer cannot be read ({why}): it is not made again",
                request.req
            ))),
        };
        // the answer waits for the batch of the first
        self.touched += 1;
        Some(answer)
    }

    /// [`Store::submit`] with the inputs frozen for it (kept in `job_input` in the same transaction).
    pub fn enter(
        &mut self,
        job: Job,
        inputs: Option<&Frozen>,
        ctx: &Ctx,
    ) -> villa::Result<Vec<(String, Effect)>> {
        self.enter_once(job, inputs, None, ctx)
    }

    /// [`Store::enter`] as REQUEST: its record goes in the transaction of the job's row, so a crash leaves both or
    /// neither.
    pub fn enter_once(
        &mut self,
        mut job: Job,
        inputs: Option<&Frozen>,
        request: Option<&Request>,
        ctx: &Ctx,
    ) -> villa::Result<Vec<(String, Effect)>> {
        if self.jobs.contains_key(&job.id) {
            return Err(villa::Error::invalid(format!(
                "job {} is in the queue already",
                job.id
            )));
        }
        // the rows of a job set aside stay as they are: no job of its id writes over them, and none can wait for its end
        let named = std::iter::once(&job.id).chain(job.spec.needs.iter().map(|n| &n.0));
        for id in named {
            if self.unread(id).is_some() {
                return Err(self.missing(id));
            }
        }
        let mut left = vec![];
        let mut failed = None;
        let mut built_on = None;
        for n in &job.spec.needs {
            let ends = |p: &Phase, no_tree: Option<super::phase::By>| {
                p.ended().map(|e| (e.clone(), no_tree))
            };
            let Some(need) = self.ask(
                &n.0,
                |e| ends(&e.job.phase, e.job.no_tree()),
                |g| ends(&g.phase, g.no_tree.clone()),
            ) else {
                return Err(villa::Error::invalid(format!(
                    "job {} needs job {}, which the hub doesn't know",
                    job.id, n.0
                )));
            };
            match need {
                Some((end, no_tree)) if !transition::passed(&end.verdict) => {
                    failed.get_or_insert_with(|| {
                        transition::failed_need(&n.0, &end.verdict, no_tree.as_ref(), ctx.now)
                    });
                }
                Some((end, _)) => built_on = built_on.or(job.result_on(&n.0, &end)),
                None => left.push(n.0.clone()),
            }
        }
        if let (Some(s), Some(on)) = (&mut job.place.start_on, built_on) {
            s.on = Some(on);
        }
        // a job id is content-keyed: the same job submitted again is the same id, and a runner keeps the folder of each
        // attempt it ran, so the number only goes up (an offer of attempt 1 again was refused there)
        // (and a build keeps on which trees it ended red)
        if let Some(attempt) = self.attempt(&job.id) {
            job.attempt = attempt;
            job.reds = self.red_ends(&job.id);
        } else {
            job.attempt = 0;
        }
        job.submitted = ctx.now;
        job.input = inputs.map(|f| f.input_key.clone());
        let mut fx = vec![];
        job.phase = if let Some((verdict, how)) = failed {
            fx.push((job.id.clone(), Effect::Ended(verdict.clone())));
            Phase::Ended(End {
                verdict,
                at: ctx.now,
                how,
                failure: None,
                cache: None,
                phases: vec![],
            })
        } else if left.is_empty() {
            transition::ready(&job, super::phase::Why::New(None), ctx)
        } else {
            Phase::Held(Held::Needs(left))
        };
        // everything that can fail is made before the first write
        let frozen_body = inputs.map(encode).transpose()?;
        let units_body = job
            .place
            .pack
            .as_ref()
            .and_then(|p| p.units.as_ref())
            .and_then(|u| u.files.as_ref())
            .map(|files| encode(&**files))
            .transpose()?;
        let due = due_of(&job.phase, ctx.stop_wait_s);
        let put = put_op(&job, None, ctx.now, Due::Set(due), self.next_rev(&job.id))?;
        let rows = effect_ops(&fx, ctx.now)?;
        let id = job.id.clone();
        self.stage(row_op({
            let id = id.clone();
            move |tx| {
                for t in JOB_TABLES {
                    tx.execute(&format!("delete from {t} where job = ?1"), [&id])
                        .map_err(db)?;
                }
                if let Some(body) = &frozen_body {
                    tx.execute(
                        "insert into job_input(job, body) values (?1, ?2)",
                        (&id, body),
                    )
                    .map_err(db)?;
                }
                // a unit-keyed stage's file listing is kept beside the job, never in its row (which every look reads)
                if let Some(body) = &units_body {
                    tx.execute(
                        "insert into job_units(job, body) values (?1, ?2)",
                        (&id, body),
                    )
                    .map_err(db)?;
                }
                Ok(())
            }
        }));
        self.stage(put);
        for op in rows {
            self.stage(op);
        }
        self.batch_version();
        self.batch.ids.push(id.clone());
        // memory: the old rows of the id go, the new ones come
        self.frozen.remove(&id);
        self.units.remove(&id);
        self.plans.remove(&id);
        if let Some(f) = inputs {
            self.frozen.insert(id.clone(), Arc::new(f.clone()));
        }
        if let Some(files) = job
            .place
            .pack
            .as_ref()
            .and_then(|p| p.units.as_ref())
            .and_then(|u| u.files.as_ref())
        {
            self.units.insert(id.clone(), files.clone());
        }
        self.keep(job, Due::Set(due));
        if let Some(request) = request {
            let outcome = Outcome {
                effects: fx.clone(),
                version: self.batch_version(),
                made: Some(super::publish::Made {
                    job: id,
                    what: request.what.clone(),
                }),
            };
            self.remember(super::publish::HUB, &request.req, &outcome, ctx.now);
        }
        self.done();
        Ok(fx)
    }

    /// Stages the outcome of the command `(ACTOR, REQ)` in this batch, and keeps it for a duplicate.
    fn remember(&mut self, actor: &str, req: &str, outcome: &Outcome, at: u64) {
        let (kept, actor, req) = (outcome.clone(), actor.to_string(), req.to_string());
        let key = (actor.clone(), req.clone());
        self.stage(row_op(move |tx| {
            super::publish::keep_outcome(
                tx,
                &Cmd {
                    actor: &actor,
                    req: &req,
                },
                &kept,
                at,
            )
        }));
        self.cmds.insert(
            key,
            Kept {
                outcome: Ok(outcome.clone()),
                batch: self.seq + 1,
                at,
            },
        );
    }

    /// Server JOB enters running here at once, as a [`Kind::Server`]: never placed, it takes no room and waits on no
    /// machine; each change after is [`Store::apply`]'s, as any job's (a stop, its end, a restart).
    pub fn serve(&mut self, mut job: Job, ctx: &Ctx) -> villa::Result<Vec<(String, Effect)>> {
        job.kind = super::phase::Kind::Server;
        job.spec.needs.clear();
        job.spec.artifacts = Default::default();
        let id = job.id.clone();
        let mut fx = self.enter(job, None, ctx)?;
        fx.extend(self.apply(
            &id,
            Event::Placed {
                site: super::phase::Site::Local,
                attempt: self.attempt(&id).unwrap_or(0) + 1,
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
        job.spec.artifacts = Default::default();
        let id = job.id.clone();
        let mut fx = self.enter(job, None, ctx)?;
        fx.extend(self.apply(
            &id,
            Event::Placed {
                site: super::phase::Site::Runner(runner.into()),
                attempt: self.attempt(&id).unwrap_or(0) + 1,
                room: None,
            },
            ctx,
        )?);
        Ok(fx)
    }

    /// JOB enters ended as END (the queue refused it at its entry: an artifact nothing says how to build): its end is
    /// kept as any other.
    pub fn submit_ended(&mut self, mut job: Job, end: End) -> villa::Result<Vec<(String, Effect)>> {
        if self.jobs.contains_key(&job.id) {
            return Err(villa::Error::invalid(format!(
                "job {} is in the queue already",
                job.id
            )));
        }
        let at = end.at;
        let fx = vec![(job.id.clone(), Effect::Ended(end.verdict.clone()))];
        job.attempt = self.attempt(&job.id).unwrap_or(0);
        job.submitted = at;
        job.phase = Phase::Ended(end);
        let put = put_op(&job, None, at, Due::Set(None), self.next_rev(&job.id))?;
        let rows = effect_ops(&fx, at)?;
        let id = job.id.clone();
        self.stage(row_op({
            let id = id.clone();
            move |tx| {
                tx.execute("delete from job_event where job = ?1", [&id])
                    .map_err(db)?;
                Ok(())
            }
        }));
        self.stage(put);
        for op in rows {
            self.stage(op);
        }
        self.batch_version();
        self.batch.ids.push(id);
        self.keep(job, Due::Set(None));
        self.done();
        Ok(fx)
    }

    /// Job ID's data besides its phase, changed by F (a bump, a move, why it was placed): refused when F changes its
    /// id, phase or attempt, which only [`Store::apply`] writes.
    pub fn edit(&mut self, id: &str, f: impl FnOnce(&mut Job)) -> villa::Result<Job> {
        let mut j = self.record(id).ok_or_else(|| self.missing(id))?;
        let (was_id, was_phase, was_attempt) = (j.id.clone(), j.phase.clone(), j.attempt);
        f(&mut j);
        if j.id != was_id || j.phase != was_phase || j.attempt != was_attempt {
            return Err(villa::Error::invalid(format!(
                "job {id}: an edit may not change its phase"
            )));
        }
        let put = put_op(&j, Some(&was_phase), 0, Due::Keep, self.next_rev(id))?;
        self.stage(put);
        self.batch_version();
        self.batch.ids.push(j.id.clone());
        self.keep(j.clone(), Due::Keep);
        self.done();
        Ok(j)
    }

    /// Keeps job JOB's attempts as the attempt protocol has them now (written through, [`super::super::attempts`]).
    pub fn put_attempts(&mut self, job: &str, rows: &[(u32, Attempt)]) -> villa::Result<()> {
        let mut bodies = Vec::with_capacity(rows.len());
        for (n, a) in rows {
            bodies.push((*n, encode(a)?));
        }
        let job = job.to_string();
        self.stage(row_op(move |tx| {
            for (n, body) in &bodies {
                tx.execute(
                    "insert or replace into attempt(job, n, body) values (?1, ?2, ?3)",
                    (&job, *n, body),
                )
                .map_err(db)?;
            }
            Ok(())
        }));
        self.done();
        Ok(())
    }

    /// Drops job JOB's attempts (the protocol forgot them).
    pub fn drop_attempts(&mut self, job: &str) -> villa::Result<()> {
        let job = job.to_string();
        self.stage(row_op(move |tx| {
            tx.execute("delete from attempt where job = ?1", [&job])
                .map_err(db)?;
            Ok(())
        }));
        self.done();
        Ok(())
    }

    /// EV happens to job ID: its transition, and what an end causes to the jobs held for it, in one batch. An
    /// event its phase can't take is refused and nothing is written.
    pub fn apply(
        &mut self,
        id: &str,
        ev: Event,
        ctx: &Ctx,
    ) -> villa::Result<Vec<(String, Effect)>> {
        Ok(self.apply_cmd(id, ev, ctx, None, None, None)?.effects)
    }

    /// [`Store::apply`] as a command (`cmd`: a duplicate returns its first outcome; `expect`: the job's rev the asker
    /// read, a job that moved is a conflict). EVIDENCE: the units the job ran, whose passes are written in the
    /// transaction that ends it.
    pub(super) fn apply_cmd(
        &mut self,
        id: &str,
        ev: Event,
        ctx: &Ctx,
        cmd: Option<&Cmd>,
        expect: Option<u64>,
        evidence: Option<&super::passes::Evidence>,
    ) -> villa::Result<Outcome> {
        if let Some(c) = cmd
            && let Some(first) = self.cmds.get(&(c.actor.to_string(), c.req.to_string()))
        {
            // the answer of a duplicate waits for the batch of the original
            self.touched += 1;
            return first.outcome.clone().map_err(|why| {
                villa::Error::refused(format!(
                    "the request {} of {} was made before, and its answer cannot be read ({why}): it is not made again",
                    c.req, c.actor
                ))
            });
        }
        let job = self.record(id).ok_or_else(|| self.missing(id))?;
        if let Some(seen) = expect
            && self.rev(id) != Some(seen)
        {
            return Err(villa::Error::conflict(format!(
                "job {id} changed since you read it"
            )));
        }
        let mut out = vec![];
        let mut written: Vec<(Job, Option<i64>)> = vec![];
        let mut staged: BTreeMap<String, Job> = BTreeMap::new();
        let mut ops: Vec<RowOp> = vec![];
        let mut revs: BTreeMap<String, u64> = BTreeMap::new();
        let mut todo = VecDeque::from([(job, ev)]);
        while let Some((mut j, ev)) = todo.pop_front() {
            let (phase, fx) = transition::transition(&j, &ev, ctx)?;
            // the process facts are the job's data beside its phase, written by this one transition
            let process = matches!(
                ev,
                Event::Launched(_) | Event::Exited(_) | Event::Lent { .. } | Event::DiskFull(_)
            );
            if phase == j.phase && fx.is_empty() && !process {
                continue;
            }
            match &ev {
                Event::Launched(p) => j.proc = Some(p.clone()),
                Event::Exited(code) => j.exit = *code,
                // one fact of each attempt: a word of the same attempt again replaces it
                Event::Lent { attempt, fact } => {
                    j.lends.retain(|(n, _)| n != attempt);
                    j.lends.push((*attempt, fact.clone()));
                }
                // the most that a run of it had written is its need: a later run that stopped sooner lowers it never
                Event::DiskFull(f) => {
                    let most = j.disk_full.map_or(0, |old| old.wrote_mib);
                    j.disk_full = Some(forseti::disk::hold::Full {
                        wrote_mib: f.wrote_mib.max(most),
                        ..*f
                    });
                }
                // the attempt's grant stays with the job, in the transaction that decides its next one
                Event::Oom(run) if j.phase.ended().is_none() => j.oom_grants.push(run.grant),
                // each eviction of its attempts is counted in the transaction that sends it back, or ends it
                Event::Evicted(_) if j.phase.ended().is_none() => j.evictions += 1,
                // the attempt the runner's controller froze: a fail of it runs once more
                Event::Froze {
                    why:
                        super::phase::FrozenWhy::Control { .. }
                        | super::phase::FrozenWhy::Priority { .. },
                    ..
                } => j.frozen_attempt = Some(j.attempt),
                // a fail after a freeze that goes back to the queue is counted in the same transaction: once per job
                Event::Verdict { attempt, .. }
                    if phase.queued() && transition::freeze_rerun(&j, attempt) =>
                {
                    j.freeze_reruns += 1
                }
                // a stalled attempt of an artifact's build that goes back to the queue is counted in the same
                // transaction: a build runs once more for a stall, never again
                Event::Verdict { attempt, .. }
                    if phase.queued() && transition::stall_retry(&j, attempt, ctx.stall_max) =>
                {
                    j.stalls += 1
                }
                // an attempt that could not start and goes back to the queue is counted in the same transaction
                Event::Verdict { attempt, .. }
                    if phase.queued()
                        && transition::infra_retry(&j, attempt, ctx.infra_setup_max) =>
                {
                    j.infra_requeues += 1
                }
                // its build passed: the result that it starts from is on that runner
                Event::NeedEnded {
                    job,
                    ran_on: Some(on),
                    ..
                } if j.starts_from(job) => {
                    if let Some(s) = &mut j.place.start_on {
                        s.on = Some(on.clone());
                    }
                }
                // the name that it starts from is that of the new build, in the transaction that makes it wait for it
                Event::BuildAgain { lost, again, why } if j.starts_from(lost) => {
                    j.build_again(lost, again, *why)
                }
                // it runs one time more as a build, so its runner lets its tool compile
                Event::Verdict { attempt, .. }
                    if phase.queued() && transition::as_build(&j, attempt) =>
                {
                    if let Some(f) = &mut j.spec.derived.start_from {
                        f.may_build = true;
                    }
                }
                _ => {}
            }
            let ended = phase.ended().cloned().filter(|_| j.phase.ended().is_none());
            if let Some(n) = attempt_of(&phase) {
                j.attempt = n;
            }
            // an offer its runner refused with a wait was no start: the next placing takes the same number again
            if matches!(
                ev,
                Event::Requeued(super::Requeue::Waited | super::Requeue::WaitedFor(_))
            ) && let Some(n) = attempt_of(&j.phase)
            {
                j.attempt = j.attempt.min(n.saturating_sub(1));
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
            let rev = {
                let r = revs
                    .entry(j.id.clone())
                    .or_insert_with(|| self.count(&j.id).unwrap_or(0));
                *r += 1;
                *r
            };
            ops.push(put_op(&j, Some(&was), ctx.now, Due::Set(due), rev)?);
            // a job past its end needs its frozen inputs and its tree's file listing no more (megabytes of manifests, and
            // 0.6 MB of listing for each job of a unit-keyed stage): they go in the transaction that ends it, and a job
            // entering again writes them anew. Its unit list and keys (`job_listing`) stay: `jobs green` reads them
            if j.phase.ended().is_some() && was.ended().is_none() {
                let jid = j.id.clone();
                ops.push(row_op(move |tx| {
                    tx.execute("delete from job_input where job = ?1", [&jid])
                        .map_err(db)?;
                    tx.execute("delete from job_units where job = ?1", [&jid])
                        .map_err(db)?;
                    Ok(())
                }));
            }
            // the units it ran, passed at their keys: the job's pass index, written with its end
            if let (Some(evidence), Some(stage), Some(end)) = (evidence, &j.stage, j.phase.ended())
                && j.id == id
                && matches!(end.verdict, forseti::Verdict::Pass | forseti::Verdict::Red)
            {
                let (digest, jid, at, ev) =
                    (stage.digest.clone(), j.id.clone(), end.at, evidence.clone());
                ops.push(row_op(move |tx| {
                    super::passes::record(tx, &digest, &jid, at, &ev)
                }));
            }
            // a placing is followed by its launch or its offer: at most once
            if let Event::Placed { site, attempt, .. } = &ev {
                let (jid, attempt, site, at) = (j.id.clone(), *attempt, site.clone(), ctx.now);
                ops.push(row_op(move |tx| {
                    super::publish::start_row(tx, &jid, attempt, &site, at)
                }));
            }
            let fx: Vec<(String, Effect)> = fx.into_iter().map(|e| (j.id.clone(), e)).collect();
            ops.extend(effect_ops(&fx, ctx.now)?);
            out.extend(fx);
            let ended_job = j.id.clone();
            staged.insert(j.id.clone(), j.clone());
            if let Some(End { verdict, .. }) = ended {
                let no_tree = j.no_tree();
                let ran_on = j.phase.ended().and_then(End::runner).map(String::from);
                for c in self.waiting_for(&ended_job, &staged) {
                    let ev = Event::NeedEnded {
                        job: ended_job.clone(),
                        verdict: verdict.clone(),
                        no_tree: no_tree.clone(),
                        ran_on: ran_on.clone(),
                    };
                    todo.push_back((c, ev));
                }
            }
            written.push((j, due));
        }
        // the checks whose last stage ended here end in the same transaction
        let ended: Vec<String> = written
            .iter()
            .filter(|(j, _)| j.phase.ended().is_some())
            .map(|(j, _)| j.id.clone())
            .collect();
        let ids: Vec<String> = written.iter().map(|(j, _)| j.id.clone()).collect();
        // nothing was refused: from here the state changes
        let version = if ids.is_empty() {
            self.batch.version.unwrap_or(self.version)
        } else {
            self.batch_version()
        };
        let outcome = Outcome {
            effects: out,
            version,
            made: None,
        };
        for op in ops {
            self.stage(op);
        }
        if !ended.is_empty() {
            let shared = self.shared.clone();
            self.stage(row_op(move |tx| {
                super::check::end_checks(tx, &ended, &shared)
            }));
        }
        for (j, due) in written {
            self.batch.ids.push(j.id.clone());
            self.keep(j, Due::Set(due));
        }
        if let Some(c) = cmd {
            self.remember(c.actor, c.req, &outcome, ctx.now);
        }
        self.done();
        Ok(outcome)
    }

    /// The hub started again: every live job's [`Event::HubRestarted`] (each in its own step), FOUND saying what the
    /// kernel has of each job's process ([`super::adopt::of_job`] in the hub). A second call changes nothing.
    pub fn restart(
        &mut self,
        found: &dyn Fn(&Job) -> super::phase::Found,
        ctx: &Ctx,
    ) -> villa::Result<Vec<(String, Effect)>> {
        let mut out = vec![];
        for j in self.live_all() {
            let ev = Event::HubRestarted { found: found(&j) };
            out.extend(self.apply(&j.id, ev, ctx)?);
        }
        Ok(out)
    }

    /// Drops the jobs that ended before CUTOFF, with their history (`jobs.ended-days`), and the commands kept in memory
    /// for duplicates from before it (the `req` rows go by [`Store::retain`]). The rows of a job set aside stay
    /// ([`Store::unread`]), however old it is.
    pub fn prune(&mut self, cutoff: u64) -> villa::Result<usize> {
        let gone: Vec<String> = saman::lock(&self.ended)
            .iter()
            .filter(|(_, (_, g))| g.phase.ended().is_some_and(|end| end.at < cutoff))
            .map(|(id, _)| id.clone())
            .collect();
        let acked = self.acked();
        self.cmds.retain(|_, k| k.at >= cutoff || k.batch > acked);
        let aside: BTreeSet<String> = self.unread.keys().cloned().collect();
        let kept = encode(&aside)?;
        self.stage(row_op(move |tx| {
            const OLD: &str = "phase = 'ended' and ended_at < ?1 and id not in (select value from json_each(?2))";
            for t in JOB_TABLES {
                tx.execute(
                    &format!("delete from {t} where job in (select id from job where {OLD})"),
                    (cutoff as i64, &kept),
                )
                .map_err(db)?;
            }
            tx.execute(
                &format!("delete from job where {OLD}"),
                (cutoff as i64, &kept),
            )
            .map_err(db)?;
            // a job set aside was said at the open, with its reason
            if let super::blobs::Swept::Kept { unread } = super::blobs::sweep(tx).map_err(db)?
                && !aside.contains(&unread)
            {
                tracing::warn!(
                    "runners: the row of job {unread} does not parse: no artifact list is removed from the job store"
                );
            }
            Ok(())
        }));
        // the ended jobs are the readers' too, with no snapshot: they leave in this call, as the rows go with the batch
        let mut ended = saman::lock(&self.ended);
        for id in &gone {
            ended.remove(id);
        }
        drop(ended);
        self.shelf.sweep();
        self.done();
        Ok(gone.len())
    }

    /// `jobs records forget`: every pass row and recorded manifest of each stage named NAME goes, in one transaction on
    /// the writer's thread. The stage identities (their digests) come from the jobs this store keeps: a pass row always
    /// has its job here (a prune drops both), so the jobs name every digest that has rows. PROJECT limits it to one
    /// project's jobs. One row for each project that has such a job, with what went; empty: no job of that name. It
    /// waits at most BOUND for the writer's ack ([`Store::flush`]).
    pub fn forget(
        &mut self,
        b: &saman::Blocking,
        name: &str,
        project: Option<&str>,
        bound: std::time::Duration,
    ) -> villa::Result<Vec<Forgotten>> {
        let mut found: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        // the facts of each job, so that no record of an ended job is unpacked
        let mut take = |of: &str, job: &str, stage: Option<&StageRef>| {
            if let Some(st) = stage
                && job == name
                && project.is_none_or(|p| of == p)
            {
                found
                    .entry(of.to_string())
                    .or_default()
                    .insert(st.digest.clone());
            }
        };
        for e in self.jobs.values() {
            let j = &e.job;
            take(j.spec.project.as_str(), &j.spec.name, j.stage.as_ref());
        }
        for (_, g) in saman::lock(&self.ended).values() {
            take(g.project.as_str(), &g.name, g.stage.as_ref());
        }
        if found.is_empty() {
            return Ok(vec![]);
        }
        let (tx, rx) = std::sync::mpsc::channel();
        self.stage(row_op(move |c| {
            for (project, digests) in found {
                let (mut passes, mut manifests) = (0, 0);
                for d in &digests {
                    passes += c
                        .execute("delete from job_unit_pass where stage = ?1", [d])
                        .map_err(db)?;
                    manifests += c
                        .execute("delete from job_unit_manifest where stage = ?1", [d])
                        .map_err(db)?;
                }
                saman::delivered(
                    tx.send(Forgotten {
                        project,
                        passes: passes as u32,
                        manifests: manifests as u32,
                    }),
                    "the rows a forget removed",
                );
            }
            Ok(())
        }));
        self.done();
        self.flush(b, bound);
        Ok(rx.try_iter().collect())
    }

    /// Runner NAME's fitness is F now (none: the runner is gone, and its row with it), in the open batch: the turn that
    /// stepped it commits it before any effect of that turn goes out. Its one caller is the queue's
    /// `Core::fitness_event`, after [`super::super::fitness::step`].
    pub fn set_fitness(&mut self, name: &str, f: Option<&Fitness>) -> villa::Result<()> {
        let name = name.to_string();
        match f {
            Some(f) => {
                let body = encode(f)?;
                let n = name.clone();
                self.stage(row_op(move |tx| {
                    tx.execute(
                        "insert into runner_health(name, fitness) values (?1, ?2) \
                         on conflict(name) do update set fitness = excluded.fitness",
                        (&n, &body),
                    )
                    .map_err(db)?;
                    Ok(())
                }));
                self.fitness.insert(name, f.clone());
            }
            None => {
                let n = name.clone();
                self.stage(row_op(move |tx| {
                    tx.execute("delete from runner_health where name = ?1", [&n])
                        .map_err(db)?;
                    Ok(())
                }));
                self.fitness.remove(&name);
            }
        }
        self.done();
        Ok(())
    }

    /// Keeps what job JOB listed and planned to record, in memory and beside its row.
    pub(super) fn keep_plan(&mut self, job: &str, plan: &Listed, op: RowOp) {
        self.plans.insert(job.to_string(), plan.clone());
        self.stage(op);
        self.done();
    }

    /// A row operation of a table whose state the caller keeps (the artifact tables, the checks, the settled effects).
    pub(in crate::runners) fn stage_op(&mut self, op: RowOp) {
        self.stage(op);
        self.done();
    }

    /// What the writer shares with the owner (the ack, the failure, the checks that ended).
    pub(super) fn writer_shared(&self) -> &Arc<Shared> {
        &self.shared
    }

    /// Every commit from now on is published on BUS by the writer.
    pub(super) fn bus_to(&mut self, bus: straumr::Bus) {
        self.sink.bus(bus);
    }

    /// A check is under way: its id is known.
    pub(super) fn note_check(&mut self, id: &str) {
        self.checks.insert(id.to_string());
    }

    /// Check ID's end was told: it is not given again.
    pub(super) fn forget_untold(&mut self, id: &str) {
        self.untold.retain(|e| e.check != id);
    }

    /// The phase history of each of IDS (oldest first), read by the writer after the open batch's commit.
    pub fn histories_later(&mut self, ids: Vec<String>) -> Later<BTreeMap<String, Vec<JobEvent>>> {
        self.later(move |c| {
            ids.into_iter()
                .map(|id| {
                    let h = super::load::events_in(c, &id).unwrap_or_default();
                    (id, h)
                })
                .collect()
        })
    }
}

/// The hooks and readers the tests of the store itself use.
#[cfg(any(test, feature = "test-support"))]
impl Store {
    /// The store on a new or existing `jobs.db` at PATH that commits each call at once, on this thread (the tests of the
    /// store itself).
    pub fn open(b: &saman::Blocking, path: &Path) -> villa::Result<Store> {
        let Opened { c, found } = open_connection(b, path)?;
        let (mem, epoch) = Self::start_from(&c)?;
        let shared = Arc::new(Shared::default());
        let sink = Sink::Inline {
            c,
            changes: Default::default(),
            shared,
            acked: 0,
            failed: None,
        };
        Ok(Store::from_parts(sink, mem, epoch, found, true))
    }

    /// F run on the store thread over the owner connection after every batch sent so far, and its answer.
    pub fn read_sync<R: Send + 'static>(
        &self,
        f: impl FnOnce(&urdr::Connection) -> R + Send + 'static,
    ) -> R {
        let (tx, rx) = std::sync::mpsc::channel();
        if let Err(e) = self.sink.post(
            self.seq,
            Box::new(move |c| {
                saman::delivered(tx.send(f(c)), "a read of the job store");
            }),
        ) {
            panic!("the job store took no read: {e}");
        }
        // a test's reader runs on a plain thread (a test body or an owner thread), which makes its own token
        match saman::entry(|b| saman::recv_timeout(b, &rx, std::time::Duration::from_secs(30))) {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => panic!("the job store's writer did not answer: {e}"),
            Err(e) => panic!("a store read needs a thread that no runtime owns: {e}"),
        }
    }

    /// How many `kv` tables the file holds (the tests read it: `jobs.db` has none, the runners' state is not in `kv`).
    #[cfg(test)]
    pub(super) fn kv_count(&self) -> i64 {
        self.read_sync(|c| {
            c.query_row(
                "select count(*) from sqlite_master where type = 'table' and name = 'kv'",
                [],
                |r| r.get(0),
            )
            .unwrap_or(-1)
        })
    }

    /// How many unit passes the store holds (the tests read it).
    pub fn pass_count(&self) -> i64 {
        self.read_sync(|c| {
            c.query_row("select count(*) from job_unit_pass", [], |r| r.get(0))
                .unwrap_or(-1)
        })
    }

    /// Job ID's phase history, oldest first.
    pub fn events(&self, id: &str) -> Vec<JobEvent> {
        let id = id.to_string();
        self.read_sync(move |c| super::load::events_in(c, &id).unwrap_or_default())
    }
}

/// The outbox rows of the effects FX at AT.
pub(super) fn effect_ops(fx: &[(String, Effect)], at: u64) -> villa::Result<Vec<RowOp>> {
    let mut ops = Vec::with_capacity(fx.len());
    for (job, e) in fx {
        let (job, e) = (job.clone(), e.clone());
        ops.push(row_op(move |tx| {
            super::publish::effect_row(tx, &job, &e, at)
        }));
    }
    Ok(ops)
}

/// The attempt PHASE is about, if any.
pub(super) fn attempt_of(p: &Phase) -> Option<u32> {
    match p {
        Phase::Starting { attempt, .. }
        | Phase::Offered { attempt, .. }
        | Phase::Running { attempt, .. }
        | Phase::Detached { attempt, .. }
        | Phase::Stopping { attempt, .. } => Some(*attempt),
        _ => None,
    }
}
