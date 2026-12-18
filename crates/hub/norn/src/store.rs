//! The coordination store over the graph writer (docs/develop/coordination.md, "The writer").
//!
//! [`CoordDb`] is a thin wrapper over [`urdr::graph::WriterHandle`]: every write is one request of the graph writer,
//! so it runs on the writer thread in its own savepoint after its `tx` row (the author comes from the caller's
//! [`TxMeta`], never from an argument), and is answered after `COMMIT`.  The writer's opening rule
//! ([`crate::schema::open_rule`]) makes a missing `work.db` whole (a file of another schema is deleted first); while it
//! has not, a write answers the rule's text ([`CoordError::NotReady`]).  The hub hands its writer to
//! [`CoordDb::with_graph`]; [`CoordDb::spawn`] starts one of its own on a path (tests).
//!
//! Reads run on a read-only connection of their own ([`CoordDb::read`]); the hub's 2 s schema tick calls
//! [`CoordDb::tick`], which opens it when it is not open and opens it again when the file at the path is another file
//! than the one opened (a removed and re-made `work.db`).  A read or write that finds the store not open runs the
//! writer's tick (and the read connection's open) once itself first, so a work.db made or migrated between two ticks
//! is used at once.

use std::fmt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use urdr::graph::{OpenOutcome, PostError, Writer, WriterHandle, WriterOpts};
use urdr::graph::{TxMeta, WriteError};
use urdr::{Handle, Mode, Store, StoreSpec};

/// The schema the store writes.
pub const SCHEMA: u32 = crate::schema::SCHEMA;

/// What a read closure sees: the connection (read-only).
pub type Tx = urdr::Connection;

/// What a write closure sees: the writer's transaction, inside its request's savepoint (committed on `Ok`, rolled
/// back on `Err`).  Its SQL runs through [`urdr::graph::Tx::sql`].
pub use urdr::graph::Tx as WTx;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoordError {
    /// The store is not open, with the text that says why: the graph writer's opening rule's text (a busy file, a
    /// schema below 6, a failed migration's reason).
    NotReady(String),
    /// Another writer held the database past the busy timeout, or a batch's `COMMIT` failed (retry).
    Busy,
    /// The request is refused (a writer's own rule), with its text.
    Refused(String),
    /// SQLite or the store thread failed.
    Sql(String),
}

impl fmt::Display for CoordError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CoordError::NotReady(text) => f.write_str(text),
            CoordError::Busy => write!(f, "work.db is busy"),
            CoordError::Refused(text) => f.write_str(text),
            CoordError::Sql(text) => write!(f, "sql: {text}"),
        }
    }
}

impl std::error::Error for CoordError {}

impl From<urdr::Error> for CoordError {
    fn from(e: urdr::Error) -> Self {
        if urdr::is_busy(&e) {
            CoordError::Busy
        } else {
            CoordError::Sql(e.to_string())
        }
    }
}

impl From<urdr::SqliteError> for CoordError {
    fn from(e: urdr::SqliteError) -> Self {
        urdr::Error::Sqlite(e).into()
    }
}

impl From<WriteError> for CoordError {
    fn from(e: WriteError) -> Self {
        match e {
            WriteError::Refused(text) => CoordError::Refused(text),
            WriteError::Conflict(v) => CoordError::Refused(format!("conflict: {v}")),
            WriteError::Retryable(_) => CoordError::Busy,
            WriteError::NotReady(text) => CoordError::NotReady(text),
            WriteError::Closed => CoordError::Sql("the store is closed".into()),
            WriteError::Sql(text) => CoordError::Sql(text),
        }
    }
}

fn file_id(b: &saman::Blocking, path: &Path) -> Option<(u64, u64)> {
    eitri::fs::metadata(b, path)
        .ok()
        .map(|m| (m.dev(), m.ino()))
}

/// The read connection.
struct Open {
    /// `(dev, inode)` of the file when it was opened; `None` while not open.
    id: Option<(u64, u64)>,
    /// Owns the thread: [`Open::end`] asks it to end and joins it (a drop only reports and does not join).
    store: Option<Store>,
    handle: Option<Handle>,
}

impl Open {
    /// The connection ends: its handle is let go, its thread is asked to end and joined, and the file is closed. Blocking.
    fn end(mut self) {
        drop(self.handle.take());
        if let Some(store) = self.store.take() {
            store.shutdown();
        }
    }
}

#[cfg(test)]
fn open(b: &saman::Blocking, path: &Path) -> Open {
    open_on(b, path, &urdr::disk::Disks::default())
}

