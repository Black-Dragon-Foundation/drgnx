//! The graph's writer (Task 1; storage §7; store batch 6, step 6b): work.db's writes run on its `urdr::Store` thread,
//! the one commit loop of every store (`urdr::serve`). The store opens the file with the owner's opening rule
//! (norn's schema), runs the writes in groups (the first write and every write queued behind it, up to
//! [`WriterOpts::max_batch`]; never a wait on a clock) in one `BEGIN IMMEDIATE … COMMIT`, each in its own savepoint
//! (`OnFail::Isolate`), answers after `COMMIT`, and checkpoints on its sync thread as a member of the hub's disks. What is
//! the graph's stays here: [`Tx`] (its savepoint, the guard, `TxMeta`, the idempotent `tx.req`), `tx.at` that never goes
//! back, the start's `VACUUM`, and the publish of each committed write on the bus ([`super::publish`]). The connection is
//! WAL, `busy_timeout` 5 s, `secure_delete=ON`, `synchronous=NORMAL` (a commit makes no flush, only a checkpoint does;
//! work.db's class is `Source` and its schema names no `Commit::Durable`).

use std::collections::BTreeMap;
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use rusqlite::{Connection, OptionalExtension, params};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::guard::Guard;
use super::tx::{Tx, TxMeta};
use crate::serve::Turn;
use crate::writes::{Done, OnFail, Publish, Seq, Writes};
pub use crate::writes::{OpenOutcome, OpenRule};

/// The group limit of work.db's store: the `store.work-db-group-limit` setting's default.
pub const GROUP: usize = 256;

/// How the writer runs.
#[derive(Clone)]
pub struct WriterOpts {
    /// At most this many requests in one group ([`GROUP`]; the hub reads `store.work-db-group-limit`).
    pub max_batch: usize,
    /// The caller's class rules, handed to every [`Tx`] ([`super::guard`]; norn registers drgnx's).
    pub guard: Arc<Guard>,
    /// The hub's change bus: the writer is the owner of the store `records` on it, registers it when the file is open and
    /// publishes each committed write as one change ([`super::publish`]). None: nothing is published.
    pub bus: Option<straumr::Bus>,
    /// The hub's disks: work.db's store joins them, so its disk's pressure is one state with the hub's other stores
    /// (none: a private one).
    pub disks: Option<crate::disk::Disks>,
    /// What a stall of the store means for the hub (`Health::Service` in the hub: a group that stands still stops the
    /// hub's work).
    pub health: saman::beat::Health,
    /// The data folder, which holds the file's backups and exports. None: the folder of the file.
    pub data: Option<PathBuf>,
    /// The file must be there ([`crate::StoreSpec::must_exist`]). The caller's RULE must refuse a missing file too.
    pub must_exist: bool,
}

impl Default for WriterOpts {
    fn default() -> Self {
        WriterOpts {
            max_batch: GROUP,
            guard: Arc::new(Guard::default()),
            bus: None,
            disks: None,
            health: saman::beat::Health::Shown,
            data: None,
            must_exist: false,
        }
    }
}

/// The rows the request being run has touched, as the connection's update hook reports them (`table`, `rowid`).
#[derive(Default)]
pub(super) struct Touched {
    pub(super) rows: Vec<(String, i64)>,
}

/// Why a write was not done.
#[derive(Clone, Debug, PartialEq)]
pub enum WriteError {
    /// The closure's own refusal, with its text (a rule, a guard).
    Refused(String),
    /// What the write names does not exist, or the caller cannot see it, with its text.
    Missing(String),
    /// An optimistic-concurrency conflict, as the caller shapes it.
    Conflict(serde_json::Value),
    /// The batch's `COMMIT` failed: nothing of it was written; a retry may succeed.
    Retryable(String),
    /// The store is not open (the rule's text), or its opening failed for good (the reason).
    NotReady(String),
    /// The writer thread is gone.
    Closed,
    Sql(String),
}

impl fmt::Display for WriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WriteError::Refused(text) | WriteError::Missing(text) | WriteError::NotReady(text) => {
                f.write_str(text)
            }
            WriteError::Conflict(v) => write!(f, "conflict: {v}"),
            WriteError::Retryable(text) => write!(f, "the write was not committed ({text}); retry"),
            WriteError::Closed => f.write_str("the store is closed"),
            WriteError::Sql(text) => write!(f, "sql: {text}"),
        }
    }
}

impl std::error::Error for WriteError {}

/// Why a post was not queued ([`WriterHandle::post`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PostError {
    /// The writer's queue is full: the post is dropped and counted ([`WriterHandle::dropped_posts`]).
    Full,
    /// The writer thread is gone.
    Closed,
}

impl fmt::Display for PostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            PostError::Full => "the writer's queue is full",
            PostError::Closed => "the store is closed",
        })
    }
}

impl std::error::Error for PostError {}

impl From<rusqlite::Error> for WriteError {
    fn from(e: rusqlite::Error) -> Self {
        WriteError::Sql(e.to_string())
    }
}

/// What the store's refusal of a write means for the graph's caller.
fn store_error(e: crate::Error) -> WriteError {
    match e {
        // the group's `COMMIT` failed, or another file stood at the path: nothing of it was written
        crate::Error::Group { text, .. } => WriteError::Retryable(text),
        crate::Error::Replaced => WriteError::Retryable(e.to_string()),
        // the opening rule's text: "not ready" now, or failed for good (the store ended)
        crate::Error::NotReady(text) | crate::Error::Ended(text) => WriteError::NotReady(text),
        crate::Error::Closed => WriteError::Closed,
        other => WriteError::Sql(other.to_string()),
    }
}

/// A committed write's answer: its tx, the closure's value, and whether it was replayed from a stored answer.
#[derive(Clone, Debug, PartialEq)]
pub struct Written<R> {
    pub tx: i64,
    pub value: R,
    pub replayed: bool,
}

/// What kept a `TRUNCATE` checkpoint from completing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Blocker {
    Readers,
    Writer,
}

/// What a [`WriterHandle::checkpoint`] did. A deleted cell is zeroed when it is deleted (`secure_delete=ON`), so a
/// truncated WAL leaves no deleted text in the file or beside it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrubReport {
    pub wal_truncated: bool,
    pub blocked_by: Option<Blocker>,
}

/// The writer's counts as `status.store` shows them. Whether the file is open, and why not, is the store's state
/// ([`WriterHandle::state`]), never a copy here.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WriterStatus {
    /// The schema of the file the opening rule last opened; `0` while nothing is open.
    pub schema: u32,
    /// The groups committed: a group in which no write changed anything is none.
    pub batches: u64,
    pub writes: u64,
    /// The committed writes that put an entity's text (its FTS row: a new entity, a changed title or body, a restored
    /// version, an import): the only writes that can give the entity embedder work (Urdr Task 12b's quiet minute).
    pub texts: u64,
    pub replays: u64,
    /// How long the last batch's `COMMIT` took, in milliseconds.
    pub last_commit_ms: Option<f64>,
    /// What the start's give-back of free space did (none: it had nothing to give back, or it failed).
    pub gave_back: Option<GaveBack>,
}

/// The start's give-back of free space (`VACUUM`, a step of the open): the free bytes the file held, and how long the step
/// took, in milliseconds. `hub_status` shows it, so that a slow start says why.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct GaveBack {
    pub bytes: u64,
    pub ms: f64,
}

/// Owns work.db's store; [`Writer::shutdown`] ends its thread and waits (a drop without it only reports and asks the
/// thread to end), and pending requests answer [`WriteError::Closed`].
pub struct Writer {
    store: crate::Store,
}

/// A cheap, cloneable way to send writes to work.db's store.
#[derive(Clone)]
pub struct WriterHandle {
    path: Arc<PathBuf>,
    data: Arc<PathBuf>,
    store: crate::Handle,
    shared: Arc<Shared>,
    guard: Arc<Guard>,
    clock: Option<Clock>,
    /// A write without a `req` that changed no row is no version (only with a bus: what it would publish is nothing).
    detect_noop: bool,
}

/// A clock answering unix seconds.
pub type Clock = Arc<dyn Fn() -> f64 + Send + Sync>;

/// A hook the store thread runs.
pub type ThreadHook = Arc<dyn Fn() + Send + Sync>;

/// Test seams of the writer ([`Writer::spawn_with_hooks`]); the binary runs with none.
#[derive(Clone, Default)]
pub struct Hooks {
    /// Replaces the system clock for `tx.at`.
    pub clock: Option<Clock>,
    /// Runs on the store thread right before a group's `COMMIT`, with the group's request count.
    pub before_commit: Option<Arc<dyn Fn(usize) + Send + Sync>>,
    /// Runs on the store thread right after `COMMIT` returned, before any answer is sent.
    pub after_commit: Option<ThreadHook>,
    /// Runs on the store thread when the start's `VACUUM` is about to begin.
    pub before_maintain: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Replaces [`VACUUM_FREE_MIN`]: the free bytes from which a start gives the space back.
    pub vacuum_free_min: Option<u64>,
}

/// What one write did, kept by its write number until its group's publish hook reads it: the store thread is the one
/// writer and the one reader (a write's body, then the hook of the same group), so the entry lives from the body to the
/// `COMMIT` after it. A group that did not commit leaves its entries, and the next commit drops them.
#[derive(Clone, Copy, Debug)]
struct Note {
    tx: i64,
    ok: bool,
    replay: bool,
    noop: bool,
    text: bool,
}

/// What the store thread keeps for the graph between a write's body and its group's commit, and the status it shows.
struct Shared {
    status: Mutex<WriterStatus>,
    notes: Mutex<BTreeMap<Seq, Note>>,
    /// The last `tx.at` given out (or read from the file at open): `at` never goes back.
    last_at: Mutex<f64>,
    /// The start's `VACUUM` ran (or had nothing to do): never again on a serving store.
    started: AtomicBool,
    /// How often the opening rule ran: `data_version` starts anew with each connection.
    opened: AtomicU64,
    /// What the last look at the file's version saw ([`WriterHandle::moved`]).
    seen: Mutex<Option<Version>>,
    /// The writes that may have put a text, as an event ([`WriterHandle::texts_watch`]).
    texts: tokio::sync::watch::Sender<u64>,
}

/// The version of the file as this store sees it; two that differ have a commit (or another file) between them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Version {
    /// The opening rule's count: which connection OTHERS is of.
    opened: u64,
    /// SQLite's `data_version`: the commits of other connections.
    others: i64,
    /// The groups that this store committed ([`WriterStatus::batches`]).
    own: u64,
}

/// A start runs `VACUUM` when the file holds at least this many free bytes and they are a fifth of the file or more: the
/// space goes back before the writer serves, never while it serves. Deleted text is not in the free pages: it was zeroed
/// when it was deleted (`secure_delete=ON`).
pub const VACUUM_FREE_MIN: u64 = 256 << 20;
/// A stored answer above this many bytes is kept as [`TRUNCATED`] (call 3).
const ANSWER_MAX: usize = 64 * 1024;
/// What `tx.answer` holds for an answer over [`ANSWER_MAX`].
const TRUNCATED: &str = r#"{"truncated":true}"#;

impl Writer {
    /// Open work.db's store on PATH: its lease, the file, OPEN (and the start's `VACUUM`), its sync thread; then its
    /// thread serves. Blocking: the open runs on the caller (the hub's `open_store`, a test's own thread).
    pub fn spawn(
        b: &saman::Blocking,
        path: impl Into<PathBuf>,
        opts: WriterOpts,
        open: OpenRule,
    ) -> crate::Result<(Writer, WriterHandle)> {
        spawn(b, path.into(), opts, open, Hooks::default())
    }

    /// [`Writer::spawn`] with test seams.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn spawn_with_hooks(
        b: &saman::Blocking,
        path: impl Into<PathBuf>,
        opts: WriterOpts,
        open: OpenRule,
        hooks: Hooks,
    ) -> crate::Result<(Writer, WriterHandle)> {
        spawn(b, path.into(), opts, open, hooks)
    }

    /// A handle that asks the thread to stop, and says when it has, with no runtime ([`crate::Stopper`]): the hub's
    /// forced end. The writes already queued are written first.
    pub fn stopper(&self) -> crate::Stopper {
        self.store.stopper()
    }

    /// The thread's heartbeat: `Busy` with label `request` while a group runs, `Slow` with `commit` during its `COMMIT`,
    /// `Idle` between groups, `Dead` when the thread panics. The hub's control thread reads it (`saman::beat`).
    pub fn beat(&self) -> Arc<saman::beat::Beat> {
        self.store.beat()
    }

    /// Stop the thread and wait for it, which closes every connection of the file and frees its lease. Blocking: not for
    /// an async worker.
    pub fn shutdown(self) {
        self.store.shutdown();
    }
}

