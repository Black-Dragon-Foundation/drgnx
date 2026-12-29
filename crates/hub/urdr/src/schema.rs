//! The schema manager: the one door that opens a store file for writing (schema-and-install design §4).
//!
//! Each file owner declares one [`Schema`] constant beside its tables and registers it ([`Registered`]). [`open`] reads
//! the file's number and decides by the file's [`Class`] (`policy`): make it, keep it, migrate it forward in one
//! transaction after a backup, or drop and make it again. A migration that fails never leaves a half-migrated file. A
//! source store that would lose data is [`Opened::Refused`] at hub start and rebuilt only under `ratatoskr update`
//! (with the user's answer) or `ratatoskr store reset`.

mod backup;
mod check;
mod compact;
mod policy;
mod registry;
mod run;
pub mod testing;
mod tests_macro;

pub use backup::{
    Backup, Kept, backup, backup_at, keep, remove_derived, restore, snapshot_path, sweep,
};
pub use check::{dump_of, normalized};
pub use compact::{Compacted, compact};
pub use policy::{By, Install, Log, Outcome, install, outcomes, set_install};
pub use registry::{Action, PlanRow, Registered, all, plan};

use crate::{Connection, Result};
use std::path::Path;

/// `PRAGMA application_id` of every drgnx store file ("DRGX"). A file with id 0 counts as ours (every file made before
/// the manager has 0); the first migration writes this one.
pub const APPLICATION_ID: i32 = 0x4452_4758;

/// What the store holds, and so what a failed step, a file too old or a newer file may cost (design §4.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// The only copy of the user's data (work.db, edit history): never rebuilt by the hub's own start.
    Source,
    /// Runtime state (runtime.db): backed up, then rebuilt.
    Live,
    /// Made again from a source (indexes, caches): rebuilt with no backup.
    Derived,
}

/// What a commit waits for (`PRAGMA synchronous`). The class gives the default; the schema names the exception, and no
/// call site sets `synchronous` itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Commit {
    /// `NORMAL` in WAL mode: a commit does not wait for the disk; the sync thread's checkpoint flushes. A crash can lose the
    /// last commits, never the file's consistency.
    Fast,
    /// `FULL`: a commit is on the disk when it returns (the job store, whose commits have outward effects, and the kept
    /// search records).
    Durable,
}

/// The folder a store's files are under.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Root {
    Data,
    State,
}

/// Where a file kind's files are, relative to a hub directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// One file (`State`, `hub/runtime.db`).
    One(Root, &'static str),
    /// One file per project, by pattern (`State`, `code/*.db`).
    Pattern(Root, &'static str),
}

/// What fills a store that was made again (design §4.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refill {
    None,
    /// work.db: the records are adopted again from the org folder's docs.
    Records,
    /// The owner's next pass (from the tree, git or transcripts).
    OwnerPass,
}