/// [`open`] with the read connection's store on DISKS (the hub's).
fn open_on(b: &saman::Blocking, path: &Path, disks: &urdr::disk::Disks) -> Open {
    let id = file_id(b, path);
    let ro = StoreSpec {
        path: path.to_path_buf(),
        mode: Mode::ReadOnly,
        schema: None,
    };
    match Store::spawn_on(b, ro, disks) {
        Ok((store, handle)) => Open {
            id,
            store: Some(store),
            handle: Some(handle),
        },
        Err(_) => Open {
            id: None,
            store: None,
            handle: None,
        },
    }
}

/// The coordination store: cheap to clone.
#[derive(Clone)]
pub struct CoordDb {
    path: Arc<PathBuf>,
    state: Arc<Mutex<Open>>,
    /// The graph writer: it makes or migrates the file (its rule's answer is the not-ready text) and runs every write.
    graph: WriterHandle,
    /// The writer [`CoordDb::spawn`] started (its thread stops with the last clone).
    _owner: Option<Arc<Writer>>,
    /// The disks the read connection's store joins each time it is opened (the hub's; a private one for a test's).
    disks: urdr::disk::Disks,
}

impl CoordDb {
    /// A store with a graph writer of its own on `path` (the hub uses [`with_graph`](Self::with_graph)): the file is
    /// made whole by the writer's opening rule, which has run when the first request is served.  For tests.
    pub fn spawn(b: &saman::Blocking, path: impl Into<PathBuf>) -> CoordDb {
        CoordDb::spawn_with(b, path, WriterOpts::default())
    }

    /// [`CoordDb::spawn`] with OPTS for the writer (a test's front gives it the hub's bus, so that the writes are
    /// published as the hub's are); the guard and `synchronous` are this store's.
    pub fn spawn_with(b: &saman::Blocking, path: impl Into<PathBuf>, opts: WriterOpts) -> CoordDb {
        let path = path.into();
        let mut guard = urdr::graph::guard::Guard::default();
        crate::grants::register(&mut guard);
        let (writer, handle) = Writer::spawn(
            b,
            &path,
            WriterOpts {
                guard: Arc::new(guard),
                ..opts
            },
            crate::schema::open_rule(b, &path),
        )
        .expect("the writer thread starts");
        let mut db = CoordDb::with_graph(b, handle);
        db._owner = Some(Arc::new(writer));
        db
    }

    /// The hub's store on the graph writer's file: writes go through WRITER; reads through a connection of this
    /// store.  Opens the read connection once now (blocking).
    pub fn with_graph(b: &saman::Blocking, writer: WriterHandle) -> CoordDb {
        CoordDb::with_graph_on(b, writer, &urdr::disk::Disks::default())
    }

    /// [`CoordDb::with_graph`] with the read connection's store on DISKS (the hub's).
    pub fn with_graph_on(
        b: &saman::Blocking,
        writer: WriterHandle,
        disks: &urdr::disk::Disks,
    ) -> CoordDb {
        let path = writer.path().to_path_buf();
        let state = open_on(b, &path, disks);
        CoordDb {
            path: Arc::new(path),
            state: Arc::new(Mutex::new(state)),
            graph: writer,
            _owner: None,
            disks: disks.clone(),
        }
    }

    /// The graph writer.
    pub fn graph_writer(&self) -> Option<&WriterHandle> {
        Some(&self.graph)
    }

    /// The hub's stop: the read connection's store thread is asked to end, and joined. Blocking. A read after it finds no
    /// connection (the tick opens one again, so this is only for the end of the hub).
    pub fn close_reader(&self) {
        let none = Open {
            id: None,
            store: None,
            handle: None,
        };
        let ended = std::mem::replace(&mut *saman::lock(&self.state), none);
        ended.end();
    }

    /// The hub's schema tick: open the read connection when not open; open it again when the file at the path
    /// changed (dev, inode).  Blocking for the length of an open: call it from a blocking context (the graph writer's
    /// own tick first).
    pub fn tick(&self, b: &saman::Blocking) {
        self.tick_with(b, |path| open_on(b, path, &self.disks));
    }

    /// [`tick`](Self::tick) with OPEN as the open of the read connection (a test holds it).
    fn tick_with(&self, b: &saman::Blocking, open: impl FnOnce(&Path) -> Open) {
        let now = file_id(b, &self.path);
        {
            let st = saman::lock(&self.state);
            if st.id.is_some() && st.id == now {
                return;
            }
        }
        // the open runs without the lock: every read looks at the state, and none waits for an open
        let fresh = open(&self.path);
        // the old connection ends after the lock is let go: its thread is asked to end and joined
        let old = std::mem::replace(&mut *saman::lock(&self.state), fresh);
        old.end();
    }

