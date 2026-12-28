//! `<state>/hub/decisions.db`: what the user decided in the hub, kept across an update that makes `runtime.db` again. A
//! source store: an update moves the file forward and never makes it again (`runtime.db`, a live store, is made again by
//! an update that changes its schema, and loses what it held).
//!
//! One table, `decision(kind, name, body)`, with these kinds ([`OVERRIDE`], [`BUDGET`], [`APPROVAL`]):
//!
//! - `override`: the editor's set of runtime settings (`name` is `global` or the project), JSON (`hattr::overrides`);
//! - `budget`: the budgets' limits, spend and meters (`name` is `all`), JSON (`stjorn::budget`);
//! - `approval`: the user's approval of a plugin (`name` is the plugin), JSON (`stjorn::plugins`).
//!
//! This module is the one writer of the table: each owner reads and writes its own kind through [`get`], [`put`],
//! [`del`] and [`all`], and takes over what an older hub kept in `runtime.db` with its own one-time carry-over.

use runstav::stores::{Kind, Stores};
#[cfg(any(test, feature = "test-support"))]
use std::path::Path;

/// The kind of the editor's settings sets.
pub const OVERRIDE: &str = "override";
/// The kind of the budgets' kept state.
pub const BUDGET: &str = "budget";
/// The kind of the plugin approvals.
pub const APPROVAL: &str = "approval";

/// The one table.
const TABLES: &str = "\
create table decision(kind text not null, name text not null, body text not null, primary key(kind, name)) without rowid;";

fn create() -> String {
    TABLES.to_string()
}

/// `decisions.db`'s schema chain: a source store (the user's decisions), the number in `meta.schema`.
pub static SCHEMA: urdr::Schema = urdr::Schema {
    file: "decisions.db",
    place: urdr::schema::Place::One(urdr::schema::Root::State, "hub/decisions.db"),
    class: urdr::schema::Class::Source,
    base: 1,
    create,
    steps: &[],
    refill: urdr::schema::Refill::None,
    commit: None,
};

inventory::submit!(urdr::schema::Registered(&SCHEMA));

/// Open (or make) `decisions.db` in HUB_DIR on its own store thread (0600, WAL, `synchronous=NORMAL`: a commit makes no
/// flush, the store's sync thread does), made or moved forward by its schema.
#[cfg(any(test, feature = "test-support"))]
pub fn open(b: &saman::Blocking, hub_dir: &Path) -> villa::Result<(urdr::Store, urdr::Handle)> {
    open_on(b, hub_dir, &urdr::disk::Disks::default())
}

/// [`open`] with the store on DISKS (the hub's: one pressure for each disk of its stores).
#[cfg(any(test, feature = "test-support"))]
pub fn open_on(
    b: &saman::Blocking,
    hub_dir: &Path,
    disks: &urdr::disk::Disks,
) -> villa::Result<(urdr::Store, urdr::Handle)> {
    open_at(b, &Stores::under(hub_dir), disks)
}

/// Open `decisions.db` where STORES has it ([`Stores::to_open`]), on its own store thread, with the store on DISKS
/// (the hub's: one pressure for each disk of its stores).
pub fn open_at(
    b: &saman::Blocking,
    stores: &Stores,
    disks: &urdr::disk::Disks,
) -> villa::Result<(urdr::Store, urdr::Handle)> {
    let path = stores.to_open(b, Kind::Decisions)?;
    let spec = urdr::StoreSpec {
        path: path.clone(),
        mode: urdr::Mode::ReadWrite { file_mode: 0o600 },
        must_exist: stores.must_exist(Kind::Decisions),
        schema: Some(&SCHEMA),
    };
    urdr::Store::spawn_on(b, spec, disks, saman::beat::Health::Shown).map_err(|e| match e {
        urdr::Error::Busy { .. } => {
            villa::Error::unavailable(format!("cannot open {}: {e}", path.display()))
        }
        e => villa::Error::io(format!("cannot open {}: {e}", path.display())),
    })
}

/// The row KIND/NAME's body, if there is one.
pub async fn get(db: &urdr::Handle, kind: &'static str, name: &str) -> Option<String> {
    let owned = name.to_owned();
    let got = db
        .read(move |c| {
            match c.query_row(
                "select body from decision where kind = ?1 and name = ?2",
                (kind, owned),
                |r| r.get(0),
            ) {
                Ok(v) => Ok(Some(v)),
                Err(urdr::SqliteError::QueryReturnedNoRows) => Ok(None),
                Err(e) => Err(e.into()),
            }
        })
        .await;
    match got {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(kind, name, "decisions.db does not read: {e}");
            None
        }
    }
}