/// One forward step: SQL, or a Rust function that runs in the migration's transaction, on the opener's thread (its
/// token: a step may open another store or read files).
#[derive(Clone, Copy, Debug)]
pub enum Up {
    Sql(&'static str),
    Rust(fn(&saman::Blocking, &rusqlite::Transaction<'_>) -> Result<()>),
}

/// A step to number `to`.
#[derive(Clone, Copy, Debug)]
pub struct Step {
    pub to: u32,
    pub up: Up,
    /// The 12-step procedure: `foreign_keys` is off before the transaction, and `foreign_key_check` runs before the
    /// commit (every migration runs that check).
    pub foreign_keys_off: bool,
}

/// One file kind's schema chain.
#[derive(Clone, Copy, Debug)]
pub struct Schema {
    /// The file kind, exactly as the `db` of its `[[store]]` rows in standards.toml names it (`runtime.db`, `code.db`,
    /// `history/<project>/history.db`, ...).
    pub file: &'static str,
    pub place: Place,
    pub class: Class,
    /// The oldest number this chain migrates from (the last fold).
    pub base: u32,
    /// The whole schema at [`Schema::target`]: the SQL that makes a new file, apart from `meta` (the manager makes it).
    pub create: fn() -> String,
    /// The steps from `base` to the target, in order.
    pub steps: &'static [Step],
    pub refill: Refill,
    /// `None`: the class's default ([`Schema::commit`]). `Some(Commit::Durable)` for a store whose commit has an effect
    /// outside the file.
    pub commit: Option<Commit>,
}

impl Schema {
    /// What a commit of this file waits for: the schema's own choice, else [`Commit::Fast`] (every class: a source store's
    /// durability is the backup and the sync thread's checkpoint, not a flush per commit).
    pub const fn commit(&self) -> Commit {
        match self.commit {
            Some(c) => c,
            None => Commit::Fast,
        }
    }

    /// A one-number, derived schema of no owner module, for a test's or a fixture's database: made at number 1.
    pub const fn once(file: &'static str, create: fn() -> String) -> Schema {
        Schema {
            file,
            place: Place::One(Root::State, file),
            class: Class::Derived,
            base: 1,
            create,
            steps: &[],
            refill: Refill::None,
            commit: None,
        }
    }

    /// `file` as one file name (no `/`, `<` or `>`): the dump folder's name and a test file's.
    pub fn slug(&self) -> String {
        self.file
            .chars()
            .filter(|c| !matches!(c, '<' | '>'))
            .map(|c| if c == '/' { '_' } else { c })
            .collect()
    }

    /// The last step's number, else `base`.
    pub const fn target(&self) -> u32 {
        match self.steps {
            [.., last] => last.to,
            [] => self.base,
        }
    }
}

/// What opening a store file ended in. One state, with a typed reason for each end.
#[derive(Clone, Debug, PartialEq)]
pub enum Opened {
    /// No file: made at the target.
    Fresh,
    /// Already at the target: nothing written.
    Current,
    /// Moved forward in one transaction. `backup` is None for a derived store.
    Migrated {
        from: u32,
        to: u32,
        backup: Option<Backup>,
    },
    /// Dropped and made again.
    Rebuilt {
        from: u32,
        why: RebuildWhy,
        backup: Option<Backup>,
    },
    /// Nothing written, nothing deleted; the store does not serve.
    Refused { found: u32, why: RefuseWhy },
}

#[derive(Clone, Debug, PartialEq)]
pub enum RebuildWhy {
    BelowBase,
    Newer,
    StepFailed {
        to: u32,
        error: String,
    },
    CheckFailed(String),
    Unreadable(String),
    /// `ratatoskr store reset`.
    Requested,
}

#[derive(Clone, Debug, PartialEq)]
pub enum RefuseWhy {
    NewerSource,
    BackupFailed(String),
    DiskFull,
    /// A file of another application (`PRAGMA application_id`).
    NotOurs(i32),
    /// A source store that a rebuild would empty, at hub start (design §9.3): `update` or `store reset` decides.
    WouldLoseData(RebuildWhy),
    /// The file at the path must be there with its tables ([`Cfg::must_exist`]), and is missing or empty.
    Missing(std::path::PathBuf),
    /// A source or live store whose schema number is not this program's, at a hub or process start: only the update
    /// migrates, in a copy of the store (design of the update's states, rule 4).
    NeedsUpdate,
}

/// The text of [`RefuseWhy::NeedsUpdate`] for the store FILE at schema FOUND, when this program reads READS: the one
/// text of the start of the hub, of each open and of the doctor.
pub fn needs_update(file: &str, found: u32, reads: u32) -> String {
    format!(
        "{file} has schema {found} and this program reads {reads}; only `drgnx update` changes it (`drgnx store apply` \
         when this version is installed already), so it is left as it is"
    )
}

impl Opened {
    /// A word for `doctor` and the logs.
    pub fn word(&self) -> &'static str {
        match self {
            Opened::Fresh => "fresh",
            Opened::Current => "current",
            Opened::Migrated { .. } => "migrated",
            Opened::Rebuilt { .. } => "rebuilt",
            Opened::Refused { .. } => "refused",
        }
    }
}

/// How a file is opened besides its schema.
#[derive(Clone, Copy, Debug)]
pub struct Cfg {
    pub file_mode: u32,
    /// How long an open waits for a file another connection holds ([`crate::Error::Busy`] after it).
    pub busy: std::time::Duration,
    /// A file that is missing or empty is refused ([`RefuseWhy::Missing`]), not made.
    pub must_exist: bool,
}

/// The wait of an open for a file another connection holds.
pub const BUSY: std::time::Duration = std::time::Duration::from_secs(5);

impl Default for Cfg {
    fn default() -> Self {
        Cfg {
            file_mode: 0o600,
            busy: BUSY,
            must_exist: false,
        }
    }
}

/// Open the file at PATH for writing under schema S: made, kept, migrated or made again (design §4.3, §4.4). The
/// connection is None only when the store is [`Opened::Refused`]. `Err` is for a failure the table has no row for.
pub fn open(
    b: &saman::Blocking,
    s: &Schema,
    path: &Path,
    install: &Install,
) -> Result<(Option<Connection>, Opened)> {
    open_with(b, s, path, install, Cfg::default())
}

/// [`open`] with the file's mode and sync setting (`open_store`).
pub fn open_with(
    b: &saman::Blocking,
    s: &Schema,
    path: &Path,
    install: &Install,
    cfg: Cfg,
) -> Result<(Option<Connection>, Opened)> {
    run::open_with(b, s, path, install, cfg)
}

/// PATH is a file of S that must be there, and its owner did not open it because NEEDED (the file, or one beside it) is
/// missing or empty: the outcome of this process's install says so ([`outcomes`]), as an open with [`Cfg::must_exist`] does.
pub fn missing(s: &Schema, path: &Path, needed: &Path) {
    run::refuse_missing(s, path, needed, &install(path));
}

/// Whether the file at PATH is missing or has no tables. Read-only.
pub(crate) fn holds_nothing(b: &saman::Blocking, path: &Path) -> Result<bool> {
    Ok(policy::probe(b, path)?.holds_nothing())
}

/// The counters of the store at PATH set as a way back needs them: each (key, value) of META written, and a new
/// `instance` when NEW_INSTANCE, so that a client reads all again. No schema step runs.
pub fn stamp(path: &Path, meta: &[(&str, &str)], new_instance: bool) -> Result<()> {
    let conn = run::rw_conn(path, BUSY)?;
    for (key, value) in meta {
        crate::set_meta(&conn, key, value)?;
    }
    if new_instance {
        crate::set_meta(&conn, "instance", &crate::new_instance())?;
    }
    Ok(())
}

/// The schema S at its target on CONN, an empty database (a fixture's, a unit test's, a file put in place while the hub
/// runs), in one transaction. A database that is not empty is `Error::Refused`.
pub fn make_on(conn: &mut Connection, s: &Schema) -> Result<()> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let tables: i64 = tx.query_row("select count(*) from sqlite_schema", [], |r| r.get(0))?;
    if tables != 0 {
        return Err(crate::Error::Refused("the database is not empty".into()));
    }
    tx.execute_batch(check::META_TABLE)?;
    tx.execute_batch(&(s.create)())?;
    let put = |key: &str, value: &str| {
        tx.execute(
            "insert or replace into meta(key, value) values (?1, ?2)",
            (key, value),
        )
    };
    put("schema", &s.target().to_string())?;
    // an owner whose `create` made the instance itself (hrafn: a UUID) keeps it
    tx.execute(
        "insert or ignore into meta(key, value) values ('instance', ?1)",
        [crate::new_instance()],
    )?;
    put("applied", "[]")?;
    tx.pragma_update(None, "application_id", APPLICATION_ID)?;
    Ok(tx.commit()?)
}

/// `ratatoskr store reset`: back up (source and live), drop and make the store again, whatever it holds.
pub fn reset(
    b: &saman::Blocking,
    s: &Schema,
    path: &Path,
    install: &Install,
    cfg: Cfg,
) -> Result<(Connection, Opened)> {
    run::reset(b, s, path, install, cfg)
}
