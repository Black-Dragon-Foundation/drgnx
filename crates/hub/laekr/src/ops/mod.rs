//! The operation list (`docs/develop/review.md`): for each checkout, what each call of an agent did to the files, what
//! changed from outside between them, and each Keep, undo and take-back.  A state of the folder is a tree in the
//! checkout's shadow repository; its files are the copies that an undo writes back.
//!
//! One store, `operations.db`, and one writer: each record, Keep, undo and take-back is one job of the list's ordered
//! owner, from its first look to its last row.
//!
//! test-pattern: real git in a temporary folder, no timer

mod editor;
pub use editor::{HubWrites, Writing};
mod history;
pub mod parts;
mod query;
mod record;

pub use history::{FileHistory, OpInfo, content_at};
pub(crate) use query::CopyOf;
pub use query::Undone;
pub use record::{Call, Data, PathChange, Step};

use eykt::snapshot::Checkpoints;
use saman::ordered::Ordered;
use std::future::Future;
use std::sync::Arc;

/// The tables.
const TABLES: &str = "\
create table op(id integer primary key, checkout text not null, kind text not null, state text not null,
  session text not null, name text not null, call text not null, turn integer not null, entry integer not null,
  at real not null, ended real, before text, after text, data text not null);
create index op_checkout on op(checkout, state);
create index op_session on op(session, turn);
create table path(op integer not null, path text not null, from_path text, from_mode integer not null,
  to_mode integer not null, from_blob text not null, to_blob text not null, proof text not null,
  primary key(op, path)) without rowid;
create index path_path on path(path);
create table review(session text not null, path text not null, open integer not null,
  primary key(session, path)) without rowid;
create table run(operation integer primary key, session text not null, data text not null, seen integer not null);
create table untold(id integer primary key, session text not null, operation integer not null,
  names text not null, back integer not null);
create table intent(id integer primary key, checkout text not null, data text not null);
create table counter(key text primary key, n integer not null) without rowid;";

fn create() -> String {
    TABLES.to_string()
}

/// `operations.db`'s schema chain: a source store (the states that an undo needs), the number in `meta.schema`.
pub static SCHEMA: urdr::Schema = urdr::Schema {
    file: "operations.db",
    place: urdr::schema::Place::One(urdr::schema::Root::State, "hub/operations/operations.db"),
    class: urdr::schema::Class::Source,
    base: 1,
    create,
    steps: &[],
    refill: urdr::schema::Refill::None,
    commit: Some(urdr::schema::Commit::Durable),
};

inventory::submit!(urdr::schema::Registered(&SCHEMA));

/// What a change of the list touched.
#[derive(Clone, Debug, Default)]
pub struct Changed {
    /// Each session, with the number of its files that have a part not reviewed.
    pub sessions: Vec<(String, u32)>,
    pub operations: Vec<String>,
}

/// Where a change of the list is told (the bus and the rows of the Agents panel).
pub type Told = Arc<dyn Fn(Changed) + Send + Sync>;

/// The operation list of a hub.
pub struct Ops {
    db: urdr::Handle,
    /// The store's thread lives as long as the list.
    _store: urdr::Store,
    trees: Checkpoints,
    /// The one writer: a record, a Keep and an undo are each one job of it.
    turns: Ordered,
    told: Told,
    /// The editor's journals, which say what was saved and what is not.
    journals: std::path::PathBuf,
    writes: Arc<editor::HubWrites>,
    /// A test's end of the hub between a write and its entry.
    #[cfg(test)]
    pub(crate) no_entry: std::sync::atomic::AtomicBool,
}

/// The hub's one list, opened at its first use, and the owner of its writes.
pub struct Slot {
    ops: tokio::sync::OnceCell<Arc<Ops>>,
    turns: Ordered,
    /// Lives as long as the hub, so that a write is noted before the list is open.
    writes: Arc<editor::HubWrites>,
}

impl Default for Slot {
    fn default() -> Slot {
        Slot {
            ops: tokio::sync::OnceCell::new(),
            turns: Ordered::new("operations-turns"),
            writes: Arc::default(),
        }
    }
}

impl Slot {
    /// The owner of the writes, started in the hub's stop tree.
    pub fn start(&self, tree: &saman::tree::Tree) {
        self.turns.start(tree);
    }

    /// The hub, or a command of the user, writes PATH (a file, or files below a folder) while the answer lives: what
    /// changed there in a step is not the step's alone.
    pub fn writing(&self, path: &std::path::Path) -> Writing {
        self.writes.writing(path)
    }

    /// The list, opened at its first use.
    pub async fn get(
        &self,
        stores: &runstav::stores::Stores,
        disks: &urdr::disk::Disks,
        trees: Checkpoints,
        told: Told,
    ) -> villa::Result<Arc<Ops>> {
        self.ops
            .get_or_try_init(|| {
                let writing = (self.turns.clone(), self.writes.clone());
                Ops::open(stores, disks, trees, told, writing)
            })
            .await
            .cloned()
    }
}

/// An error of the list's store.
fn store(e: urdr::Error) -> villa::Error {
    villa::Error::io(format!("operations.db: {e}"))
}

