//! The coordination store over the graph writer (docs/develop/coordination.md, "The writer").
//!
//! [`CoordDb`] is a thin wrapper over [`urdr::graph::WriterHandle`]: every write is one request of the graph writer,
//! so it runs on the writer thread in its own savepoint after its `tx` row (the author comes from the caller's
//! [`TxMeta`], never from an argument), and is answered after `COMMIT`.  The writer's opening rule
//! ([`crate::schema::open_rule`]) makes a missing `work.db` whole (a file of another schema is deleted first); while it
//! has not, a write answers the rule's text ([`CoordError::NotReady`]).  The hub hands its writer to
//! [`CoordDb::with_graph`]; [`CoordDb::spawn`] starts one of its own on a path (tests).
//!
//! Reads run on the read lane of the file ([`CoordDb::read`]): a [`urdr::Reopen`] that the hub makes once and that
//! every reader of work.db shares (this store, the front's `WorkDb`, the tools' pool, the backup). The lane opens at the
//! first read and opens again when the file at the path is another file than the one opened (a removed and re-made
//! `work.db`): the check runs on each read, so no tick tells it. A read or write that finds the writer not open asks the
//! writer to look at the file once itself first ([`WriterHandle::open_again`]), so a work.db made or migrated since the
//! writer's last look is used at once.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use urdr::Handle;
use urdr::Reopen;
use urdr::StoreState;
use urdr::graph::{PostError, Writer, WriterHandle, WriterOpts};
use urdr::graph::{TxMeta, WriteError};
use urdr::state::{End, NotReady};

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
    /// What the request names does not exist, or the caller cannot see it, with its text.
    Missing(String),
    /// It changed meanwhile, with what changed.
    Conflict(String),
    /// SQLite or the store thread failed.
    Sql(String),
}

impl fmt::Display for CoordError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CoordError::NotReady(text) => f.write_str(text),
            CoordError::Busy => write!(f, "work.db is busy"),
            CoordError::Refused(text) | CoordError::Missing(text) | CoordError::Conflict(text) => {
                f.write_str(text)
            }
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
            WriteError::Missing(text) => CoordError::Missing(text),
            WriteError::Conflict(v) => CoordError::Conflict(format!("conflict: {v}")),
            WriteError::Retryable(_) => CoordError::Busy,
            WriteError::NotReady(text) => CoordError::NotReady(text),
            WriteError::Closed => CoordError::Sql("the store is closed".into()),
            WriteError::Sql(text) => CoordError::Sql(text),
        }
    }
}

/// The reader threads of work.db's read lane: the number the tools' read pool had, so no read of the hub waits more for a
/// connection than before. Every reader of work.db (the front's, the tools', the backup's) reads on this lane.
pub const READ_LANE: usize = 4;

