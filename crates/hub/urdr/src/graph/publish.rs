//! work.db's publish point (data-flow design §3, §8.5): after a batch's `COMMIT`, each write that changed rows is one
//! [`straumr::Change`] of the store `records`, whose version is the write's `tx` id.
//!
//! What a write changed is read where it is written, not asked of each writer: SQLite's update hook on the writer's
//! connection names every row an insert, update or delete touched ([`Touched`]), and a request that fails or panics
//! rolls its savepoint back and publishes nothing. The change names the entities by their id (`task:x`) and every other
//! row by `row:<table>:<rowid>`; a subscriber reads the store at the change's version for the rest. A write that touched
//! more rows than [`MAX_NAMED`] (an import) names none: the bus is told the store moved to that version, so every
//! subscriber resyncs, and none is made to hold a hundred thousand names.

use super::writer::Touched;
use rusqlite::Connection;
use std::collections::BTreeSet;

/// The store's name on the bus.
pub const STORE: &str = "records";

/// The most rows one change names.
pub const MAX_NAMED: usize = 2_000;

/// Tables the writer's own bookkeeping writes: no subscriber follows them.
fn quiet(table: &str) -> bool {
    matches!(table, "tx" | "entity_hist" | "link_stat" | "excise_log")
        || table.starts_with("entity_fts")
        || table.starts_with("entity_vec")
        || table.starts_with("sqlite_")
}

/// work.db's instance: `meta.instance`, made with the file (norn's `make`), new when the file is made again.
pub(super) fn instance(conn: &Connection) -> Option<String> {
    conn.query_row("select value from meta where key = 'instance'", [], |r| {
        r.get(0)
    })
    .ok()
}

/// The newest `tx` the file holds: the store's version.
pub(super) fn head(conn: &Connection) -> u64 {
    let id: Option<i64> = conn
        .query_row("select max(id) from tx", [], |r| r.get(0))
        .ok()
        .flatten();
    u64::try_from(id.unwrap_or(0)).unwrap_or(0)
}

/// Whether the hook's table is one a change names.
pub(super) fn named(table: &str) -> bool {
    !quiet(table)
}

/// The one change of write TX, committed: what it touched (TOUCHED), read as ids on CONN (the committed file). The
/// transition of the batch's commit, run on the writer thread after `COMMIT`; it never waits for a subscriber.
pub(super) fn transition(bus: &straumr::Bus, conn: &Connection, tx: i64, touched: &Touched) {
    let Some(instance) = instance(conn) else {
        return;
    };
    // a write that kept its tx row and touched nothing a change names (a keyed one, whose row holds its answer, or one
    // that wrote only bookkeeping) is still a version: the counter never skips, so no subscriber resyncs. A write without
    // a req that changed no row keeps no tx row and never comes here (the writer's `one`).
    let version = u64::try_from(tx).unwrap_or(0);
    let store = straumr::StoreId::from(STORE);
    if touched.rows.len() > MAX_NAMED {
        // too many to name: the store is at this version, and every subscriber reads it again
        bus.register(store, &instance, version);
        return;
    }
    let mut ids = BTreeSet::new();
    for (table, rowid) in &touched.rows {
        if table == "entity" {
            let id: rusqlite::Result<String> =
                conn.query_row("select id from entity where n = ?1", [rowid], |r| r.get(0));
            if let Ok(id) = id {
                ids.insert(id);
            }
        } else {
            ids.insert(format!("row:{table}:{rowid}"));
        }
    }
    bus.publish(straumr::Change::new(
        store,
        instance,
        version,
        None,
        straumr::Delta::Records { ids },
    ));
}