/// Every row of KIND, `(name, body)`, by name; none when the file does not read.
pub async fn all(db: &urdr::Handle, kind: &'static str) -> Vec<(String, String)> {
    let got = db
        .read(move |c| {
            let mut st =
                c.prepare("select name, body from decision where kind = ?1 order by name")?;
            let rows = st
                .query_map([kind], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await;
    match got {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(kind, "decisions.db does not read: {e}");
            Vec::new()
        }
    }
}

/// The row KIND/NAME is BODY (replacing one); whether it was written (a failure is told in the log).
pub async fn put(db: &urdr::Handle, kind: &'static str, name: &str, body: &str) -> bool {
    let (n, b) = (name.to_owned(), body.to_owned());
    match db
        .write(move |c| {
            Ok(c.execute(
                "insert or replace into decision(kind, name, body) values (?1, ?2, ?3)",
                (kind, n, b),
            )?)
        })
        .await
    {
        Ok(_) => true,
        Err(e) => {
            tracing::warn!(kind, name, "cannot write decisions.db: {e}");
            false
        }
    }
}

/// Every `(name, body)` of ROWS is a row of KIND, all in one transaction (a carry-over); whether they were written.
pub async fn put_many(db: &urdr::Handle, kind: &'static str, rows: Vec<(String, String)>) -> bool {
    match db
        .write(move |c| {
            for (name, body) in &rows {
                c.execute(
                    "insert or replace into decision(kind, name, body) values (?1, ?2, ?3)",
                    (kind, name, body),
                )?;
            }
            Ok(())
        })
        .await
    {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!(kind, "cannot write decisions.db: {e}");
            false
        }
    }
}

/// The row KIND/NAME gone: whether it was there.
pub async fn del(db: &urdr::Handle, kind: &'static str, name: &str) -> bool {
    let n = name.to_owned();
    match db
        .write(move |c| {
            Ok(c.execute(
                "delete from decision where kind = ?1 and name = ?2",
                (kind, n),
            )?)
        })
        .await
    {
        Ok(n) => n > 0,
        Err(e) => {
            tracing::warn!(kind, name, "cannot write decisions.db: {e}");
            false
        }
    }
}

/// Whether the file holds a row of KIND: a carry-over takes the old rows only into a kind that has none. A file that does
/// not read says yes, so nothing is taken over it.
pub async fn holds(db: &urdr::Handle, kind: &'static str) -> bool {
    db.read(move |c| {
        Ok(c.query_row(
            "select exists(select 1 from decision where kind = ?1)",
            [kind],
            |r| r.get::<_, bool>(0),
        )?)
    })
    .await
    .unwrap_or_else(|e| {
        tracing::warn!(kind, "decisions.db does not read: {e}");
        true
    })
}

/// STORE's thread stopped and joined, on a blocking thread (never a blocking stop on the runtime), so the next open of
/// the file finds no thread on it (a dropped store only queues its stop). For the tests that start a store again.
pub async fn end(store: urdr::Store) {
    saman::spawn_blocking("a store ends", move |_b| store.shutdown())
        .await
        .unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;
    use runstav::stores::Numbers;

    /// The two stores of this crate, each with a number of its own: the file is made in that folder, and none beside it.
    #[test]
    fn a_store_opens_in_the_folder_of_its_number() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let numbers = Numbers::WITHOUT_STATE_FILE
                .with(Kind::Decisions, 2)
                .with(Kind::Runtime, 5);
            let stores = Stores::at(d.path(), d.path(), numbers);
            for kind in [Kind::Decisions, Kind::Runtime] {
                eitri::fs::create_dir_all(b, stores.folder(kind)).unwrap();
            }
            let disks = urdr::disk::Disks::default();
            let missing = open_at(b, &stores, &disks).map(drop).unwrap_err();
            let file = stores.file(Kind::Decisions);
            assert!(
                missing.message().contains(&*file.to_string_lossy()),
                "{missing}"
            );
            assert!(crate::runtime_db::open_at(b, &stores, &disks).is_err());
            for kind in [Kind::Decisions, Kind::Runtime] {
                assert!(!eitri::fs::present(b, stores.file(kind)), "none is made");
            }
            // each as an update makes it, in its own folder
            open(b, &stores.folder(Kind::Decisions))
                .unwrap()
                .0
                .shutdown();
            crate::runtime_db::open(b, &stores.folder(Kind::Runtime))
                .unwrap()
                .0
                .shutdown();
            let (decisions, _h) = open_at(b, &stores, &disks).unwrap();
            let (runtime, _r) = crate::runtime_db::open_at(b, &stores, &disks).unwrap();
            for kind in [Kind::Decisions, Kind::Runtime] {
                assert!(eitri::fs::present(b, stores.file(kind)), "{kind:?}");
                assert!(
                    !eitri::fs::present(b, Stores::under(d.path()).file(kind)),
                    "{kind:?} at number 0"
                );
            }
            decisions.shutdown();
            runtime.shutdown();
        })
        .unwrap();
    }
}