fn spawn(
    b: &saman::Blocking,
    path: PathBuf,
    opts: WriterOpts,
    rule: OpenRule,
    hooks: Hooks,
) -> crate::Result<(Writer, WriterHandle)> {
    let shared = Arc::new(Shared {
        status: Mutex::new(WriterStatus {
            schema: 0,
            batches: 0,
            writes: 0,
            texts: 0,
            replays: 0,
            last_commit_ms: None,
            gave_back: None,
        }),
        notes: Mutex::new(BTreeMap::new()),
        last_at: Mutex::new(0.0),
        started: AtomicBool::new(false),
        opened: AtomicU64::new(0),
        seen: Mutex::new(None),
        texts: tokio::sync::watch::channel(0).0,
    });
    let writes = Writes {
        on_fail: OnFail::Isolate,
        group: opts.max_batch.max(1),
        publish: Some(publisher(
            opts.bus.clone(),
            shared.clone(),
            hooks.after_commit.clone(),
        )),
        open: Some(graph_rule(rule, opts.bus.clone(), &hooks, shared.clone())),
        ..Writes::default()
    };
    #[cfg(any(test, feature = "test-hooks"))]
    let writes = Writes {
        before_commit: hooks.before_commit.clone(),
        ..writes
    };
    let spec = crate::StoreSpec {
        path: path.clone(),
        mode: crate::Mode::ReadWrite { file_mode: 0o600 },
        must_exist: opts.must_exist,
        schema: None,
    };
    let (store, handle) = crate::Store::spawn_in(
        b,
        spec,
        crate::thread::Opts {
            disks: opts.disks.as_ref(),
            health: opts.health,
            // the graph reads through the hub's read lane (`urdr::Reopen`): the store's own lane is one thread
            readers: Some(1),
            writes,
            ..crate::thread::Opts::standard()
        },
    )?;
    let data = opts.data.unwrap_or_else(|| {
        path.parent()
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
    });
    let handle = WriterHandle {
        path: Arc::new(path),
        data: Arc::new(data),
        store: handle,
        shared,
        guard: opts.guard,
        clock: hooks.clock,
        detect_noop: opts.bus.is_some(),
    };
    Ok((Writer { store }, handle))
}

/// The graph's own opening: the connection's `synchronous` and `secure_delete`, the caller's RULE, then, when the file is
/// ready, the floor of `tx.at`, the owner's place on the bus and (at the start only) the give-back of free space. Its
/// answer goes into the status.
fn graph_rule(
    rule: OpenRule,
    bus: Option<straumr::Bus>,
    hooks: &Hooks,
    shared: Arc<Shared>,
) -> OpenRule {
    let (before_maintain, free_min) = (
        hooks.before_maintain.clone(),
        hooks.vacuum_free_min.unwrap_or(VACUUM_FREE_MIN),
    );
    Arc::new(
        move |b: &saman::Blocking, conn: &mut Connection, path: &Path| {
            shared.opened.fetch_add(1, Ordering::SeqCst);
            let set = conn
                .pragma_update(None, "synchronous", "NORMAL")
                .and_then(|()| conn.pragma_update(None, "secure_delete", "ON"));
            let out = match set {
                Err(e) => OpenOutcome::NotReady(format!("{}: cannot open: {e}", path.display())),
                Ok(()) => {
                    catch_unwind(AssertUnwindSafe(|| rule(b, conn, path))).unwrap_or_else(|p| {
                        OpenOutcome::Failed(format!(
                            "the opening rule panicked: {}",
                            panic_text(&*p)
                        ))
                    })
                }
            };
            if let OpenOutcome::Ready { .. } = out {
                // `at` is read once per open: the file's last time is the floor
                if let Ok(Some(max)) =
                    conn.query_row("select max(at) from tx", [], |r| r.get::<_, Option<f64>>(0))
                {
                    let mut at = saman::lock(&shared.last_at);
                    *at = at.max(max);
                }
                if let Some(bus) = &bus
                    && let Some(instance) = super::publish::instance(conn)
                {
                    bus.register(
                        straumr::StoreId::from(super::publish::STORE),
                        &instance,
                        super::publish::head(conn),
                    );
                }
                if !shared.started.swap(true, Ordering::SeqCst) {
                    give_back_space(conn, free_min, before_maintain.as_ref(), &shared);
                }
            }
            let schema = match out {
                OpenOutcome::Ready { schema } => schema,
                _ => 0,
            };
            // the answer itself goes to the store's state (its one writer, `Track::transition`)
            saman::lock(&shared.status).schema = schema;
            out
        },
    )
}

/// The publish hook of work.db's store: after each group's `COMMIT`, each write that wrote is one change on the bus (the
/// rows its savepoint kept, named by [`super::publish::named`]), before any answer leaves; and the status counts the group.
/// A group that was rolled back because it changed nothing (no TOOK) is no batch: only its replays are counted.
fn publisher(bus: Option<straumr::Bus>, shared: Arc<Shared>, after: Option<ThreadHook>) -> Publish {
    Arc::new(
        move |conn: &Connection, done: &[Done], took: Option<std::time::Duration>| {
            if let (Some(h), Some(_)) = (&after, took) {
                h();
            }
            let (mut writes, mut texts, mut replays) = (0u64, 0u64, 0u64);
            let mut notes = saman::lock(&shared.notes);
            for d in done {
                let Some(n) = notes.remove(&d.seq) else {
                    continue;
                };
                if !n.ok {
                    continue;
                }
                if n.replay {
                    replays += 1;
                    continue;
                }
                if n.noop {
                    continue;
                }
                writes += 1;
                texts += u64::from(n.text);
                if let Some(bus) = &bus {
                    let touched = Touched {
                        rows: d
                            .rows
                            .iter()
                            .filter(|(table, _)| super::publish::named(table))
                            .cloned()
                            .collect(),
                    };
                    // a subscriber never waits: `publish` only appends to the ring
                    super::publish::transition(bus, conn, n.tx, &touched);
                }
            }
            // what a group that did not commit left: its writes were answered, and none of them wrote
            if let Some(last) = done.last() {
                notes.retain(|seq, _| *seq > last.seq);
            }
            drop(notes);
            let mut s = saman::lock(&shared.status);
            s.writes += writes;
            s.texts += texts;
            s.replays += replays;
            if let Some(took) = took {
                s.batches += 1;
                s.last_commit_ms = Some(took.as_secs_f64() * 1000.0);
            }
            drop(s);
            if texts > 0 {
                shared.texts.send_modify(|n| *n += texts);
            }
        },
    )
}

/// The space of a file with many free pages goes back to the disk: `VACUUM`, once, at the store's start before it serves
/// its first request ([`VACUUM_FREE_MIN`]); never on a serving store, where it would hold every queued write. A refusal
/// (another process's writer, a full disk) leaves the file as it was and is logged: the next start asks again. The
/// store's beat says `open` while it runs: a slow give-back is a slow open.
fn give_back_space(
    conn: &Connection,
    min: u64,
    before: Option<&Arc<dyn Fn() + Send + Sync>>,
    shared: &Shared,
) {
    let pages = |name: &str| -> i64 {
        conn.query_row(&format!("pragma {name}"), [], |r| r.get(0))
            .unwrap_or(0)
    };
    let (free, total, size) = (
        pages("freelist_count"),
        pages("page_count"),
        pages("page_size"),
    );
    let free_bytes = u64::try_from(free.saturating_mul(size)).unwrap_or(0);
    if free_bytes == 0 || free_bytes < min || free.saturating_mul(5) < total {
        return;
    }
    if let Some(h) = before {
        h();
    }
    let began = stund::real::instant();
    match conn.execute_batch("VACUUM") {
        Ok(()) => {
            let ms = began.elapsed().as_secs_f64() * 1000.0;
            tracing::info!(
                free_bytes,
                ms,
                "the store gave back its free space at its start"
            );
            saman::lock(&shared.status).gave_back = Some(GaveBack {
                bytes: free_bytes,
                ms,
            });
        }
        Err(e) => tracing::warn!("the start's VACUUM did not run: {e}"),
    }
}

impl WriterHandle {
    /// How many requests wait on the store's queue now (those of the group being committed are not counted).
    pub fn queued(&self) -> usize {
        self.store.queued()
    }

    /// The store body of a graph write: the write F with META in its own [`Tx`] (its savepoint inside the store's), what it
    /// did kept by its write number for the group's publish hook, and its answer. The graph's own refusal is the body's
    /// value, so the store keeps the group: the `Tx` savepoint has rolled the write back already.
    fn body<R, F>(&self, meta: TxMeta, f: F) -> crate::serve::Body<Result<Written<R>, WriteError>>
    where
        R: Serialize + DeserializeOwned + Send + 'static,
        F: for<'t, 'c> FnOnce(&'t mut Tx<'c>) -> Result<R, WriteError> + Send + 'static,
    {
        let (shared, guard, clock, detect_noop) = (
            self.shared.clone(),
            self.guard.clone(),
            self.clock.clone(),
            self.detect_noop,
        );
        Box::new(move |conn: &mut Connection, turn: &mut Turn| {
            let mut job = Req {
                f: Some(f),
                value: None,
            };
            let one = {
                let mut last_at = saman::lock(&shared.last_at);
                one(
                    conn,
                    &guard,
                    &mut last_at,
                    clock.as_ref(),
                    meta,
                    &mut job,
                    detect_noop,
                )
            };
            let note = Note {
                tx: one.out.as_ref().map_or(0, |(tx, _)| *tx),
                ok: one.out.is_ok(),
                replay: one.replay,
                noop: one.noop,
                text: one.text,
            };
            // a stored answer was only read; an empty write and a refused one have rolled their savepoint back. A keyed
            // write is none of these: its row, whose answer a repeat replays, is a change
            if note.replay || note.noop || !note.ok {
                turn.unchanged();
            }
            saman::lock(&shared.notes).insert(turn.seq, note);
            Ok(job.answer(one.out))
        })
    }

    /// Run F in its own savepoint of the next group, after the `tx` row from META. With `meta.req` set, a repeat of
    /// `(actor, req)` answers the first answer (`replayed: true`) and runs nothing. Never runs SQLite on the caller's
    /// thread; never answers before `COMMIT`.
    pub async fn write<R, F>(&self, meta: TxMeta, f: F) -> Result<Written<R>, WriteError>
    where
        R: Serialize + DeserializeOwned + Send + 'static,
        F: for<'t, 'c> FnOnce(&'t mut Tx<'c>) -> Result<R, WriteError> + Send + 'static,
    {
        let at = std::panic::Location::caller();
        match self.store.write_body(at, self.body(meta, f)).await {
            Ok(answer) => answer,
            Err(e) => Err(store_error(e)),
        }
    }

    /// Queue F as [`WriterHandle::write`] does, for a record nobody waits for (an event of the hub's own): it returns at
    /// once, whatever the disk does, and F runs in the next group with its own savepoint. Never waits for the queue: a
    /// full queue refuses the post ([`PostError::Full`]), counted in [`WriterHandle::dropped_posts`], so a storm of
    /// posts never blocks its caller and never grows without bound. Nobody is told whether it was written: a post
    /// whose closure refuses, or whose group fails to commit, is lost.
    pub fn post<F>(&self, meta: TxMeta, f: F) -> Result<(), PostError>
    where
        F: for<'t, 'c> FnOnce(&'t mut Tx<'c>) -> Result<(), WriteError> + Send + 'static,
    {
        let at = std::panic::Location::caller();
        let body = self.body(meta, f);
        let body: crate::serve::Body<()> =
            Box::new(move |conn: &mut Connection, turn: &mut Turn| {
                if let Err(e) = body(conn, turn)? {
                    tracing::debug!(error = %e, "work.db: a post was not written");
                }
                Ok(())
            });
        self.store.post_body(at, body).map_err(|e| match e {
            crate::Error::Full => PostError::Full,
            _ => PostError::Closed,
        })
    }

    /// How many posts the full queue refused since the writer started.
    pub fn dropped_posts(&self) -> u64 {
        self.store.dropped_posts()
    }

    /// `wal_checkpoint(TRUNCATE)`, run by the store's sync thread on its own connection (never a `VACUUM`: that rewrites
    /// the whole file and holds every queued write, [`VACUUM_FREE_MIN`]). A reader that holds the log keeps it from
    /// cutting the log to nothing.
    pub async fn checkpoint(&self) -> Result<ScrubReport, WriteError> {
        let wal_truncated = self
            .store
            .checkpoint_truncate()
            .await
            .map_err(store_error)?;
        Ok(ScrubReport {
            wal_truncated,
            blocked_by: (!wal_truncated).then_some(Blocker::Readers),
        })
    }