impl Ops {
    /// Opens (or makes) the list where STORES has it; the states are kept in TREES.  A run that was going when the last
    /// hub ended is stopped, and a call that was open ends as not certain.
    pub async fn open(
        stores: &runstav::stores::Stores,
        disks: &urdr::disk::Disks,
        trees: Checkpoints,
        told: Told,
        (turns, writes): (Ordered, Arc<editor::HubWrites>),
    ) -> villa::Result<Arc<Ops>> {
        let (stores, disks) = (stores.clone(), disks.clone());
        let journals =
            runstav::paths::file_journals_in(&stores.folder(runstav::stores::Kind::Streams));
        let (thread, db) = crate::clock::blocking(move |b| {
            use runstav::stores::Kind;
            let path = stores.to_open(b, Kind::Operations)?;
            let folder = stores.folder(Kind::Operations);
            eitri::fs::create_dir_all(b, &folder)
                .map_err(|e| villa::Error::io(format!("{}: {e}", folder.display())))?;
            let spec = urdr::StoreSpec {
                path: path.clone(),
                mode: urdr::Mode::ReadWrite { file_mode: 0o600 },
                must_exist: stores.must_exist(Kind::Operations),
                schema: Some(&SCHEMA),
            };
            urdr::Store::spawn_on(b, spec, &disks, saman::beat::Health::Shown)
                .map_err(|e| villa::Error::io(format!("cannot open {}: {e}", path.display())))
        })
        .await??;
        let ops = Arc::new(Ops {
            db,
            _store: thread,
            trees,
            turns,
            told,
            journals,
            writes,
            #[cfg(test)]
            no_entry: std::sync::atomic::AtomicBool::new(false),
        });
        ops.after_a_stop().await?;
        Ok(ops)
    }

    /// Runs JOB as the list's one writer: after each job before it, to its end.  A job never calls this again.
    pub(crate) async fn turn<T, F>(
        self: &Arc<Self>,
        job: impl FnOnce(Arc<Ops>) -> F,
    ) -> villa::Result<T>
    where
        T: Send + 'static,
        F: Future<Output = villa::Result<T>> + Send + 'static,
    {
        self.turns.run(job(self.clone())).await?
    }

    pub(crate) async fn read<T: Send + 'static>(
        &self,
        f: impl FnOnce(&urdr::Connection) -> urdr::Result<T> + Send + 'static,
    ) -> villa::Result<T> {
        self.db.read(f).await.map_err(store)
    }

    pub(crate) async fn put<T: Send + 'static>(
        &self,
        f: impl FnOnce(&urdr::Connection) -> urdr::Result<T> + Send + 'static,
    ) -> villa::Result<T> {
        self.db.write(f).await.map_err(store)
    }

    /// A test's end of the list: its store's thread stopped and joined, so the next open finds no thread on it.
    #[cfg(test)]
    pub(crate) async fn close(self: Arc<Self>) {
        let ops = Arc::into_inner(self).expect("no other holder of the list");
        let Ops {
            db, _store: store, ..
        } = ops;
        drop(db);
        saman::spawn_blocking("test: a store ends", move |_b| store.shutdown())
            .await
            .expect("the store ends");
    }

    /// [`Slot::writing`], on the list that a test holds.
    #[cfg(test)]
    pub(crate) fn writing(&self, path: &std::path::Path) -> Writing {
        self.writes.writing(path)
    }

    /// Tells that something of the operation OPERATION changed (0: of no one operation).
    pub(crate) fn told_of(&self, operation: u64) {
        (self.told)(Changed {
            sessions: Vec::new(),
            operations: (operation > 0)
                .then(|| operation.to_string())
                .into_iter()
                .collect(),
        });
    }

    /// Tells that what the next message to SID tells its agent changed.
    pub(crate) async fn told_of_session(&self, sid: &str) -> villa::Result<()> {
        let open = self.unreviewed(sid).await?;
        (self.told)(Changed {
            sessions: vec![(sid.to_owned(), open)],
            operations: Vec::new(),
        });
        Ok(())
    }

    /// The states' folder.
    /// The next number of KEY.
    pub(crate) async fn number(&self, key: &'static str) -> villa::Result<i64> {
        self.put(move |c| {
            c.execute(
                "insert into counter(key, n) values (?1, 1) on conflict(key) do update set n = n + 1",
                [key],
            )?;
            Ok(c.query_row("select n from counter where key = ?1", [key], |r| r.get(0))?)
        })
        .await
    }

    /// Which of PATHS of CHECKOUT have text in a window that is not saved.
    pub(crate) async fn unsaved(
        &self,
        checkout: &std::path::Path,
        paths: std::collections::BTreeSet<String>,
    ) -> villa::Result<std::collections::BTreeSet<String>> {
        let (journals, checkout) = (self.journals.clone(), checkout.to_path_buf());
        crate::clock::blocking(move |b| editor::unsaved(b, &journals, &checkout, &paths)).await?
    }

    pub fn trees(&self) -> &Checkpoints {
        &self.trees
    }
}