/// The coordination store: cheap to clone.
#[derive(Clone)]
pub struct CoordDb {
    /// The read lane of the file: the one owner of the read threads and of the re-open of a replaced file.
    lane: Arc<Reopen>,
    /// The graph writer: it makes or migrates the file (its rule's answer is the not-ready text) and runs every write.
    graph: WriterHandle,
    /// The writer [`CoordDb::spawn`] started, until [`CoordDb::end`] takes and joins it (each clone shares the one
    /// slot, so the end of any clone ends it for all).
    owner: Option<Arc<Mutex<Option<Writer>>>>,
    /// The hub's folder (`<state>/hub`), which holds the folders of its other stores: set once, at the hub's start.
    hub: Arc<OnceLock<PathBuf>>,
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
        let mut db = CoordDb::with_graph(handle);
        db.owner = Some(Arc::new(Mutex::new(Some(writer))));
        db
    }

    /// The store on the graph writer's file: writes go through WRITER; reads on a read lane of its own
    /// ([`READ_LANE`] threads, opened at the first read).
    pub fn with_graph(writer: WriterHandle) -> CoordDb {
        CoordDb::with_graph_on(writer, &urdr::disk::Disks::default())
    }

    /// [`CoordDb::with_graph`] with the read lane's store on DISKS.
    pub fn with_graph_on(writer: WriterHandle, disks: &urdr::disk::Disks) -> CoordDb {
        let lane = Arc::new(Reopen::new(writer.path(), READ_LANE, disks.clone()));
        CoordDb::with_lane(writer, lane)
    }

    /// The hub's store: writes go through WRITER; reads on LANE, the one lane of the file that the hub's other readers
    /// of work.db share (see [`READ_LANE`]).
    pub fn with_lane(writer: WriterHandle, lane: Arc<Reopen>) -> CoordDb {
        CoordDb {
            lane,
            graph: writer,
            owner: None,
            hub: Arc::default(),
        }
    }

    /// The hub's folder is HUB, for every clone. The first call holds.
    pub fn set_hub_folder(&self, hub: PathBuf) {
        let _held = self.hub.set(hub);
    }

    /// What [`CoordDb::set_hub_folder`] set.
    pub fn hub_folder(&self) -> Option<&Path> {
        self.hub.get().map(PathBuf::as_path)
    }

    /// The end of the writer [`CoordDb::spawn`] started: it stops and is joined, so the file's lease is free when this
    /// returns; every clone's next write is refused. Nothing for a store on the hub's writer (its tree ends that one).
    /// Blocking.
    pub fn end(&self, _b: &saman::Blocking) {
        let taken = self.owner.as_ref().and_then(|o| saman::lock(o).take());
        if let Some(writer) = taken {
            writer.shutdown();
        }
    }

    /// The writer [`CoordDb::spawn`] started ends with TREE (its stop runs [`CoordDb::end`]): a test's front.
    pub fn register(&self, tree: &saman::tree::Tree) {
        if self.owner.is_some() {
            let db = self.clone();
            tree.blocking(
                saman::tree::Spec::new("work-db-writer", saman::tree::Kind::Thread),
                move |b| db.end(b),
            );
        }
    }

    /// The read lane of the file (the owner of the re-open of a replaced file).
    pub fn lane(&self) -> &Arc<Reopen> {
        &self.lane
    }

    /// The graph writer.
    pub fn graph_writer(&self) -> Option<&WriterHandle> {
        Some(&self.graph)
    }

    /// Why the store is not open: the writer's rule says (a migration that failed or waits).
    fn closed(&self) -> CoordError {
        match self.graph.state() {
            StoreState::NotReady(NotReady::Refused(text))
            | StoreState::Ended(End::Failed(text)) => CoordError::NotReady(text),
            // the file cannot be opened (its folder is not there yet, or it is gone): the state's reason
            StoreState::NotReady(NotReady::Missing(why)) => CoordError::NotReady(format!(
                "{}: cannot open: {why}",
                self.graph.path().display()
            )),
            _ => CoordError::NotReady("work.db is not open yet".into()),
        }
    }

    /// Whether the writer has opened the file (the store's state, its one record).
    fn open_for(&self) -> bool {
        self.graph.state() == StoreState::Ready
    }

    /// The store is open for FOR_WRITE, else the writer's look at the file (its opening rule again) and a look once
    /// more: a work.db made or migrated since the writer's last look is used at once.  Every write and read goes
    /// through here, the front's methods and the coordination tools alike.
    async fn gate(&self) -> Result<(), CoordError> {
        if !self.open_for() && self.graph.open_again().await {
            return Ok(());
        }
        if self.open_for() {
            return Ok(());
        }
        Err(self.closed())
    }

    async fn reader(&self) -> Result<Handle, CoordError> {
        self.gate().await?;
        self.lane.handle().await.map_err(|e| match e {
            urdr::Error::Missing => CoordError::NotReady("work.db is not open yet".into()),
            e => e.into(),
        })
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

    /// F run as [`CoordDb::write`] runs it and then rolled back: the answer that the write would give, with no change to
    /// the store. A dry run decides with it, by the code of the real run.
    pub async fn rehearse<R: Send + 'static>(
        &self,
        meta: TxMeta,
        f: impl FnOnce(&mut WTx<'_>) -> Result<R, CoordError> + Send + 'static,
    ) -> Result<R, CoordError> {
        let slot: Arc<Mutex<Option<R>>> = Arc::new(Mutex::new(None));
        let theirs = slot.clone();
        let out = self
            .write(meta, move |tx| {
                let v = f(tx)?;
                *saman::lock(&theirs) = Some(v);
                Err::<(), _>(CoordError::Refused("a rehearsal is rolled back".into()))
            })
            .await;
        let done = saman::lock(&slot).take();
        match (done, out) {
            (Some(v), _) => Ok(v),
            (None, Err(e)) => Err(e),
            (None, Ok(())) => Err(CoordError::Refused("this request was already done".into())),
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
        let pool = urdr::graph::ReadPool::on(Arc::clone(&self.lane));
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
    use std::path::Path;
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
    fn a_file_of_another_schema_is_made_again_and_a_replaced_file_is_opened_at_the_next_look() {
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
                assert_eq!(handle.state(), StoreState::Ready, "the open ran the rule");
                let h2 = handle.clone();
                let db = CoordDb::with_graph(h2);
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
                // A replaced file: opened again at the writer's next look; the old rows are gone. Its `-wal` and `-shm`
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
                assert!(handle.open_again().await, "the new file is open");
                assert_eq!(jtasks(&db).await, ["j#2"], "the store follows the new file");
                // A file of another schema put in place while the hub runs: not opened, with the rule's text (the next
                // start deletes it).
                make(&next, 99);
                replace(&next);
                assert!(
                    !handle.open_again().await,
                    "a file of another schema is not opened"
                );
                let e = db.write(hub_meta(), |_| Ok(())).await.unwrap_err();
                assert!(e.to_string().starts_with("work.db is schema 99"), "{e}");
                saman::spawn_blocking("writer-shutdown", move |_b| writer.shutdown())
                    .await
                    .unwrap();
            })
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
                e.to_string().contains("drgnx store apply"),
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
                assert_eq!(handle.state(), StoreState::Ready);
                assert_eq!(handle.status().schema, SCHEMA);
                let db = CoordDb::with_graph(handle.clone());
                // the tools' pool reads on the store's one lane
                let pool = ReadPool::on(db.lane().clone());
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

    /// The owned writer's end is joined: while a clone of the store still lives (as the hub's other holders do), `end`
    /// frees the file's lease, a new store on the file writes, and the old clone's write is refused.
    #[test]
    fn the_owned_writer_ends_joined_and_frees_the_file() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("work.db");
            let db = CoordDb::spawn(b, &file);
            let kept = db.clone();
            db.end(b);
            drop(db);
            // on a thread of its own: an open that waited for the old writer would hold the test, the bound fails it
            let (tx, rx) = std::sync::mpsc::channel();
            let f2 = file.clone();
            let next = saman::spawn_thread("norn-test-next", move |b| {
                saman::delivered(tx.send(CoordDb::spawn(b, &f2)), "test: the next store");
            })
            .unwrap();
            // the file's lease is free after the end (a writer still held refuses the spawn, which never answers)
            let again = skuld::wait_until("the next store opens", 10, || rx.try_recv().ok());
            saman::join(b, next).unwrap();
            saman::block_on_current(async {
                again.write(hub_meta(), |_| Ok(())).await.unwrap();
                assert!(
                    kept.write(hub_meta(), |_| Ok(())).await.is_err(),
                    "the ended writer refuses"
                );
            });
            again.end(b);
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