    /// Why the store is not open: the writer's rule says (a migration that failed or waits).
    fn closed(&self) -> CoordError {
        match self.graph.status().last_open {
            Some(OpenOutcome::NotReady(text) | OpenOutcome::Failed(text)) => {
                CoordError::NotReady(text)
            }
            Some(OpenOutcome::Ready { .. }) | None => {
                CoordError::NotReady("work.db is not open yet".into())
            }
        }
    }

    /// Whether the writer has opened the file.
    fn open_for(&self) -> bool {
        let s = self.graph.status();
        matches!(s.last_open, Some(OpenOutcome::Ready { .. })) && s.open
    }

    /// The store is open for FOR_WRITE, else the writer's tick (its opening rule again) and a look once more: a
    /// work.db made or migrated since the last tick is used at once, not at the next tick.  Every write and read goes
    /// through here, the front's methods and the coordination tools alike.
    async fn gate(&self) -> Result<(), CoordError> {
        if !self.open_for() {
            self.graph.tick().await;
        }
        if self.open_for() {
            return Ok(());
        }
        Err(self.closed())
    }

    async fn reader(&self) -> Result<Handle, CoordError> {
        self.gate().await?;
        let got = saman::lock(&self.state).handle.clone();
        if let Some(h) = got {
            return Ok(h);
        }
        let db = self.clone();
        if let Err(e) = saman::spawn_blocking("work-db-tick", move |b| db.tick(b)).await {
            tracing::warn!(error = %e, "the store's tick did not finish");
        }
        let got = saman::lock(&self.state).handle.clone();
        got.ok_or_else(|| CoordError::NotReady("work.db is not open yet".into()))
    }

    /// Run `f` in one request of the graph writer: its `tx` row first (from META), then `f` in its own savepoint,
    /// committed on `Ok` and rolled back on `Err`, answered after `COMMIT`.  A request with `meta.req` set whose key
    /// was answered before runs nothing and answers `Refused` ("already done"): a caller that replays a stored answer
    /// uses [`graph_writer`](Self::graph_writer) directly.
    pub async fn write<R: Send + 'static>(
        &self,
        meta: TxMeta,
        f: impl FnOnce(&mut WTx<'_>) -> Result<R, CoordError> + Send + 'static,
    ) -> Result<R, CoordError> {
        self.gate().await?;
        let slot: Arc<Mutex<Option<Result<R, CoordError>>>> = Arc::new(Mutex::new(None));
        let theirs = slot.clone();
        let out = self
            .graph
            .write(meta, move |tx| match f(tx) {
                Ok(v) => {
                    *saman::lock(&theirs) = Some(Ok(v));
                    Ok(())
                }
                Err(e) => {
                    let text = e.to_string();
                    *saman::lock(&theirs) = Some(Err(e));
                    Err(WriteError::Refused(text))
                }
            })
            .await;
        let theirs = saman::lock(&slot).take();
        match (out, theirs) {
            (_, Some(r)) => r,
            (Ok(_), None) => Err(CoordError::Refused(
                "this request was already done (its key was answered before)".into(),
            )),
            (Err(e), None) => Err(e.into()),
        }
    }

    /// Queue `f` as [`CoordDb::write`] would run it, for a record nobody waits for (an event of the hub's own): this
    /// returns at once, with the commit still to come, so a caller with a budget of its own never pays for the disk.
    /// `Busy` when the writer's queue is full (the post is dropped and counted: [`CoordDb::dropped_posts`]);
    /// `NotReady` when the store is not open (no tick is waited for). Nobody learns whether `f` committed.
    pub fn post(
        &self,
        meta: TxMeta,
        f: impl FnOnce(&mut WTx<'_>) -> Result<(), CoordError> + Send + 'static,
    ) -> Result<(), CoordError> {
        if !self.open_for() {
            return Err(self.closed());
        }
        self.graph
            .post(meta, move |tx| {
                f(tx).map_err(|e| WriteError::Refused(e.to_string()))
            })
            .map_err(|e| match e {
                PostError::Full => CoordError::Busy,
                PostError::Closed => CoordError::NotReady("the store is closed".into()),
            })
    }

    /// How many posts the writer's full queue refused since it started.
    pub fn dropped_posts(&self) -> u64 {
        self.graph.dropped_posts()
    }

    /// Run `f` on the read connection's thread, outside a transaction.
    pub async fn read<R: Send + 'static>(
        &self,
        f: impl FnOnce(&Tx) -> Result<R, CoordError> + Send + 'static,
    ) -> Result<R, CoordError> {
        let handle = self.reader().await?;
        run(f, handle).await
    }