    pub fn status(&self) -> WriterStatus {
        saman::lock(&self.shared.status).clone()
    }

    /// The store's state now (`ready`, `not-ready` with the rule's text, …).
    pub fn state(&self) -> crate::StoreState {
        self.store.state()
    }

    /// The store's state as an event: it changes when the store opens, refuses its file or ends.
    pub fn state_watch(&self) -> tokio::sync::watch::Receiver<crate::StoreState> {
        self.store.state_watch()
    }

    /// An event for each write that may have put an entity's text: this store's own ([`WriterStatus::texts`]), told after
    /// the commit, and a commit of another process or another file at the path, told by the look that found it
    /// ([`moved`](Self::moved)). The number only grows.
    pub fn texts_watch(&self) -> tokio::sync::watch::Receiver<u64> {
        self.shared.texts.subscribe()
    }

    /// The pressure of work.db's disk, shared by every store on it: a producer of background writes (records import)
    /// waits on [`crate::pressure::calm`] with it before each step.
    pub fn pressure_watch(&self) -> crate::pressure::Watch {
        self.store.pressure_watch()
    }

    /// How many checkpoints the store's sync thread has run (a fact for `doctor`).
    pub fn checkpoints(&self) -> u64 {
        self.store.checkpoints()
    }

    /// Ask the store to look at its file now, for a caller that learned of a change (a reader that finds the store not
    /// open, the hub's watch of work.db's folder): one empty group, at whose start the store runs its opening rule again
    /// when the rule said "not ready", and opens another file put at the path. Answers whether the store takes writes
    /// now.
    pub async fn open_again(&self) -> bool {
        let at = std::panic::Location::caller();
        let empty: crate::serve::Body<()> = Box::new(|_: &mut Connection, turn: &mut Turn| {
            turn.unchanged();
            Ok(())
        });
        if let Err(e) = self.store.write_body(at, empty).await {
            tracing::debug!(error = %e, "work.db: the look at the file found it not ready");
        }
        self.state() == crate::StoreState::Ready
    }

    /// Whether the file has a version that the look before this one did not see, for a caller that heard that something
    /// was written in the file's folder (the hub's watch of it): a commit of another process, a write of this store
    /// (many tell nobody of theirs: a post, the embedder's), or another file at the path. The first look says so too.
    /// A checkpoint, and a write that changed nothing, are no version.
    ///
    /// The look runs as a group of the store, so it holds the file's write lock. That is what makes it safe at the moment
    /// when another process writes: its bytes are in the log, and the folder's word is out, a moment before its commit can
    /// be read, and no other word follows. A look with no lock could come between the two and miss the commit; this one
    /// waits until the other has let the lock go, so it sees the whole commit, or runs before its first byte, whose word
    /// is still to come.
    pub async fn moved(&self) -> bool {
        let at = std::panic::Location::caller();
        loop {
            let shared = self.shared.clone();
            let look: crate::serve::Body<Version> =
                Box::new(move |conn: &mut Connection, turn: &mut Turn| {
                    turn.unchanged();
                    // moves for each commit of another connection, never for one of this connection
                    let others = conn.query_row("pragma data_version", [], |r| r.get(0))?;
                    Ok(Version {
                        opened: shared.opened.load(Ordering::SeqCst),
                        others,
                        own: saman::lock(&shared.status).batches,
                    })
                });
            match self.store.write_body(at, look).await {
                Ok(now) => {
                    let before = saman::lock(&self.shared.seen).replace(now);
                    if before.is_some_and(|b| (b.opened, b.others) != (now.opened, now.others)) {
                        // what the other side wrote is not known: it may have put a text
                        self.shared.texts.send_modify(|n| *n += 1);
                    }
                    return before != Some(now);
                }
                // another process holds the lock longer than the store waits for it: its commit is not seen yet. SQLite
                // tells nobody that the lock is free, so the store's own wait for it is asked again
                Err(e) if crate::is_busy(&e) => {
                    tracing::debug!("work.db: the look at its version waits for another writer");
                }
                // not open, or another file was opened just now: the caller's readers find out what is there
                Err(e) => {
                    tracing::debug!(error = %e, "work.db: no look at its version");
                    return true;
                }
            }
        }
    }

    /// The database file the writer owns.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The data folder: the backups and the exports of the graph are in it ([`WriterOpts::data`]).
    pub fn data(&self) -> &Path {
        &self.data
    }
}

/// One request with its type erased: the store thread runs it, or replays a stored answer into it.
trait Job: Send {
    /// Run the closure in TX and keep its value; with KEYED, also answer the JSON to store in `tx.answer`.
    fn run(&mut self, tx: &mut Tx<'_>, keyed: bool) -> Result<Option<String>, WriteError>;
    /// Take the value from a stored answer (`None`: the column is null).
    fn replay(&mut self, answer: Option<&str>) -> Result<(), WriteError>;
}

struct Req<R, F> {
    f: Option<F>,
    value: Option<R>,
}

impl<R, F> Req<R, F> {
    /// The answer: `(tx, replayed)` with the kept value, or the error.
    fn answer(mut self, out: Result<(i64, bool), WriteError>) -> Result<Written<R>, WriteError> {
        out.and_then(|(tx, replayed)| {
            self.value
                .take()
                .map(|value| Written {
                    tx,
                    value,
                    replayed,
                })
                .ok_or_else(|| WriteError::Sql("a request finished without a value".into()))
        })
    }
}

impl<R, F> Job for Req<R, F>
where
    R: Serialize + DeserializeOwned + Send + 'static,
    F: for<'t, 'c> FnOnce(&'t mut Tx<'c>) -> Result<R, WriteError> + Send + 'static,
{
    fn run(&mut self, tx: &mut Tx<'_>, keyed: bool) -> Result<Option<String>, WriteError> {
        let f = self
            .f
            .take()
            .ok_or_else(|| WriteError::Sql("a request ran twice".into()))?;
        let value = f(tx)?;
        let answer = if keyed {
            let text = serde_json::to_string(&value)
                .map_err(|e| WriteError::Sql(format!("the answer cannot be stored: {e}")))?;
            Some(if text.len() > ANSWER_MAX {
                TRUNCATED.to_string()
            } else {
                text
            })
        } else {
            None
        };
        self.value = Some(value);
        Ok(answer)
    }

    fn replay(&mut self, answer: Option<&str>) -> Result<(), WriteError> {
        match answer {
            None => Err(WriteError::Refused(
                "the first answer is no longer kept; read the entity".into(),
            )),
            Some(TRUNCATED) => Err(WriteError::Refused(
                "the first answer was too large to replay; read the entity".into(),
            )),
            // `[excised <tx>]` (Task 8) is no JSON value, so it can never be a stored answer.
            Some(text) if text.starts_with(super::excise::MARKER_PREFIX) => Err(
                WriteError::Refused("this answer was excised; read the entity".into()),
            ),
            Some(text) => {
                let value = serde_json::from_str(text).map_err(|e| {
                    WriteError::Refused(format!(
                        "the first answer cannot be read back ({e}); read the entity"
                    ))
                })?;
                self.value = Some(value);
                Ok(())
            }
        }
    }
}

fn panic_text(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "a panic without a message".into())
}

/// `max(now, previous at)`: a clock stepping back never reorders time.
pub(super) fn next_at(last_at: &mut f64, clock: Option<&Clock>) -> f64 {
    let now = match clock {
        Some(c) => c(),
        None => stund::wall()
            .duration_since(UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64()),
    };
    *last_at = last_at.max(now);
    *last_at
}

/// What [`one`] did with a request.
struct One {
    /// `(tx, replayed)`, or the error.
    out: Result<(i64, bool), WriteError>,
    /// Answered from a stored answer.
    replay: bool,
    /// It changed no row and kept nothing (see [`one`]).
    noop: bool,
    /// It put an entity's text.
    text: bool,
}

impl One {
    fn of(out: Result<(i64, bool), WriteError>) -> One {
        One {
            out,
            replay: false,
            noop: false,
            text: false,
        }
    }

    fn err(e: WriteError) -> One {
        One::of(Err(e))
    }
}

/// One request inside the open batch: a stored answer for a repeated `(actor, req)`, else the closure in its own
/// savepoint after its `tx` row. With DETECT_NOOP, a closure that changed no row (the connection's own count of changes
/// says, in every table): a write without a `req` that changed none is no version of the store, so its savepoint is rolled
/// back, `tx` row and all, and it answers the store's head. A keyed one keeps its row, whose answer a repeat replays.
fn one(
    conn: &mut Connection,
    guard: &Arc<Guard>,
    last_at: &mut f64,
    clock: Option<&Clock>,
    meta: TxMeta,
    job: &mut dyn Job,
    detect_noop: bool,
) -> One {
    if let Some(req) = &meta.req {
        let hit = conn
            .query_row(
                "select id, answer from tx where actor = ?1 and req = ?2",
                params![meta.actor, req],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?)),
            )
            .optional();
        match hit {
            Err(e) => return One::err(e.into()),
            Ok(Some((id, answer))) => {
                return One {
                    replay: true,
                    ..One::of(job.replay(answer.as_deref()).map(|()| (id, true)))
                };
            }
            Ok(None) => {}
        }
    }
    let at = next_at(last_at, clock);
    let keyed = meta.req.is_some();
    let mut tx = match Tx::begin(conn, meta, at, guard.clone()) {
        Ok(tx) => tx,
        Err(e) => return One::err(e.into()),
    };
    let id = tx.id();
    // the changes the connection has counted with the `tx` row in: the closure's own are the ones after it
    let base = tx.sql().total_changes();
    // An `Err` or a panic drops `tx`, which rolls its savepoint back: the batch's other requests stay.
    let answer = match catch_unwind(AssertUnwindSafe(|| job.run(&mut tx, keyed))) {
        Ok(Ok(answer)) => answer,
        Ok(Err(e)) => return One::err(e),
        Err(p) => {
            let text = panic_text(&*p);
            return One::err(WriteError::Sql(format!("the write panicked: {text}")));
        }
    };
    if !keyed && detect_noop && tx.sql().total_changes() == base {
        // no row changed (SQLite counts every insert, update and delete of the closure, in a table WITHOUT ROWID and a
        // bookkeeping table too, which the update hook does not report): dropping `tx` rolls its savepoint back, the `tx`
        // row with it, so the store has no new version
        drop(tx);
        let head = conn.query_row("select coalesce(max(id), 0) from tx", [], |r| {
            r.get::<_, i64>(0)
        });
        return match head {
            Ok(head) => One {
                noop: true,
                ..One::of(Ok((head, false)))
            },
            Err(e) => One::err(e.into()),
        };
    }
    if let Some(answer) = answer
        && let Err(e) = tx.sql().execute(
            "update tx set answer = ?1 where id = ?2",
            params![answer, id],
        )
    {
        return One::err(e.into());
    }
    let text = tx.wrote_text();
    match tx.release() {
        Ok(()) => One {
            text,
            ..One::of(Ok((id, false)))
        },
        Err(e) => One::err(e.into()),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::graph::schema::GRAPH_DDL;
    use crate::graph::tx::Class;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    /// The store's queue: what a full queue refuses a post at.
    const QUEUE: usize = crate::thread::QUEUE;

    /// What the tests write besides the graph tables: `t` rows carry their tx; `child` → `parent` is a deferred
    /// foreign key, so a violation fails the batch's `COMMIT` itself.
    const TEST_DDL: &str = "create table t (v integer, tx integer);
        create table parent (id integer primary key);
        create table child (p integer references parent(id) deferrable initially deferred);";

    /// The tests' opening rule: an empty file gets the graph tables and the test tables; foreign keys on.
    pub(crate) fn rule() -> OpenRule {
        Arc::new(|_b: &saman::Blocking, c: &mut Connection, _: &Path| {
            let v: i64 = c
                .query_row("pragma user_version", [], |r| r.get(0))
                .unwrap();
            if v == 0 {
                c.execute_batch(GRAPH_DDL).unwrap();
                c.execute_batch(TEST_DDL).unwrap();
                c.pragma_update(None, "user_version", 7).unwrap();
            }
            c.pragma_update(None, "foreign_keys", "ON").unwrap();
            OpenOutcome::Ready { schema: 7 }
        })
    }

    pub(crate) fn opts(max_batch: usize) -> WriterOpts {
        WriterOpts {
            max_batch,
            ..WriterOpts::default()
        }
    }

    pub(crate) fn keyed(actor: &str, req: &str) -> TxMeta {
        let mut m = TxMeta::new(actor, Class::Agent, "mcp:test");
        m.req = Some(req.into());
        m
    }

    fn meta() -> TxMeta {
        TxMeta::new("agent:s1", Class::Agent, "mcp:test")
    }

    /// Insert V into `t` with the request's tx; answers V.
    fn put(
        v: i64,
    ) -> impl for<'t, 'c> FnOnce(&'t mut Tx<'c>) -> Result<i64, WriteError> + Send + 'static {
        move |tx: &mut Tx<'_>| {
            tx.sql()
                .execute("insert into t (v, tx) values (?1, ?2)", params![v, tx.id()])?;
            Ok(v)
        }
    }

    pub(crate) fn count(path: &Path, sql: &str) -> i64 {
        crate::open_readonly(path)
            .unwrap()
            .query_row(sql, [], |r| r.get(0))
            .unwrap()
    }

    fn values(path: &Path) -> Vec<i64> {
        let c = crate::open_readonly(path).unwrap();
        let mut st = c.prepare("select v from t order by v").unwrap();
        st.query_map([], |r| r.get(0))
            .unwrap()
            .map(|v| v.unwrap())
            .collect()
    }

    pub(crate) async fn stop(w: Writer) {
        saman::spawn_blocking("urdr-test", move |_b| w.shutdown())
            .await
            .unwrap();
    }

    /// Holds the first batch at its `COMMIT` until released, and records every batch's size.
    struct Gate {
        armed: AtomicBool,
        reached: Mutex<mpsc::Sender<()>>,
        release: Mutex<mpsc::Receiver<()>>,
        sizes: Mutex<Vec<usize>>,
    }

    /// A gate's hooks, the "reached" receiver and the "release" sender.
    fn gate() -> (Arc<Gate>, Hooks, mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (reached_tx, reached_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let g = Arc::new(Gate {
            armed: AtomicBool::new(true),
            reached: Mutex::new(reached_tx),
            release: Mutex::new(release_rx),
            sizes: Mutex::new(Vec::new()),
        });
        let h = g.clone();
        let hooks = Hooks {
            before_commit: Some(Arc::new(move |n| {
                saman::lock(&h.sizes).push(n);
                if h.armed.swap(false, Ordering::SeqCst) {
                    saman::lock(&h.reached).send(()).unwrap();
                    // the writer's own thread: no runtime owns it, so it takes a token of its own
                    saman::entry(|b| saman::recv(b, &saman::lock(&h.release)))
                        .unwrap()
                        .unwrap();
                }
            })),
            ..Hooks::default()
        };
        (g, hooks, reached_rx, release_tx)
    }

    /// Wait on a std channel without blocking the test's runtime (spawned writes still get to run).
    async fn reached(rx: mpsc::Receiver<()>) {
        saman::spawn_blocking("urdr-test", move |b| saman::recv(b, &rx).unwrap())
            .await
            .unwrap();
    }

    /// Let spawned writes reach the channel. The tests run on a single-threaded runtime: a spawned write runs, as soon
    /// as this task waits, up to the answer it then waits for, which is after its request is on the channel; and a
    /// yield lets every task spawned before it run first.
    async fn settle() {
        tokio::task::yield_now().await;
    }

    fn spawn_at(
        b: &saman::Blocking,
        dir: &tempfile::TempDir,
        opts: WriterOpts,
        hooks: Hooks,
    ) -> (Writer, WriterHandle, PathBuf) {
        let path = dir.path().join("work.db");
        let (w, h) = Writer::spawn_with_hooks(b, &path, opts, rule(), hooks).unwrap();
        (w, h, path)
    }

    /// A post returns before the commit, whatever the disk does (the batch is held at its `COMMIT`), and its row is
    /// there once the commit is released: nobody waited for it.
    #[test]
    fn a_post_returns_before_the_commit_and_its_row_follows() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir().unwrap();
                let (_g, hooks, at_commit, release) = gate();
                let (w, h, path) = spawn_at(b, &dir, opts(256), hooks);
                let post = |v: i64| {
                    h.post(meta(), move |tx: &mut Tx<'_>| {
                        tx.sql().execute(
                            "insert into t (v, tx) values (?1, ?2)",
                            params![v, tx.id()],
                        )?;
                        Ok(())
                    })
                };
                post(1).unwrap();
                reached(at_commit).await;
                // the writer sits at the first batch's COMMIT: the post is back, the row is not there
                post(2).unwrap();
                assert_eq!(count(&path, "select count(*) from t"), 0, "held at COMMIT");
                release.send(()).unwrap();
                saman::spawn_blocking("urdr-test", {
                    let path = path.clone();
                    move |_b| {
                        skuld::wait_until("both posts are written", 30, || {
                            (count(&path, "select count(*) from t") == 2).then_some(())
                        })
                    }
                })
                .await
                .unwrap();
                assert_eq!(values(&path), vec![1, 2]);
                assert_eq!(h.dropped_posts(), 0);
                stop(w).await;
            })
        })
        .unwrap();
    }

    /// A full queue refuses a post at once, and counts it: the post never waits for room.
    #[test]
    fn a_post_into_a_full_queue_is_dropped_and_counted_never_waited_for() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir().unwrap();
                let (_g, hooks, at_commit, release) = gate();
                // one request per batch: the held batch takes one off the channel, and the rest wait on it
                let (w, h, path) = spawn_at(b, &dir, opts(1), hooks);
                let post = |v: i64| {
                    h.post(meta(), move |tx: &mut Tx<'_>| {
                        tx.sql().execute(
                            "insert into t (v, tx) values (?1, ?2)",
                            params![v, tx.id()],
                        )?;
                        Ok(())
                    })
                };
                post(0).unwrap();
                reached(at_commit).await;
                for v in 1..=QUEUE as i64 {
                    post(v).unwrap();
                }
                assert_eq!(h.queued(), QUEUE);
                assert_eq!(post(9999), Err(PostError::Full));
                assert_eq!(post(9999), Err(PostError::Full));
                assert_eq!(h.dropped_posts(), 2);
                release.send(()).unwrap();
                saman::spawn_blocking("urdr-test", {
                    let path = path.clone();
                    move |_b| {
                        skuld::wait_until("every queued post is written", 60, || {
                            (count(&path, "select count(*) from t") == QUEUE as i64 + 1)
                                .then_some(())
                        })
                    }
                })
                .await
                .unwrap();
                assert_eq!(count(&path, "select count(*) from t where v = 9999"), 0);
                stop(w).await;
            })
        })
        .unwrap();
    }

    // the writer's own `COMMIT`, held by the disk (a SQLite commit hook that waits), reads `Slow` with the label
    // `commit` in the writer's beat: no stall, whatever its age
    #[test]
    fn the_writers_commit_reads_slow_in_its_beat() {
        saman::entry(|b2| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir().unwrap();
                let (held_tx, held) = mpsc::channel::<()>();
                let (release, released) = mpsc::channel::<()>();
                let seam = Arc::new(Mutex::new(Some((held_tx, released))));
                let inner = rule();
                // the hook is set after the opening rule: its DDL commits at once
                let hooked: OpenRule =
                    Arc::new(move |b: &saman::Blocking, c: &mut Connection, p: &Path| {
                        let out = inner(b, c, p);
                        if let Some((held_tx, released)) = saman::lock(&seam).take() {
                            c.commit_hook(Some(move || {
                                saman::delivered(held_tx.send(()), "test: the commit started");
                                // a bound on a failure only: the test releases the hook as soon as it has looked
                                // the writer's own thread: no runtime owns it, so it takes a token of its own
                                saman::delivered(
                                    saman::entry(|b| {
                                        saman::recv_timeout(b, &released, Duration::from_secs(30))
                                    })
                                    .unwrap(),
                                    "test: the release",
                                );
                                false
                            }))
                            .unwrap();
                        }
                        out
                    });
                let path = dir.path().join("work.db");
                let (w, h) = Writer::spawn(b2, &path, opts(256), hooked).unwrap();
                let write = saman::spawn("urdr-test", {
                    let h = h.clone();
                    async move { h.write(meta(), put(1)).await }
                });
                reached(held).await;
                let now = w.beat().now();
                release.send(()).unwrap();
                let state = (now.state, now.label);
                assert_eq!(state, (saman::beat::State::Slow, "commit"));
                write.await.unwrap().unwrap();
                stop(w).await;
            })
        })
        .unwrap();
    }

    // the checkpoint runs on the store's sync thread, on a connection of its own: the store thread takes writes while it
    // runs (`urdr`'s sync tests); the start's `VACUUM` is a step of the open, under the beat's `open`
    // (`a_start_hands_out_no_store_while_it_gives_space_back`)

    #[test]
    fn no_answer_before_commit() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir().unwrap();
                let (_g, hooks, at_commit, release) = gate();
                let (w, h, path) = spawn_at(b, &dir, opts(256), hooks);
                let write = saman::spawn("urdr-test", {
                    let h = h.clone();
                    async move { h.write(meta(), put(1)).await }
                });
                reached(at_commit).await;
                settle().await;
                assert!(!write.is_finished(), "answered before COMMIT");
                assert_eq!(
                    count(&path, "select count(*) from t"),
                    0,
                    "not committed yet"
                );
                release.send(()).unwrap();
                let done = write.await.unwrap().unwrap();
                assert_eq!(done.value, 1);
                assert!(!done.replayed);
                assert_eq!(count(&path, "select count(*) from t"), 1);
                stop(w).await;
            })
        })
        .unwrap();
    }

    #[test]
    fn a_failed_request_rolls_back_only_its_savepoint() {
        saman::entry(|b2| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir().unwrap();
                let (g, hooks, at_commit, release) = gate();
                let (w, h, path) = spawn_at(b2, &dir, opts(3), hooks);
                // Hold a first batch so the next three share one.
                let first = saman::spawn("urdr-test", {
                    let h = h.clone();
                    async move { h.write(meta(), put(0)).await }
                });
                reached(at_commit).await;
                let a = saman::spawn("urdr-test", {
                    let h = h.clone();
                    async move { h.write(meta(), put(1)).await }
                });
                let b = saman::spawn("urdr-test", {
                    let h = h.clone();
                    async move {
                        h.write(meta(), |tx: &mut Tx<'_>| {
                            tx.sql()
                                .execute("insert into t (v, tx) values (2, ?1)", [tx.id()])?;
                            Err::<i64, _>(WriteError::Refused("no".into()))
                        })
                        .await
                    }
                });
                let c = saman::spawn("urdr-test", {
                    let h = h.clone();
                    async move { h.write(meta(), put(3)).await }
                });
                settle().await;
                release.send(()).unwrap();
                first.await.unwrap().unwrap();
                assert_eq!(a.await.unwrap().unwrap().value, 1);
                assert_eq!(b.await.unwrap(), Err(WriteError::Refused("no".into())));
                assert_eq!(c.await.unwrap().unwrap().value, 3);
                assert_eq!(*saman::lock(&g.sizes), vec![1, 3], "one batch of three");
                assert_eq!(values(&path), vec![0, 1, 3]);
                assert_eq!(
                    count(&path, "select count(*) from tx"),
                    3,
                    "the failed request's tx row is gone too"
                );
                stop(w).await;
            })
        })
        .unwrap();
    }

    #[test]
    fn a_panicking_request_is_its_own_error() {
        saman::entry(|b2| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir().unwrap();
                let (g, hooks, at_commit, release) = gate();
                let (w, h, path) = spawn_at(b2, &dir, opts(3), hooks);
                let first = saman::spawn("urdr-test", {
                    let h = h.clone();
                    async move { h.write(meta(), put(0)).await }
                });
                reached(at_commit).await;
                let a = saman::spawn("urdr-test", {
                    let h = h.clone();
                    async move { h.write(meta(), put(1)).await }
                });
                let b = saman::spawn("urdr-test", {
                    let h = h.clone();
                    async move {
                        h.write(meta(), |tx: &mut Tx<'_>| -> Result<i64, WriteError> {
                            tx.sql()
                                .execute("insert into t (v, tx) values (2, ?1)", [tx.id()])?;
                            panic!("boom")
                        })
                        .await
                    }
                });
                let c = saman::spawn("urdr-test", {
                    let h = h.clone();
                    async move { h.write(meta(), put(3)).await }
                });
                settle().await;
                release.send(()).unwrap();
                first.await.unwrap().unwrap();
                assert_eq!(a.await.unwrap().unwrap().value, 1);
                match b.await.unwrap() {
                    Err(WriteError::Sql(text)) => {
                        assert!(text.contains("panicked: boom"), "{text}")
                    }
                    other => panic!("{other:?}"),
                }
                assert_eq!(c.await.unwrap().unwrap().value, 3);
                assert_eq!(*saman::lock(&g.sizes), vec![1, 3]);
                assert_eq!(values(&path), vec![0, 1, 3]);
                // The writer thread survived the panic.
                assert_eq!(h.write(meta(), put(4)).await.unwrap().value, 4);
                stop(w).await;
            })
        })
        .unwrap();
    }

    #[test]
    fn a_failed_commit_fails_the_whole_batch_retryable() {
        saman::entry(|b| {
        saman::block_on_current(async {
            let dir = tempfile::tempdir().unwrap();
            let (g, hooks, at_commit, release) = gate();
            let (w, h, path) = spawn_at(b, &dir, opts(4), hooks);
            let first = saman::spawn("urdr-test", {
                let h = h.clone();
                async move { h.write(meta(), put(0)).await }
            });
            reached(at_commit).await;
            let mut writes = Vec::new();
            for v in 1..=3 {
                let h = h.clone();
                writes.push(saman::spawn("urdr-test", async move {
                    h.write(meta(), put(v)).await
                }));
            }
            // A deferred foreign-key violation: every statement succeeds, COMMIT fails.
            let orphan = saman::spawn("urdr-test", {
                let h = h.clone();
                async move {
                    h.write(meta(), |tx: &mut Tx<'_>| {
                        tx.sql().execute("insert into child (p) values (99)", [])?;
                        Ok(())
                    })
                    .await
                }
            });
            settle().await;
            release.send(()).unwrap();
            first.await.unwrap().unwrap();
            for j in writes {
                assert!(
                    matches!(j.await.unwrap(), Err(WriteError::Retryable(t)) if t.contains("FOREIGN KEY")),
                    "every request of the batch is retryable"
                );
            }
            assert!(matches!(
                orphan.await.unwrap(),
                Err(WriteError::Retryable(_))
            ));
            assert_eq!(*saman::lock(&g.sizes), vec![1, 4]);
            assert_eq!(values(&path), vec![0], "nothing of the batch was written");
            assert_eq!(count(&path, "select count(*) from tx"), 1);
            // The transaction was ended: the next batch commits.
            assert_eq!(h.write(meta(), put(5)).await.unwrap().value, 5);
            assert_eq!(values(&path), vec![0, 5]);
            stop(w).await;
        })
    }).unwrap();
    }

    #[test]
    fn batches_are_bounded_by_size() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir().unwrap();
                let (g, hooks, at_commit, release) = gate();
                let (w, h, path) = spawn_at(b, &dir, opts(4), hooks);
                let first = saman::spawn("urdr-test", {
                    let h = h.clone();
                    async move { h.write(meta(), put(0)).await }
                });
                reached(at_commit).await;
                let mut writes = Vec::new();
                for v in 1..=10 {
                    let h = h.clone();
                    writes.push(saman::spawn("urdr-test", async move {
                        h.write(meta(), put(v)).await
                    }));
                }
                settle().await;
                release.send(()).unwrap();
                first.await.unwrap().unwrap();
                for j in writes {
                    j.await.unwrap().unwrap();
                }
                // Size: ten queued requests go in batches of at most four.
                assert_eq!(*saman::lock(&g.sizes), vec![1, 4, 4, 2]);
                // A lone request commits alone at once: no wait for company.
                h.write(meta(), put(11)).await.unwrap();
                assert_eq!(saman::lock(&g.sizes).last(), Some(&1));
                assert_eq!(count(&path, "select count(*) from t"), 12);
                assert_eq!(h.status().batches, 5);
                assert_eq!(h.status().writes, 12);
                stop(w).await;
            })
        })
        .unwrap();
    }

    #[test]
    fn tx_at_is_monotonic_under_a_clock_step_back() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir().unwrap();
                let times = Arc::new(Mutex::new(vec![100.0, 200.0, 150.0, 50.0, 300.0]));
                let t = times.clone();
                let hooks = Hooks {
                    clock: Some(Arc::new(move || saman::lock(&t).remove(0))),
                    ..Hooks::default()
                };
                let (w, h, path) = spawn_at(b, &dir, opts(1), hooks);
                for v in 0..5 {
                    h.write(meta(), put(v)).await.unwrap();
                }
                let c = crate::open_readonly(&path).unwrap();
                let ats: Vec<f64> = c
                    .prepare("select at from tx order by id")
                    .unwrap()
                    .query_map([], |r| r.get(0))
                    .unwrap()
                    .map(|v| v.unwrap())
                    .collect();
                assert_eq!(ats, vec![100.0, 200.0, 200.0, 200.0, 300.0]);
                drop(c);
                stop(w).await;
                // A new writer reads the file's last time once at open: a clock behind it never goes back.
                let hooks = Hooks {
                    clock: Some(Arc::new(|| 10.0)),
                    ..Hooks::default()
                };
                let (w, h, path) = spawn_at(b, &dir, opts(1), hooks);
                let done = h.write(meta(), put(5)).await.unwrap();
                let at: f64 = crate::open_readonly(&path)
                    .unwrap()
                    .query_row("select at from tx where id = ?1", [done.tx], |r| r.get(0))
                    .unwrap();
                assert_eq!(at, 300.0);
                stop(w).await;
            })
        })
        .unwrap();
    }

    #[test]
    fn a_repeated_req_returns_the_first_answer() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir().unwrap();
                let (w, h, path) = spawn_at(b, &dir, opts(256), Hooks::default());
                let first = h.write(keyed("agent:s1", "r-1"), put(1)).await.unwrap();
                assert!(!first.replayed);
                let again = h.write(keyed("agent:s1", "r-1"), put(2)).await.unwrap();
                assert_eq!(
                    again,
                    Written {
                        tx: first.tx,
                        value: 1,
                        replayed: true
                    }
                );
                assert_eq!(values(&path), vec![1], "the repeat ran nothing");
                // The key is the actor's: another actor's same key is its own request.
                let other = h.write(keyed("agent:s2", "r-1"), put(3)).await.unwrap();
                assert!(!other.replayed);
                assert_ne!(other.tx, first.tx);
                // A failed request leaves no answer: its repeat runs.
                let failed = h
                    .write(keyed("agent:s1", "r-2"), |_: &mut Tx<'_>| {
                        Err::<i64, _>(WriteError::Refused("not now".into()))
                    })
                    .await;
                assert!(failed.is_err());
                let retried = h.write(keyed("agent:s1", "r-2"), put(4)).await.unwrap();
                assert!(!retried.replayed);
                assert_eq!(values(&path), vec![1, 3, 4]);
                assert_eq!(h.status().replays, 1);
                stop(w).await;
            })
        })
        .unwrap();
    }

    #[test]
    fn the_same_req_twice_in_one_batch_writes_once() {
        saman::entry(|b2| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir().unwrap();
                let (g, hooks, at_commit, release) = gate();
                let (w, h, path) = spawn_at(b2, &dir, opts(256), hooks);
                let first = saman::spawn("urdr-test", {
                    let h = h.clone();
                    async move { h.write(meta(), put(0)).await }
                });
                reached(at_commit).await;
                let a = saman::spawn("urdr-test", {
                    let h = h.clone();
                    async move { h.write(keyed("agent:s1", "r-1"), put(1)).await }
                });
                let b = saman::spawn("urdr-test", {
                    let h = h.clone();
                    async move { h.write(keyed("agent:s1", "r-1"), put(2)).await }
                });
                settle().await;
                release.send(()).unwrap();
                first.await.unwrap().unwrap();
                let (a, b) = (a.await.unwrap().unwrap(), b.await.unwrap().unwrap());
                assert_eq!(*saman::lock(&g.sizes), vec![1, 2], "both in one batch");
                assert_eq!(a.tx, b.tx);
                assert_eq!(a.value, b.value);
                assert!(
                    a.replayed != b.replayed,
                    "one ran, one was answered from it"
                );
                assert_eq!(count(&path, "select count(*) from t where v in (1, 2)"), 1);
                assert_eq!(count(&path, "select count(*) from tx where req = 'r-1'"), 1);
                stop(w).await;
            })
        })
        .unwrap();
    }

    #[test]
    fn an_answer_over_64k_replays_as_refused() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir().unwrap();
                let (w, h, path) = spawn_at(b, &dir, opts(256), Hooks::default());
                let big = "x".repeat(70_000);
                let first = h
                    .write(keyed("agent:s1", "big"), {
                        let big = big.clone();
                        move |_: &mut Tx<'_>| Ok(big)
                    })
                    .await
                    .unwrap();
                assert_eq!(first.value, big, "the first answer is whole");
                let stored: String = crate::open_readonly(&path)
                    .unwrap()
                    .query_row("select answer from tx where req = 'big'", [], |r| r.get(0))
                    .unwrap();
                assert_eq!(stored, TRUNCATED);
                let again = h
                    .write(keyed("agent:s1", "big"), |_: &mut Tx<'_>| {
                        Ok("ran again".to_string())
                    })
                    .await;
                assert_eq!(
                    again,
                    Err(WriteError::Refused(
                        "the first answer was too large to replay; read the entity".into()
                    ))
                );
                assert_eq!(count(&path, "select count(*) from tx"), 1);
                stop(w).await;
            })
        })
        .unwrap();
    }

    #[test]
    fn writes_never_run_on_the_callers_thread() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir().unwrap();
                let (w, h, _path) = spawn_at(b, &dir, opts(256), Hooks::default());
                let me = std::thread::current().id();
                let seen = Arc::new(Mutex::new(None));
                let s = seen.clone();
                let name = h
                    .write(meta(), move |_: &mut Tx<'_>| {
                        *saman::lock(&s) = Some(std::thread::current().id());
                        Ok(std::thread::current().name().map(str::to_string))
                    })
                    .await
                    .unwrap();
                assert_eq!(name.value.as_deref(), Some("urdr:work.db"));
                assert_ne!(saman::lock(&seen).unwrap(), me);
                stop(w).await;
            })
        })
        .unwrap();
    }

    #[test]
    fn no_req_stores_no_answer() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir().unwrap();
                let (w, h, path) = spawn_at(b, &dir, opts(256), Hooks::default());
                let done = h.write(meta(), put(1)).await.unwrap();
                let (req, answer): (Option<String>, Option<String>) = crate::open_readonly(&path)
                    .unwrap()
                    .query_row("select req, answer from tx where id = ?1", [done.tx], |r| {
                        Ok((r.get(0)?, r.get(1)?))
                    })
                    .unwrap();
                assert_eq!((req, answer), (None, None));
                let keyed_done = h.write(keyed("agent:s1", "k"), put(2)).await.unwrap();
                let answer: Option<String> = crate::open_readonly(&path)
                    .unwrap()
                    .query_row(
                        "select answer from tx where id = ?1",
                        [keyed_done.tx],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(answer.as_deref(), Some("2"));
                stop(w).await;
            })
        })
        .unwrap();
    }

    /// A write that changes no row is no version of the store: no `tx` row stays, nothing goes on the bus (a subscriber
    /// reads a change as "the store moved", so an empty one made a new subscriber see a change nobody made), and its
    /// answer names the store's head. A keyed write keeps its row: its stored answer is what a repeat replays.
    #[test]
    fn a_write_that_changes_nothing_is_no_version() {
        saman::entry(|b2| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("work.db");
                let base = rule();
                let with_instance: OpenRule =
                    Arc::new(move |b: &saman::Blocking, c: &mut Connection, p: &Path| {
                        let out = base(b, c, p);
                        c.execute_batch(
                            "create table if not exists meta (key text primary key, value text);
                     insert or ignore into meta (key, value) values ('instance', 'i1');",
                        )
                        .unwrap();
                        out
                    });
                let bus = straumr::Bus::new(straumr::Limits::default());
                let mut o = opts(256);
                o.bus = Some(bus.clone());
                let (w, h) =
                    Writer::spawn_with_hooks(b2, &path, o, with_instance, Hooks::default())
                        .unwrap();
                let first = h.write(meta(), put(1)).await.unwrap();
                let mut sub = bus.subscribe(bus.heads());
                let none = h
                    .write(meta(), |_: &mut Tx<'_>| Ok::<_, WriteError>(()))
                    .await
                    .unwrap();
                assert_eq!(none.tx, first.tx, "the answer names the head");
                assert_eq!(
                    count(&path, "select count(*) from tx"),
                    1,
                    "no tx row stays"
                );
                assert!(sub.try_next().is_none(), "nothing goes on the bus");
                let keyed_none = h
                    .write(keyed("agent:s1", "k"), |_: &mut Tx<'_>| {
                        Ok::<_, WriteError>(())
                    })
                    .await
                    .unwrap();
                assert_eq!(keyed_none.tx, first.tx + 1, "a keyed write keeps its row");
                assert_eq!(count(&path, "select count(*) from tx"), 2);
                stop(w).await;
            })
        })
        .unwrap();
    }

    #[test]
    fn secure_delete_is_on() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir().unwrap();
                let (w, h, path) = spawn_at(b, &dir, WriterOpts::default(), Hooks::default());
                let pragmas = h
                    .write(meta(), |tx: &mut Tx<'_>| {
                        let q = |p: &str| -> Result<String, WriteError> {
                            Ok(tx
                                .sql()
                                .query_row(&format!("pragma {p}"), [], |r| {
                                    r.get::<_, rusqlite::types::Value>(0)
                                })
                                .map(|v| match v {
                                    rusqlite::types::Value::Integer(i) => i.to_string(),
                                    rusqlite::types::Value::Text(t) => t,
                                    other => format!("{other:?}"),
                                })?)
                        };
                        Ok((q("secure_delete")?, q("journal_mode")?, q("synchronous")?))
                    })
                    .await
                    .unwrap()
                    .value;
                // secure_delete on; WAL; synchronous NORMAL (1): a commit makes no flush, the sync thread does.
                assert_eq!(pragmas, ("1".into(), "wal".into(), "1".into()));
                let mode = eitri::fs::metadata_async(&path)
                    .await
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777;
                assert_eq!(mode, 0o600, "a file the writer makes is the user's only");
                stop(w).await;
            })
        })
        .unwrap();
    }

    #[test]
    fn maintain_runs_between_batches() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir().unwrap();
                let (_g, hooks, at_commit, release) = gate();
                let (w, h, path) = spawn_at(b, &dir, opts(256), hooks);
                let first = saman::spawn("urdr-test", {
                    let h = h.clone();
                    async move { h.write(meta(), put(0)).await }
                });
                reached(at_commit).await;
                let scrub = saman::spawn("urdr-test", {
                    let h = h.clone();
                    async move { h.checkpoint().await }
                });
                settle().await;
                assert!(!scrub.is_finished(), "maintenance waits for the open batch");
                release.send(()).unwrap();
                first.await.unwrap().unwrap();
                // a TRUNCATE checkpoint fails inside a transaction: truncated means it ran between batches
                assert_eq!(
                    scrub.await.unwrap().unwrap(),
                    ScrubReport {
                        wal_truncated: true,
                        blocked_by: None
                    }
                );
                assert_eq!(values(&path), vec![0]);
                // (A reader blocking TRUNCATE is Task 8's `a_reader_blocks_truncate_and_the_report_says_so`: it waits out the
                // 5 s busy timeout.)
                h.write(meta(), put(1)).await.unwrap();
                assert_eq!(
                    h.checkpoint().await.unwrap(),
                    ScrubReport {
                        wal_truncated: true,
                        blocked_by: None
                    }
                );
                assert_eq!(values(&path), vec![0, 1]);
                stop(w).await;
            })
        })
        .unwrap();
    }

    /// `ROWS` rows into `t` in one request.
    fn fill(
        rows: i64,
    ) -> impl for<'t, 'c> FnOnce(&'t mut Tx<'c>) -> Result<i64, WriteError> + Send + 'static {
        move |tx: &mut Tx<'_>| {
            tx.sql().execute(
                "with recursive c(x) as (select 1 union all select x + 1 from c where x < ?1) \
                 insert into t (v, tx) select x, 0 from c",
                params![rows],
            )?;
            Ok(rows)
        }
    }

    fn drop_all()
    -> impl for<'t, 'c> FnOnce(&'t mut Tx<'c>) -> Result<i64, WriteError> + Send + 'static {
        |tx: &mut Tx<'_>| {
            tx.sql().execute("delete from t", [])?;
            Ok(0)
        }
    }

    /// A file whose rows were all deleted: many free pages. Its writer is stopped. The file's size and free pages.
    async fn file_with_free_pages(
        b: &saman::Blocking,
        dir: &tempfile::TempDir,
    ) -> (PathBuf, u64, i64) {
        let (w, h, path) = spawn_at(b, dir, opts(256), Hooks::default());
        h.write(meta(), fill(200_000)).await.unwrap();
        h.write(meta(), drop_all()).await.unwrap();
        assert_eq!(h.checkpoint().await.unwrap().blocked_by, None);
        stop(w).await;
        let size = eitri::fs::metadata_async(&path).await.unwrap().len();
        (path.clone(), size, count(&path, "pragma freelist_count"))
    }

    /// A scrub (a checkpoint) on a serving writer never runs `VACUUM`: the file keeps its size and its free pages.
    #[test]
    fn a_checkpoint_on_a_serving_writer_never_vacuums() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir().unwrap();
                let (w, h, path) = spawn_at(b, &dir, opts(256), Hooks::default());
                h.write(meta(), fill(200_000)).await.unwrap();
                h.checkpoint().await.unwrap();
                let big = eitri::fs::metadata_async(&path).await.unwrap().len();
                h.write(meta(), drop_all()).await.unwrap();
                h.checkpoint().await.unwrap();
                assert_eq!(
                    eitri::fs::metadata_async(&path).await.unwrap().len(),
                    big,
                    "the file did not shrink: no VACUUM ran"
                );
                assert!(count(&path, "pragma freelist_count") > 0);
                stop(w).await;
            })
        })
        .unwrap();
    }

    /// A start gives the space of a file with many free pages back, before the writer serves.
    #[test]
    fn a_start_gives_back_the_space_of_many_free_pages() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir().unwrap();
                let (path, big, free) = file_with_free_pages(b, &dir).await;
                assert!(free > 0);
                let hooks = Hooks {
                    vacuum_free_min: Some(64 << 10),
                    ..Hooks::default()
                };
                let (w, _h, _) = spawn_at(b, &dir, opts(256), hooks);
                // the stop is queued behind the thread's start, and joined: the start's work is done when it returns
                stop(w).await;
                assert_eq!(count(&path, "pragma freelist_count"), 0);
                assert!(eitri::fs::metadata_async(&path).await.unwrap().len() < big);
            })
        })
        .unwrap();
    }

    /// The start's give-back is a step of the open: `spawn` returns only after it, so a reader that opens a connection
    /// when it has the handle is never handed a store that is still in the `VACUUM` (whose exclusive lock would hold the
    /// reader for the whole run). The status then says what was given back and how long it took.
    #[test]
    fn a_start_hands_out_no_store_while_it_gives_space_back() {
        saman::entry(|b2| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir().unwrap();
                let (path, big, free) = file_with_free_pages(b2, &dir).await;
                assert!(free > 0);
                let (in_tx, in_rx) = mpsc::channel::<()>();
                let (go_tx, go_rx) = mpsc::channel::<()>();
                let go_rx = Mutex::new(go_rx);
                let hooks = Hooks {
                    vacuum_free_min: Some(64 << 10),
                    before_maintain: Some(Arc::new(move || {
                        saman::delivered(in_tx.send(()), "the test's give-back signal");
                        // bounded: a start that never goes on fails the test in seconds
                        // the writer's own thread: no runtime owns it, so it takes a token of its own
                        saman::entry(|b| {
                            saman::recv_timeout(b, &saman::lock(&go_rx), Duration::from_secs(10))
                        })
                        .unwrap()
                        .expect("the test released the give-back");
                    })),
                    ..Hooks::default()
                };
                let (out_tx, out_rx) = mpsc::channel();
                let at = path.clone();
                let starter = saman::spawn_thread("urdr-test-start", move |b| {
                    let started = Writer::spawn_with_hooks(b, &at, opts(256), rule(), hooks);
                    saman::delivered(out_tx.send(started), "the test's start");
                })
                .unwrap();
                // the give-back began (the hook ran inside it) ...
                saman::recv_timeout(b2, &in_rx, Duration::from_secs(10))
                    .expect("the start gave space back");
                // ... and the start has not handed out its store: no handle yet, while the file is still unvacuumed
                assert!(
                    matches!(
                        saman::recv_timeout(b2, &out_rx, Duration::from_millis(300)),
                        Err(mpsc::RecvTimeoutError::Timeout)
                    ),
                    "the start returned its handle while it was still giving space back"
                );
                go_tx.send(()).unwrap();
                let (w, h) = saman::recv_timeout(b2, &out_rx, Duration::from_secs(10))
                    .expect("the start ended after the give-back")
                    .unwrap();
                saman::join(b2, starter).unwrap();
                // when the handle is there the give-back is done, and the status says what it did
                assert_eq!(count(&path, "pragma freelist_count"), 0);
                let gave = h
                    .status()
                    .gave_back
                    .expect("the status names the give-back");
                assert!(gave.bytes > 0, "{gave:?}");
                // the file shrinks in its own file once the writer's close has checkpointed the VACUUM's pages
                stop(w).await;
                assert!(eitri::fs::metadata_async(&path).await.unwrap().len() < big);
            })
        })
        .unwrap();
    }

    /// A start with nothing to give back says so: no give-back in the status.
    #[test]
    fn a_start_with_few_free_pages_has_no_give_back_in_its_status() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir().unwrap();
                let (w, h, _) = spawn_at(b, &dir, opts(256), Hooks::default());
                assert_eq!(h.status().gave_back, None);
                stop(w).await;
            })
        })
        .unwrap();
    }

    /// A file with few free pages is left as it is at the start.
    #[test]
    fn a_start_leaves_a_file_with_few_free_pages() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir().unwrap();
                let (path, big, free) = file_with_free_pages(b, &dir).await;
                let (w, _h, _) = spawn_at(b, &dir, opts(256), Hooks::default());
                stop(w).await;
                assert_eq!(count(&path, "pragma freelist_count"), free);
                assert_eq!(eitri::fs::metadata_async(&path).await.unwrap().len(), big);
            })
        })
        .unwrap();
    }

    #[test]
    fn failed_open_is_not_retried() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir().unwrap();
                let calls = Arc::new(AtomicUsize::new(0));
                let c = calls.clone();
                let rule: OpenRule =
                    Arc::new(move |_: &saman::Blocking, _: &mut Connection, _: &Path| {
                        c.fetch_add(1, Ordering::SeqCst);
                        OpenOutcome::Failed("the migration failed: disk full".into())
                    });
                let (w, h) = Writer::spawn(b, dir.path().join("work.db"), opts(256), rule).unwrap();
                let e = h.write(meta(), put(1)).await;
                assert_eq!(
                    e,
                    Err(WriteError::NotReady(
                        "the migration failed: disk full".into()
                    ))
                );
                for _ in 0..3 {
                    assert!(matches!(
                        h.write(meta(), put(1)).await,
                        Err(WriteError::NotReady(_))
                    ));
                }
                assert_eq!(calls.load(Ordering::SeqCst), 1, "Failed is never re-tried");
                assert_eq!(
                    h.state(),
                    crate::StoreState::Ended(crate::state::End::Failed(
                        "the migration failed: disk full".into()
                    ))
                );
                assert!(matches!(h.checkpoint().await, Err(WriteError::NotReady(_))));
                assert_eq!(h.status().schema, 0);
                stop(w).await;
            })
        })
        .unwrap();
    }

    #[test]
    fn not_ready_is_retried_at_each_group() {
        saman::entry(|b2| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir().unwrap();
                let calls = Arc::new(AtomicUsize::new(0));
                let c = calls.clone();
                let inner = rule();
                let rule: OpenRule = Arc::new(
                    move |b: &saman::Blocking, conn: &mut Connection, p: &Path| {
                        if c.fetch_add(1, Ordering::SeqCst) < 2 {
                            OpenOutcome::NotReady("not yet".into())
                        } else {
                            inner(b, conn, p)
                        }
                    },
                );
                let (w, h) =
                    Writer::spawn(b2, dir.path().join("work.db"), opts(256), rule).unwrap();
                // the open ran the rule once; each group while not ready runs it again
                assert_eq!(
                    h.state(),
                    crate::StoreState::NotReady(crate::state::NotReady::Refused("not yet".into()))
                );
                assert_eq!(
                    h.write(meta(), put(1)).await,
                    Err(WriteError::NotReady("not yet".into()))
                );
                assert_eq!(calls.load(Ordering::SeqCst), 2);
                assert_eq!(h.write(meta(), put(1)).await.unwrap().value, 1);
                assert_eq!(h.state(), crate::StoreState::Ready);
                assert_eq!(h.status().schema, 7);
                assert_eq!(calls.load(Ordering::SeqCst), 3);
                // Ready and unchanged: a group runs no rule.
                assert_eq!(h.write(meta(), put(2)).await.unwrap().value, 2);
                assert_eq!(calls.load(Ordering::SeqCst), 3);
                stop(w).await;
            })
        })
        .unwrap();
    }

    /// Dropping the writer stops its thread even while a handle lives: the handle's writes then fail as closed.
    #[test]
    fn dropping_the_writer_closes_it_for_the_handles() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir().unwrap();
                let (w, h, _path) = spawn_at(b, &dir, opts(256), Hooks::default());
                h.write(meta(), put(1)).await.unwrap();
                drop(w);
                let e = h.write(meta(), put(2)).await;
                assert!(matches!(e, Err(WriteError::Closed)), "{e:?}");
            })
        })
        .unwrap();
    }

    /// The options of the hub's own writer: with a bus, so a write that changed nothing is no version.
    fn with_bus() -> WriterOpts {
        WriterOpts {
            bus: Some(straumr::Bus::new(Default::default())),
            ..opts(256)
        }
    }

    /// The bytes of the write-ahead log of the file at PATH.
    async fn log_bytes(path: &Path) -> u64 {
        eitri::fs::metadata_async(&path.with_file_name("work.db-wal"))
            .await
            .unwrap()
            .len()
    }

    /// A write that changes nothing, a post that changes nothing, a refused write and a repeat of a keyed one leave the
    /// file as it was: no `COMMIT`, no byte in the log (an idle hub that asked such writes wrote 8 KB for each, and the
    /// folder watch woke it to ask again). A keyed write that changed nothing keeps its row, so it is committed.
    #[test]
    fn writes_that_change_nothing_commit_nothing() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir().unwrap();
                let (w, h, path) = spawn_at(b, &dir, with_bus(), Hooks::default());
                h.write(meta(), put(1)).await.unwrap();
                let nothing = |_: &mut Tx<'_>| Ok::<_, WriteError>(0);
                let first = h.write(keyed("agent:s1", "k"), nothing).await.unwrap();
                assert_eq!(count(&path, "select count(*) from tx"), 2, "its own row");
                let (before, bytes) = (h.status(), log_bytes(&path).await);
                assert_eq!(before.batches, 2, "the keyed write is a commit");

                let none = h.write(meta(), nothing).await.unwrap();
                assert_eq!(none.tx, first.tx, "the answer names the head");
                h.post(meta(), |_: &mut Tx<'_>| Ok(())).unwrap();
                let refused = h
                    .write(meta(), |tx: &mut Tx<'_>| {
                        tx.sql()
                            .execute("insert into t (v, tx) values (9, ?1)", [tx.id()])?;
                        Err::<i64, _>(WriteError::Refused("not now".into()))
                    })
                    .await;
                assert!(refused.is_err());
                let again = h.write(keyed("agent:s1", "k"), put(5)).await.unwrap();
                assert!(again.replayed);
                assert_eq!((again.tx, again.value), (first.tx, 0), "the first answer");
                assert!(h.open_again().await);

                let after = h.status();
                assert_eq!(after.replays, 1, "a repeat is counted with no commit");
                assert_eq!(
                    WriterStatus {
                        replays: before.replays,
                        ..after
                    },
                    before,
                    "no batch, no write, and the last commit's time stays"
                );
                assert_eq!(log_bytes(&path).await, bytes, "no byte in the log");
                assert_eq!(values(&path), vec![1]);
                assert!(
                    saman::lock(&h.shared.notes).is_empty(),
                    "the notes of the rolled-back groups are gone"
                );
                stop(w).await;
            })
        })
        .unwrap();
    }

    /// One real write with writes that change nothing on both sides is one commit; the same empty writes alone are none.
    #[test]
    fn empty_writes_beside_a_real_one_commit_once_with_it() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir().unwrap();
                let (g, hooks, at_commit, release) = gate();
                let (w, h, path) = spawn_at(b, &dir, with_bus(), hooks);
                h.post(meta(), |tx: &mut Tx<'_>| put(0)(tx).map(drop))
                    .unwrap();
                reached(at_commit).await;
                h.post(meta(), |_: &mut Tx<'_>| Ok(())).unwrap();
                h.post(meta(), |tx: &mut Tx<'_>| put(1)(tx).map(drop))
                    .unwrap();
                h.post(meta(), |_: &mut Tx<'_>| Ok(())).unwrap();
                release.send(()).unwrap();
                h.store.acks().wait_for(|a| *a == 4).await.unwrap();
                h.write(meta(), |_: &mut Tx<'_>| Ok(())).await.unwrap();
                assert_eq!(
                    *saman::lock(&g.sizes),
                    vec![1, 3],
                    "the empty write alone reaches no COMMIT"
                );
                assert_eq!((h.status().batches, h.status().writes), (2, 2));
                assert_eq!(values(&path), vec![0, 1]);
                stop(w).await;
            })
        })
        .unwrap();
    }

    /// Another connection of the file at PATH, as another process has one.
    fn other(path: &Path) -> Connection {
        let c = Connection::open(path).unwrap();
        c.busy_timeout(Duration::from_secs(30)).unwrap();
        c
    }

    /// The look says "moved" once for each new version, whoever made it: this store (a post, which tells nobody, too),
    /// another process, another file at the path. It says so never for a write that changed nothing, nor for itself.
    #[test]
    fn the_look_sees_each_new_version_once_and_no_write_that_changed_nothing() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir().unwrap();
                let (w, h, path) = spawn_at(b, &dir, with_bus(), Hooks::default());
                h.write(meta(), put(1)).await.unwrap();
                assert!(h.moved().await, "the first look");
                assert!(!h.moved().await, "nothing since, the look itself included");
                h.write(meta(), |_: &mut Tx<'_>| Ok(())).await.unwrap();
                assert!(!h.moved().await, "a write that changed nothing");

                h.post(meta(), |tx: &mut Tx<'_>| put(2)(tx).map(drop))
                    .unwrap();
                h.store.acks().wait_for(|a| *a == 6).await.unwrap();
                assert!(h.moved().await, "a post of this store");
                assert!(!h.moved().await);
                let texts = h.texts_watch();
                assert_eq!(*texts.borrow(), 0, "this store put no text");

                let c = other(&path);
                c.execute("insert into t (v, tx) values (3, 0)", [])
                    .unwrap();
                assert!(h.moved().await, "another connection's commit");
                assert!(!h.moved().await);
                assert_eq!(*texts.borrow(), 1, "it may have put a text, said once");

                // one of each, in either order
                h.write(meta(), put(4)).await.unwrap();
                c.execute("insert into t (v, tx) values (5, 0)", [])
                    .unwrap();
                assert!(h.moved().await);
                c.execute("insert into t (v, tx) values (6, 0)", [])
                    .unwrap();
                h.write(meta(), put(7)).await.unwrap();
                assert!(h.moved().await);
                assert!(!h.moved().await);
                drop(c);

                for suffix in ["", "-wal", "-shm"] {
                    let from = dir.path().join(format!("work.db{suffix}"));
                    if eitri::fs::present_async(&from).await {
                        eitri::rename_file_async(
                            &from,
                            &dir.path().join(format!("old.db{suffix}")),
                        )
                        .await
                        .unwrap();
                    }
                }
                assert!(h.moved().await, "another file at the path");
                stop(w).await;
            })
        })
        .unwrap();
    }

    /// Another process's commit whose bytes are in the log and whose lock is still held: the folder's word can come at
    /// that moment, and no other word comes after it. The look waits for the lock, so it sees the commit; also when the
    /// wait for the lock ends with "busy", and also when this store writes at the same time.
    #[test]
    fn a_commit_of_another_process_in_flight_at_the_look_is_not_lost() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir().unwrap();
                let (w, h, path) = spawn_at(b, &dir, with_bus(), Hooks::default());
                h.write(meta(), put(1)).await.unwrap();
                h.moved().await;
                // each wait for the lock ends at once: the store answers "busy", and the look looks again
                h.store
                    .write(|c| {
                        c.busy_timeout(Duration::ZERO)?;
                        Ok(())
                    })
                    .await
                    .unwrap();
                h.moved().await;

                let c = other(&path);
                c.execute_batch("begin immediate; insert into t (v, tx) values (2, 0)")
                    .unwrap();
                let look = saman::spawn("urdr-test", {
                    let h = h.clone();
                    async move { h.moved().await }
                });
                settle().await;
                // this store's own write at the same moment is refused, behind the look in the queue: the look was
                // answered "busy" at least once
                let mine = h.write(meta(), put(3)).await;
                assert!(matches!(mine, Err(WriteError::Retryable(_))), "{mine:?}");
                assert!(!look.is_finished(), "the look waits for the lock");
                c.execute_batch("commit").unwrap();
                assert!(look.await.unwrap(), "the other process's commit");
                assert!(!h.moved().await, "said once");
                stop(w).await;
            })
        })
        .unwrap();
    }

    /// What a watch on the folder DIR heard while F ran: the names of the files that changed. A folder of the test's own,
    /// made after F, ends the list (the words of one folder come in their order).
    async fn heard_while(
        dir: &tempfile::TempDir,
        f: impl std::future::Future<Output = ()>,
    ) -> Vec<String> {
        let spec = eitri::watch::Spec {
            path: dir.path().to_path_buf(),
            kinds: eitri::watch::Kinds::CHANGES,
            recursive: false,
        };
        let (watch, rx) = eitri::watch::watch(spec).unwrap();
        f.await;
        let last = dir.path().join("the-test-ends-here");
        saman::spawn_blocking("urdr-test", move |b| {
            // a folder: one word, where a file's atomic write would say its temporary name first
            eitri::fs::create_dir(b, &last).unwrap();
            let mut heard = Vec::new();
            loop {
                let ev = saman::recv_timeout(b, &rx, Duration::from_secs(30))
                    .expect("the test's own file is heard");
                if ev.path == last {
                    drop(watch);
                    // the next call makes it again
                    eitri::fs::remove_dir(b, &last).unwrap();
                    return heard;
                }
                heard.push(ev.path.file_name().unwrap().to_string_lossy().into_owned());
            }
        })
        .await
        .unwrap()
    }

    /// The look, and a write that changes nothing, leave no word in the file's folder (the write lock and the read mark are
    /// locks on the shared memory, no write of a file), so the watch that asks for the look is not woken by it. A real
    /// write does.
    #[test]
    fn a_look_raises_no_word_in_the_folder_it_answers_for() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir().unwrap();
                let (w, h, _path) = spawn_at(b, &dir, with_bus(), Hooks::default());
                h.write(meta(), put(1)).await.unwrap();
                let quiet = heard_while(&dir, async {
                    h.moved().await;
                    h.moved().await;
                    h.write(meta(), |_: &mut Tx<'_>| Ok(())).await.unwrap();
                    assert!(h.open_again().await);
                })
                .await;
                assert!(quiet.is_empty(), "{quiet:?}");
                // the log starts anew after a checkpoint that emptied it: the look writes none of it
                h.checkpoint().await.unwrap();
                let quiet = heard_while(&dir, async {
                    h.moved().await;
                })
                .await;
                assert!(quiet.is_empty(), "{quiet:?}");
                let real = heard_while(&dir, async {
                    h.write(meta(), put(2)).await.unwrap();
                })
                .await;
                assert!(real.iter().any(|n| n == "work.db-wal"), "{real:?}");
                stop(w).await;
            })
        })
        .unwrap();
    }

    /// A look flushed nothing, so it is no evidence of the disk's speed: a store under pressure stays so, and its reading is
    /// not renewed, however often the hub looks. A real commit is the evidence that ends it.
    #[cfg(feature = "test-hooks")]
    #[test]
    fn a_look_leaves_the_pressures_reading_as_it_is() {
        use crate::pressure::{Event, Limits, Pressure};
        saman::entry(|b| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir().unwrap();
                let (w, h, _path) = spawn_at(b, &dir, with_bus(), Hooks::default());
                h.write(meta(), put(1)).await.unwrap();
                // one commit ends the pressure, whatever time it takes on the machine of the test
                let limits = Limits {
                    commit_slow: Duration::from_secs(3600),
                    commit_stall: Duration::from_secs(3600),
                    calm: 1,
                    ..Limits::DEFAULT
                };
                h.store.observe(Event::JudgeBy(limits)).await.unwrap();
                h.store.observe(Event::Depth(usize::MAX)).await.unwrap();
                // an event is taken after its answer: the next request of the owner's thread comes after it
                h.store.clone().on_owner().read(|_| Ok(())).await.unwrap();
                let before = h.store.own_pressure();
                assert!(
                    matches!(before.pressure, Pressure::Saturated { .. }),
                    "{before:?}"
                );
                h.moved().await;
                h.moved().await;
                assert_eq!(h.store.own_pressure(), before, "a look is no commit");
                h.write(meta(), put(2)).await.unwrap();
                assert_eq!(h.store.own_pressure().pressure, Pressure::Normal);
                stop(w).await;
            })
        })
        .unwrap();
    }

    /// The hub's stop cancels the task that looks. A look that waits for another process's lock, again and again, ends at
    /// once with it, while the lock is still held, and so does the store.
    #[test]
    fn a_look_that_waits_for_another_process_ends_when_its_task_is_stopped() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir().unwrap();
                let (w, h, path) = spawn_at(b, &dir, with_bus(), Hooks::default());
                h.write(meta(), put(1)).await.unwrap();
                h.store
                    .write(|c| {
                        c.busy_timeout(Duration::ZERO)?;
                        Ok(())
                    })
                    .await
                    .unwrap();
                let c = other(&path);
                c.execute_batch("begin immediate; insert into t (v, tx) values (2, 0)")
                    .unwrap();
                let look = saman::spawn("urdr-test", {
                    let h = h.clone();
                    async move { h.moved().await }
                });
                settle().await;
                let mine = h.write(meta(), put(3)).await;
                assert!(matches!(mine, Err(WriteError::Retryable(_))), "{mine:?}");
                assert!(!look.is_finished(), "the look waits for the lock");
                look.abort();
                let end = format!("{:?}", look.await.unwrap_err());
                assert!(end.contains("Cancelled"), "{end}");
                stop(w).await;
                c.execute_batch("commit").unwrap();
                assert_eq!(values(&path), vec![1, 2]);
            })
        })
        .unwrap();
    }

    #[test]
    fn a_replaced_file_is_opened_again_at_the_next_group() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir().unwrap();
                let (w, h, path) = spawn_at(b, &dir, opts(256), Hooks::default());
                h.write(meta(), put(1)).await.unwrap();
                // Moved aside together, as `restore-pre7` does: a WAL never meets another file's database.
                for suffix in ["", "-wal", "-shm"] {
                    // a suffix with no file (no -wal after a checkpoint) is not an error here
                    if eitri::fs::present_async(&dir.path().join(format!("work.db{suffix}"))).await
                    {
                        eitri::rename_file_async(
                            &dir.path().join(format!("work.db{suffix}")),
                            &dir.path().join(format!("old.db{suffix}")),
                        )
                        .await
                        .unwrap();
                    }
                }
                // the group that sees the new file is refused (its write was meant for the old one), and opens it
                assert!(matches!(
                    h.write(meta(), put(9)).await,
                    Err(WriteError::Retryable(_))
                ));
                assert_eq!(h.state(), crate::StoreState::Ready);
                h.write(meta(), put(2)).await.unwrap();
                assert_eq!(
                    values(&path),
                    vec![2],
                    "the new file at the path is written"
                );
                stop(w).await;
            })
        })
        .unwrap();
    }

    /// work.db's store is a store of the hub's kind: a member of the disks it is given (another store's saturated disk is
    /// its pressure too), with a sync thread of its own (a scrub is a checkpoint of that thread, counted there).
    #[test]
    fn work_db_has_a_sync_thread_and_is_a_disks_member() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir().unwrap();
                let disks = crate::disk::Disks::default();
                let o = WriterOpts {
                    disks: Some(disks.clone()),
                    ..opts(256)
                };
                let (w, h, _path) = spawn_at(b, &dir, o, Hooks::default());
                let other = disks.join(b, dir.path(), "test/other.db").unwrap();
                other.report(
                    stund::Instant::now(),
                    Some((2, crate::pressure::PressureWhy::BackgroundFull)),
                );
                assert!(
                    matches!(
                        h.pressure_watch().borrow().pressure,
                        crate::pressure::Pressure::Saturated { .. }
                    ),
                    "work.db's store hears its disk"
                );
                h.write(meta(), put(1)).await.unwrap();
                let before = h.checkpoints();
                assert!(h.checkpoint().await.unwrap().wal_truncated);
                assert!(
                    h.checkpoints() > before,
                    "the scrub ran on the store's sync thread"
                );
                stop(w).await;
            })
        })
        .unwrap();
    }

    #[test]
    fn a_stopped_writer_answers_closed() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir().unwrap();
                let (w, h, _path) = spawn_at(b, &dir, opts(256), Hooks::default());
                stop(w).await;
                assert_eq!(h.write(meta(), put(1)).await, Err(WriteError::Closed));
                assert_eq!(h.checkpoint().await, Err(WriteError::Closed));
            })
        })
        .unwrap();
    }

    /// xorshift64: the random cases without a dependency.
    fn next(state: &mut u64) -> u64 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        *state
    }

    /// A write that only changes a table WITHOUT ROWID (the update hook reports none of them) or a bookkeeping table is a
    /// write: it is committed and kept, never rolled back as "no row changed" (the entity vectors of work.db were lost so,
    /// and the answer was Ok). A write that changes nothing keeps no version.
    #[test]
    fn a_write_that_changes_only_a_table_without_rowid_is_committed() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir().unwrap();
                let mut o = opts(256);
                o.bus = Some(straumr::Bus::new(Default::default()));
                let (w, h, path) = spawn_at(b, &dir, o, Hooks::default());
                h.write(meta(), |tx: &mut Tx<'_>| {
                    tx.sql().execute_batch(
                        "create table plain (n integer primary key, v text) without rowid",
                    )?;
                    tx.sql()
                        .execute("insert into t (v, tx) values (0, ?1)", [tx.id()])?;
                    Ok(())
                })
                .await
                .unwrap();
                let before = count(&path, "select count(*) from tx");
                let written = h
                    .write(meta(), |tx: &mut Tx<'_>| {
                        tx.sql()
                            .execute("insert into plain (n, v) values (1, 'a')", [])?;
                        // a bookkeeping table too (its rows are not named on the bus)
                        tx.sql().execute(
                            "insert into entity_hist (n, ver, tx_from, tx_to) values (1, 1, 1, 1)",
                            [],
                        )?;
                        // and link_stat, a table WITHOUT ROWID of the graph
                        tx.sql().execute(
                            "insert into link_stat (src, kind, dst, count, first_tx, last_tx) values (1, 'k', 2, 1, 1, 1)",
                            [],
                        )?;
                        Ok(())
                    })
                    .await
                    .unwrap();
                assert_eq!(count(&path, "select count(*) from link_stat"), 1);
                assert_eq!(count(&path, "select count(*) from plain"), 1);
                assert_eq!(count(&path, "select count(*) from entity_hist"), 1);
                assert_eq!(count(&path, "select count(*) from tx"), before + 1);
                assert_eq!(written.tx, before + 1, "its own version");
                // a write that changes no row: no version
                let nothing = h.write(meta(), |_tx: &mut Tx<'_>| Ok(())).await.unwrap();
                assert_eq!(count(&path, "select count(*) from tx"), before + 1);
                assert_eq!(nothing.tx, before + 1, "the head");
                stop(w).await;
            })
        })
        .unwrap();
    }

    #[test]
    fn random_batches_commit_exactly_the_ok_requests() {
        saman::entry(|b| {
            saman::block_on_current(async {
                for seed in 1..=24u64 {
                    let dir = tempfile::tempdir().unwrap();
                    let (w, h, path) = spawn_at(b, &dir, opts(8), Hooks::default());
                    let mut rng = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
                    let n = 1 + next(&mut rng) % 40;
                    let mut ok = Vec::new();
                    let mut writes = Vec::new();
                    for v in 0..n as i64 {
                        let kind = next(&mut rng) % 3;
                        if kind == 0 {
                            ok.push(v);
                        }
                        let h = h.clone();
                        writes.push((
                            kind,
                            saman::spawn("urdr-test", async move {
                                h.write(meta(), move |tx: &mut Tx<'_>| {
                                    tx.sql().execute(
                                        "insert into t (v, tx) values (?1, ?2)",
                                        params![v, tx.id()],
                                    )?;
                                    match kind {
                                        0 => Ok(v),
                                        1 => Err(WriteError::Refused("refused".into())),
                                        _ => panic!("random panic"),
                                    }
                                })
                                .await
                            }),
                        ));
                        if next(&mut rng).is_multiple_of(4) {
                            tokio::task::yield_now().await;
                        }
                    }
                    for (kind, j) in writes {
                        assert_eq!(j.await.unwrap().is_ok(), kind == 0, "seed {seed}");
                    }
                    assert_eq!(values(&path), ok, "seed {seed}");
                    assert_eq!(
                        count(&path, "select count(*) from tx") as usize,
                        ok.len(),
                        "seed {seed}: one tx row per ok request"
                    );
                    assert_eq!(
                        count(
                            &path,
                            "select count(distinct t.tx) from t join tx on tx.id = t.tx"
                        ) as usize,
                        ok.len(),
                        "seed {seed}"
                    );
                    stop(w).await;
                }
            })
        })
        .unwrap();
    }
}