    /// A checked copy of the file at DEST: urdr's one backup (`urdr::graph::backup::vacuum_into`, through `DEST.tmp`,
    /// an integrity check, then the rename; the folder 0700, the copy 0600). The copy runs on a read connection of its
    /// own, so no write waits for it.
    pub async fn backup(&self, dest: PathBuf) -> urdr::graph::backup::Report {
        let pool = urdr::graph::ReadPool::open(PathBuf::clone(&self.path), 1);
        urdr::graph::backup::vacuum_into(&pool, dest).await
    }
}

/// Carry `f`'s own error out of urdr (which knows only its own): urdr rolls back on `Aborted`, the error waits in a
/// slot.
async fn run<R: Send + 'static>(
    f: impl FnOnce(&Tx) -> Result<R, CoordError> + Send + 'static,
    handle: Handle,
) -> Result<R, CoordError> {
    let slot: Arc<Mutex<Option<CoordError>>> = Arc::new(Mutex::new(None));
    let theirs = slot.clone();
    let job = move |c: &Tx| {
        f(c).map_err(|e| {
            *saman::lock(&theirs) = Some(e);
            urdr::Error::Aborted
        })
    };
    match handle.read(job).await {
        Ok(v) => Ok(v),
        Err(urdr::Error::Aborted) => Err(saman::lock(&slot)
            .take()
            .unwrap_or_else(|| CoordError::Sql("rolled back".into()))),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use urdr::graph::Class;

    /// A file at `path` made whole by the schema; `schema` replaces `meta`'s `schema` row (a file of another schema).
    pub(crate) fn make(path: &Path, schema: u32) {
        let mut c = urdr::open_fixture(path).unwrap();
        crate::schema::make_fresh(&mut c).unwrap();
        c.execute(
            "update meta set value = ?1 where key = 'schema'",
            [schema.to_string()],
        )
        .unwrap();
    }

    /// A fresh in-memory database as the opening rule leaves it ([`SCHEMA`]) for a writer's unit tests (`tx_of`
    /// makes the transaction).
    pub(crate) fn db7() -> urdr::Connection {
        let mut c = urdr::open_memory().unwrap();
        crate::schema::make_fresh(&mut c).unwrap();
        c
    }

    /// [`db7`] that also takes inserts as schema 6 kept them (`insert into jtask ...`, `decision`, `jdep`, `node`):
    /// the triggers of `test/fixtures/work-db-seed.sql` turn them into graph rows. For the readers' unit tests.
    pub(crate) fn legacy_db() -> urdr::Connection {
        let c = db7();
        c.execute_batch(include_str!("../../../../test/fixtures/work-db-seed.sql"))
            .unwrap();
        c
    }

    /// The author of the unit tests' writes.
    pub(crate) fn hub_meta() -> TxMeta {
        TxMeta::new("hub", Class::System, "test")
    }

    /// A transaction on C (it holds schema 7): dropping it without `commit_for_test` rolls its writes back.
    pub(crate) fn tx_of(c: &mut urdr::Connection) -> WTx<'_> {
        let mut guard = urdr::graph::guard::Guard::default();
        crate::grants::register(&mut guard);
        WTx::for_test(c, hub_meta(), Arc::new(guard))
    }

    /// The jobs task ids of the file, through schema 7's `jtask` view.
    async fn jtasks(db: &CoordDb) -> Vec<String> {
        db.read(|c| {
            let mut stmt = c.prepare("select id from jtask order by id")?;
            let rows = stmt.query_map([], |r| r.get(0))?;
            Ok(rows.collect::<Result<Vec<String>, _>>()?)
        })
        .await
        .unwrap()
    }

    /// A job task the way the tools make one: an entity row of kind `task` with `data.job`, seen through `jtask`.
    pub(crate) fn job_task(c: &urdr::Connection, id: &str) {
        c.execute_batch(
            "insert or ignore into tx (id, at, actor, class) values (1, 1.0, 'hub', 'system')",
        )
        .unwrap();
        c.execute(
            "insert into entity (id, kind, title, status, data, origin, ver, created_tx, updated_tx)
             values (?1, 'task', 't', 'open', '{\"job\":\"j\",\"n\":1}', 'recorded', 1, 1, 1)",
            [format!("task:{id}")],
        )
        .unwrap();
    }

    /// The store at FILE for an async test: opened on a blocking thread.
    pub(crate) async fn coord_at(file: std::path::PathBuf) -> CoordDb {
        hop(move |b| CoordDb::spawn(b, &file)).await
    }

    /// F with a blocking token, from an async test: on a blocking thread.
    async fn hop<R: Send + 'static>(f: impl FnOnce(&saman::Blocking) -> R + Send + 'static) -> R {
        saman::spawn_blocking("test-hop", f).await.unwrap()
    }

    #[test]
    fn a_file_of_another_schema_is_made_again_and_a_replaced_file_is_opened_at_the_tick() {
        saman::entry(|b2| {
            saman::block_on_current(async {
                use urdr::graph::{Writer, WriterOpts};
                let dir = tempfile::tempdir().unwrap();
                let file = dir.path().join("work.db");
                // a file of schema 5 with a row, opened by `ratatoskr update` with the user's answer: backed up, made again
                // with a new instance and the rebuilt note
                make(&file, 5);
                job_task(&urdr::open_fixture(&file).unwrap(), "j#1");
                let (f2, install) = (file.clone(), accepting(dir.path()));
                let rule = hop(move |b| crate::schema::open_rule_with(b, &f2, &install)).await;
                let (writer, handle) =
                    Writer::spawn(b2, &file, WriterOpts::default(), rule).unwrap();
                handle.tick().await;
                let h2 = handle.clone();
                let db = hop(move |b| CoordDb::with_graph(b, h2)).await;
                assert!(jtasks(&db).await.is_empty(), "the old rows are gone");
                let rebuilt: Option<String> = db
                    .read(|c| urdr::meta(c, "rebuilt").map_err(|e| CoordError::Sql(e.to_string())))
                    .await
                    .unwrap();
                assert!(
                    rebuilt.is_some_and(|r| r.contains("\"from\":5")),
                    "the rebuilt note says what the file was"
                );
                db.write(hub_meta(), |tx| {
                    Ok(tx
                        .sql()
                        .execute("insert into event (at, kind) values (1.0, 'x')", [])?)
                })
                .await
                .unwrap();
                // A write to the view `file` fails: it is a read-only view of `parsed_file`.
                assert!(
                    db.write(hub_meta(), |tx| Ok(tx
                        .sql()
                        .execute("insert into file values ('a', 1.0)", [])?))
                        .await
                        .is_err()
                );
                // A replaced file: opened again at the next tick; the old rows are gone. Its `-wal` and `-shm`
                // go with it (a WAL left beside a new file would be read into it; connections to the old file never remove
                // the new one's, as SQLite sees their file moved).
                let next = dir.path().join("next.db");
                let replace = |next: &Path| {
                    for ext in ["-wal", "-shm"] {
                        crate::removed(
                            eitri::fs::remove_file(b2, dir.path().join(format!("work.db{ext}"))),
                            "a stale work.db sidecar",
                        );
                    }
                    eitri::rename_file(b2, next, &file).unwrap();
                };
                make(&next, SCHEMA);
                job_task(&urdr::open_fixture(&next).unwrap(), "j#2");
                replace(&next);
                handle.tick().await;
                let d = db.clone();
                hop(move |b| d.tick(b)).await;
                assert_eq!(jtasks(&db).await, ["j#2"], "the store follows the new file");
                // A file of another schema put in place while the hub runs: not opened, with the rule's text (the next
                // start deletes it).
                make(&next, 99);
                replace(&next);
                handle.tick().await;
                let d = db.clone();
                hop(move |b| d.tick(b)).await;
                let e = db.write(hub_meta(), |_| Ok(())).await.unwrap_err();
                assert!(e.to_string().starts_with("work.db is schema 99"), "{e}");
                saman::spawn_blocking("writer-shutdown", move |_b| writer.shutdown())
                    .await
                    .unwrap();
            })
        })
        .unwrap();
    }

    // [D] real store (the hub's stop, 2026-12-18: the read connection's store thread was dropped with no end): `close_reader`
    // ends the thread that `with_graph` opened, and joins it
    #[test]
    fn closing_the_reader_ends_its_store_thread() {
        saman::entry(|b2| {
            saman::block_on_current(async {
                use urdr::graph::{Writer, WriterOpts};
                let dir = tempfile::tempdir().unwrap();
                let file = dir.path().join("work.db");
                make(&file, SCHEMA);
                let (f2, install) = (file.clone(), accepting(dir.path()));
                let rule = hop(move |b| crate::schema::open_rule_with(b, &f2, &install)).await;
                let (writer, handle) =
                    Writer::spawn(b2, &file, WriterOpts::default(), rule).unwrap();
                handle.tick().await;
                let h2 = handle.clone();
                let db = hop(move |b| CoordDb::with_graph(b, h2)).await;
                let urdr = "urdr".to_string();
                assert!(
                    saman::live_threads().contains(&urdr),
                    "the read connection's store is open"
                );
                let d = db.clone();
                hop(move |_b| d.close_reader()).await;
                assert!(
                    !saman::live_threads().contains(&urdr),
                    "the reader's thread ended and was joined: {:?}",
                    saman::live_threads()
                );
                saman::spawn_blocking("writer-shutdown", move |_b| writer.shutdown())
                    .await
                    .unwrap();
            })
        })
        .unwrap();
    }

    // [D] real store: a file put in place while the hub runs is opened at the tick, and the connection it replaces ends
    // with its thread asked to end and joined, never dropped (the drop reports)
    #[test]
    fn a_replaced_file_ends_the_old_reader_thread_and_reports_no_drop() {
        saman::entry(|b2| {
            saman::block_on_current(async {
                use urdr::graph::{Writer, WriterOpts};
                let dir = tempfile::tempdir().unwrap();
                let file = dir.path().join("work.db");
                make(&file, SCHEMA);
                let (f2, install) = (file.clone(), accepting(dir.path()));
                let rule = hop(move |b| crate::schema::open_rule_with(b, &f2, &install)).await;
                let (writer, handle) =
                    Writer::spawn(b2, &file, WriterOpts::default(), rule).unwrap();
                handle.tick().await;
                let h2 = handle.clone();
                let db = hop(move |b| CoordDb::with_graph(b, h2)).await;
                let next = dir.path().join("next.db");
                make(&next, SCHEMA);
                for ext in ["-wal", "-shm"] {
                    crate::removed(
                        eitri::fs::remove_file(b2, dir.path().join(format!("work.db{ext}"))),
                        "a stale work.db sidecar",
                    );
                }
                eitri::rename_file(b2, &next, &file).unwrap();
                handle.tick().await;
                let d = db.clone();
                // the tick runs on this one thread of the pool: its log lines are the ones captured
                let text = hop(move |b| {
                    let log = annall::daily::capture();
                    d.tick(b);
                    String::from_utf8(saman::lock(&log).clone()).unwrap()
                })
                .await;
                assert!(
                    !text.contains("dropped without its end"),
                    "the old connection's thread was dropped:\n{text}"
                );
                saman::spawn_blocking("writer-shutdown", move |_b| writer.shutdown())
                    .await
                    .unwrap();
            })
        })
        .unwrap();
    }

    // a tick that opens the read connection holds no lock of the state while it opens: a look at the state (every read
    // takes it) does not wait for an open. The waits are looks at channels, bounded in real time on a failure only.
    #[test]
    fn a_tick_that_opens_does_not_hold_the_states_lock() {
        saman::entry(|b| {
            use std::sync::mpsc;
            use std::time::Duration;
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("work.db");
            make(&file, SCHEMA);
            let db = CoordDb::spawn(b, &file);
            // a replaced file: the tick has to open again
            let next = dir.path().join("next.db");
            make(&next, SCHEMA);
            eitri::rename_file(b, &next, &file).unwrap();
            let (reached_tx, reached) = mpsc::channel::<()>();
            let (release, released) = mpsc::channel::<()>();
            let ticking = {
                let db = db.clone();
                saman::spawn_thread("test-tick-open", move |b| {
                    db.tick_with(b, |p| {
                        saman::delivered(reached_tx.send(()), "test: the open began");
                        saman::delivered(
                            saman::recv_timeout(b, &released, Duration::from_secs(30)),
                            "test: the release",
                        );
                        open(b, p)
                    });
                })
                .unwrap()
            };
            let began = saman::recv_timeout(b, &reached, Duration::from_secs(10));
            let (done_tx, done) = mpsc::channel::<()>();
            let looking = {
                let db = db.clone();
                saman::spawn_thread("test-state-look", move |_b| {
                    drop(saman::lock(&db.state));
                    saman::delivered(done_tx.send(()), "test: the look ended");
                })
                .unwrap()
            };
            let answered = saman::recv_timeout(b, &done, Duration::from_secs(10));
            // let everything go before any assert, so a failure leaves no thread waiting
            saman::delivered(release.send(()), "test: the release send");
            saman::join(b, ticking).unwrap();
            saman::join(b, looking).unwrap();
            assert!(began.is_ok(), "the tick did not open the replaced file");
            assert!(answered.is_ok(), "a look at the state waited for the open");
        })
        .unwrap();
    }

    /// The install of `ratatoskr update --accept-loss`: a source store that a rebuild would empty is rebuilt.
    fn accepting(dir: &Path) -> urdr::schema::Install {
        urdr::schema::Install {
            commit: "test",
            backup_root: dir.join("backup"),
            log: urdr::schema::Log::default(),
            by: urdr::schema::By::Update { accept_loss: true },
        }
    }

    /// The rule's schema manager runs once for a file that was not there when the rule was made: two calls of the rule at
    /// once (the writer's open and a tick's) do not both back up and rebuild it.
    #[test]
    fn two_calls_of_the_rule_at_once_open_the_schema_once() {
        saman::entry(|b| {
            for round in 0..10 {
                let dir = tempfile::tempdir().unwrap();
                let file = dir.path().join("late").join("work.db");
                let install = accepting(dir.path());
                // the folder is not there yet: the rule's first try fails and is made again at its first call
                let rule = crate::schema::open_rule_with(b, &file, &install);
                eitri::fs::create_dir_all(b, file.parent().unwrap()).unwrap();
                make(&file, 5);
                for n in 0..200 {
                    job_task(&urdr::open_fixture(&file).unwrap(), &format!("j#{n}"));
                }
                let go = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let calls: Vec<_> = (0..2)
                    .map(|i| {
                        let (rule, go, file) = (rule.clone(), Arc::clone(&go), file.clone());
                        let scratch = dir.path().join(format!("scratch{i}.db"));
                        saman::spawn_thread("norn-rule", move |b| {
                            let mut conn = urdr::open_fixture(&scratch).unwrap();
                            while !go.load(std::sync::atomic::Ordering::Acquire) {
                                std::hint::spin_loop();
                            }
                            matches!(
                                rule(b, &mut conn, &file),
                                urdr::graph::OpenOutcome::Ready { .. }
                            )
                        })
                        .unwrap()
                    })
                    .collect();
                go.store(true, std::sync::atomic::Ordering::Release);
                for c in calls {
                    assert!(
                        saman::join(b, c).expect("a call ends"),
                        "round {round}: a call of the rule was not ready"
                    );
                }
                assert_eq!(
                    install.log.outcomes().len(),
                    1,
                    "round {round}: the file was rebuilt more than once: {:?}",
                    install.log.outcomes()
                );
            }
        })
        .unwrap();
    }

    #[test]
    fn spawn_makes_a_missing_file_whole_and_refuses_a_file_of_another_schema() {
        saman::block_on_current(async {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("work.db");
            let f2 = file.clone();
            let db = hop(move |b| CoordDb::spawn(b, &f2)).await;
            db.write(hub_meta(), |tx| {
                Ok(tx
                    .sql()
                    .execute("insert into event (at, kind) values (1.0, 'x')", [])?)
            })
            .await
            .unwrap();
            assert!(eitri::fs::present_async(&file).await);
            let number: String = db
                .read(|c| {
                    Ok(
                        c.query_row("select value from meta where key = 'schema'", [], |r| {
                            r.get(0)
                        })?,
                    )
                })
                .await
                .unwrap();
            assert_eq!(number, SCHEMA.to_string());
            let other = dir.path().join("other").join("work.db");
            eitri::fs::create_dir_all_async(other.parent().unwrap())
                .await
                .unwrap();
            make(&other, 6);
            job_task(&urdr::open_fixture(&other).unwrap(), "j#1");
            let o2 = other.clone();
            let db = hop(move |b| CoordDb::spawn(b, &o2)).await;
            let e = db.write(hub_meta(), |_| Ok(())).await.unwrap_err();
            assert!(
                e.to_string().contains("ratatoskr store reset work.db"),
                "a source store of another schema is refused, with the fix: {e}"
            );
            // left as it is: the writer's own connection may set WAL, but the rows and the number are the file's
            let c = urdr::open_readonly(&other).unwrap();
            let number: String = c
                .query_row("select value from meta where key = 'schema'", [], |r| {
                    r.get(0)
                })
                .unwrap();
            assert_eq!(number, "6", "and left as it is");
            let jobs: i64 = c
                .query_row("select count(*) from entity", [], |r| r.get(0))
                .unwrap();
            assert!(jobs > 0, "its rows are kept");
        })
    }

    /// The hub's start in its order (`ratatoskr::server::open_store`, then the front's first reads): a file of another
    /// schema made again as [`SCHEMA`] by the writer's opening rule, then the coordination store's read connection, a read pool of four
    /// and the front's own read-only `work.db` connection (`stjorn::store::WorkDb`), each having read.  After that no
    /// connection holds a lock a write waits on: another connection with no busy wait at all takes the write lock and
    /// a PASSIVE checkpoint finds no reader in its way, and the first event the hub adds (a `report_test`) answers.
    #[test]
    fn after_a_reset_at_start_no_connection_holds_the_write_lock() {
        saman::entry(|b2| {
            saman::block_on_current(async {
                use urdr::graph::{ReadPool, Writer, WriterOpts};
                let dir = tempfile::tempdir().unwrap();
                let file = dir.path().join("work.db");
                make(&file, 6);
                let mut guard = urdr::graph::guard::Guard::default();
                crate::grants::register(&mut guard);
                let (f2, install) = (file.clone(), accepting(dir.path()));
                let rule = hop(move |b| crate::schema::open_rule_with(b, &f2, &install)).await;
                let (writer, handle) = Writer::spawn(
                    b2,
                    &file,
                    WriterOpts {
                        guard: Arc::new(guard),
                        ..WriterOpts::default()
                    },
                    rule,
                )
                .unwrap();
                handle.tick().await;
                assert!(matches!(
                    handle.status().last_open,
                    Some(OpenOutcome::Ready { schema: SCHEMA })
                ));
                let pool = ReadPool::open(&file, 4);
                let h2 = handle.clone();
                let db = hop(move |b| CoordDb::with_graph(b, h2)).await;
                // the front's reads at start: the schema, the instance, the newest event; then the tools'
                let front = urdr::open_readonly(&file).unwrap();
                assert_eq!(
                    urdr::meta(&front, "schema").unwrap(),
                    Some(SCHEMA.to_string())
                );
                assert!(urdr::meta(&front, "instance").unwrap().is_some());
                front
                    .query_row("select coalesce(max(id), 0) from event", [], |r| {
                        r.get::<_, i64>(0)
                    })
                    .unwrap();
                assert_eq!(jtasks(&db).await.len(), 0);
                pool.with(|_b, c| {
                    c.query_row("select count(*) from entity", [], |r| r.get::<_, i64>(0))
                        .unwrap()
                })
                .await
                .unwrap();
                // no busy wait: a lock anyone holds is an error at once, never a 5 s sleep
                let probe = urdr::open_fixture(&file).unwrap();
                probe.busy_timeout(std::time::Duration::ZERO).unwrap();
                probe
                    .execute_batch("begin immediate; rollback;")
                    .unwrap_or_else(|e| {
                        panic!("a connection holds work.db's write lock after the start: {e}")
                    });
                let blocked: i64 = probe
                    .query_row("pragma wal_checkpoint(passive)", [], |r| r.get(0))
                    .unwrap();
                assert_eq!(blocked, 0, "a checkpoint met a lock");
                drop(probe);
                let id = crate::write::event::event_add(
                    &db,
                    hub_meta(),
                    crate::write::event::Event {
                        at: 1.0,
                        agent: Some("s-0000000a".into()),
                        job: None,
                        task: None,
                        kind: crate::write::event::EventKind::Test,
                        summary: "1 passed, 0 failed: before".into(),
                        data: None,
                        turn: false,
                    },
                )
                .await
                .unwrap();
                assert!(id > 0);
                drop(front);
                saman::spawn_blocking("writer-shutdown", move |_b| writer.shutdown())
                    .await
                    .unwrap();
            })
        })
        .unwrap();
    }

    #[test]
    fn writes_never_run_on_the_callers_thread_and_carry_their_author() {
        saman::block_on_current(async {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("work.db");
            let f2 = file.clone();
            let db = hop(move |b| CoordDb::spawn(b, &f2)).await;
            let me = std::thread::current().id();
            let there = db
                .write(hub_meta(), |_| Ok(std::thread::current().id()))
                .await
                .unwrap();
            assert_ne!(there, me);
            // A refusal rolls back and comes out as itself.
            let e = db
                .write(hub_meta(), |tx| {
                    tx.sql().execute("insert into meta values ('z', '1')", [])?;
                    Err::<(), _>(CoordError::Refused("no".into()))
                })
                .await
                .unwrap_err();
            assert_eq!(e, CoordError::Refused("no".into()));
            let n: i64 = db
                .read(|c| {
                    Ok(
                        c.query_row("select count(*) from meta where key = 'z'", [], |r| {
                            r.get(0)
                        })?,
                    )
                })
                .await
                .unwrap();
            assert_eq!(n, 0);
            // The tx row of a write holds its author.
            let mut meta = TxMeta::new("agent:s-1", Class::Agent, "mcp:report_edit");
            meta.session = Some("s-1".into());
            db.write(meta, |tx| {
                Ok(tx.sql().execute(
                    "insert into event (at, kind, tx) values (1.0, 'x', ?1)",
                    [tx.id()],
                )?)
            })
            .await
            .unwrap();
            let (actor, class, tool, session): (String, String, String, Option<String>) = db
                .read(|c| {
                    Ok(c.query_row(
                    "select actor, class, tool, session from tx where id = (select tx from event)",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )?)
                })
                .await
                .unwrap();
            assert_eq!(
                (
                    actor.as_str(),
                    class.as_str(),
                    tool.as_str(),
                    session.as_deref()
                ),
                ("agent:s-1", "agent", "mcp:report_edit", Some("s-1"))
            );
        })
    }
}