/// `kill_between_commit_and_answer`: the test binary re-executes itself as a child that commits a keyed write and is
/// `SIGKILL`ed after `COMMIT`, before it answers; the parent repeats the same `(actor, req)` and gets the first answer.
#[cfg(test)]
mod crash {
    use super::tests::{keyed, opts, rule, stop};
    use super::*;
    use draugr::Spec;
    use std::os::unix::process::ExitStatusExt;
    use std::time::Duration;

    /// SPEC's program with ARGS, no stdin, in a session of its own (`draugr::run`).
    fn spec(
        program: impl Into<PathBuf>,
        args: &[&str],
        env: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    ) -> Spec {
        Spec {
            program: program.into(),
            args: args.iter().map(std::ffi::OsString::from).collect(),
            env,
            cwd: None,
            stdin_null: true,
            pass_fds: Vec::new(),
            new_session: true,
        }
    }

    const CHILD: &str = "URDR_WRITER_CRASH_CHILD";
    const NAME: &str = "graph::writer::crash::kill_between_commit_and_answer";

    /// Rows of `t`, through a read-write connection: the killed child's WAL may need recovery, which a read-only
    /// connection cannot run.
    fn count(path: &Path) -> i64 {
        Connection::open(path)
            .unwrap()
            .query_row("select count(*) from t", [], |r| r.get(0))
            .unwrap()
    }

    fn first(tx: &mut Tx<'_>, text: &str) -> Result<String, WriteError> {
        tx.sql()
            .execute("insert into t (v, tx) values (1, ?1)", [tx.id()])?;
        Ok(text.to_string())
    }

    #[test]
    fn kill_between_commit_and_answer() {
        saman::entry(|b| {
            if let Some(dir) = stig::var_os(CHILD) {
                // the child: one keyed write; the after-COMMIT hook kills this process before any answer is sent
                saman::block_on_current(async {
                    let hooks = Hooks {
                        after_commit: Some(Arc::new(|| {
                            // the store's own thread: no runtime owns it, so it takes a token of its own
                            let killed = saman::entry(|b| {
                                draugr::run(
                                    b,
                                    spec(
                                        "/bin/sh",
                                        &["-c", &format!("kill -KILL {}", std::process::id())],
                                        Vec::new(),
                                    ),
                                    Duration::from_secs(30),
                                )
                            });
                            drop(killed);
                            // Not killed: exit plainly, so the parent's signal check fails instead of hanging.
                            std::process::exit(3);
                        })),
                        ..Hooks::default()
                    };
                    let (_w, h) = Writer::spawn_with_hooks(
                        b,
                        PathBuf::from(dir).join("work.db"),
                        opts(256),
                        rule(),
                        hooks,
                    )
                    .unwrap();
                    // never answered: the hook ends this process first
                    drop(
                        h.write(keyed("agent:s1", "r-1"), |tx: &mut Tx<'_>| {
                            first(tx, "first")
                        })
                        .await,
                    );
                });
                std::process::exit(4)
            }
            let dir = tempfile::tempdir().unwrap();
            let status = draugr::run(
                b,
                spec(
                    std::env::current_exe().unwrap(),
                    &[NAME, "--exact", "--test-threads=1"],
                    vec![(CHILD.into(), dir.path().into())],
                ),
                Duration::from_secs(120),
            )
            .unwrap()
            .status;
            assert_eq!(
                status.signal(),
                Some(9),
                "the child is killed after COMMIT, before it answers ({status:?})"
            );
            let path = dir.path().join("work.db");
            assert_eq!(count(&path), 1, "the write committed");
            saman::block_on_current(async {
                let (w, h) = Writer::spawn(b, &path, opts(256), rule()).unwrap();
                let again = h
                    .write(keyed("agent:s1", "r-1"), |tx: &mut Tx<'_>| {
                        first(tx, "second")
                    })
                    .await
                    .unwrap();
                assert!(again.replayed);
                assert_eq!(again.value, "first");
                stop(w).await;
            });
            assert_eq!(count(&path), 1, "the repeat wrote nothing");
        })
        .unwrap();
    }
}
