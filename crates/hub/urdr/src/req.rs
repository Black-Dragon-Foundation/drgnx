//! Idempotent commands (data-flow design §8.2) for the stores that are not the graph: every command carries `(actor,
//! req)`, and a duplicate (a replayed frame, a cursor resume, an outbox replay) returns the first outcome and changes
//! nothing. The graph keeps this in `tx_req`; this is the same for runtime.db and history.db.
//!
//! A store takes it by adding [`SCHEMA`] to its migrations. Its transition asks [`seen`] first; when it commits, it calls
//! [`keep`] in the same transaction with the outcome, so a crash never leaves a command done and unremembered.

use crate::{Connection, Result};
use rusqlite::OptionalExtension;

/// The table, for a store's migrations. `store` names the owner, so one table serves a file that has several.
pub const SCHEMA: &str = "create table req(store text not null, actor text not null, req text not null, \
     body text not null, at integer not null, primary key(store, actor, req)) without rowid; \
     create index req_at on req(store, at);";

/// The outcome kept for `(ACTOR, REQ)` of STORE, when the command was made before.
pub fn seen(c: &Connection, store: &str, actor: &str, req: &str) -> Result<Option<String>> {
    Ok(c.query_row(
        "select body from req where store = ?1 and actor = ?2 and req = ?3",
        [store, actor, req],
        |r| r.get(0),
    )
    .optional()?)
}

/// Keeps BODY as the outcome of `(ACTOR, REQ)`, in the caller's transaction C. The first outcome stays: keeping twice
/// changes nothing.
pub fn keep(
    c: &Connection,
    store: &str,
    actor: &str,
    req: &str,
    body: &str,
    at: u64,
) -> Result<()> {
    c.execute(
        "insert or ignore into req(store, actor, req, body, at) values (?1, ?2, ?3, ?4, ?5)",
        (store, actor, req, body, at as i64),
    )?;
    Ok(())
}

/// Every outcome STORE kept, as `(actor, req, body, at)`: what a store that decides from memory reads at its start.
pub fn all(c: &Connection, store: &str) -> Result<Vec<(String, String, String, u64)>> {
    let mut st = c.prepare("select actor, req, body, at from req where store = ?1")?;
    let rows = st.query_map([store], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, i64>(3)?.max(0) as u64,
        ))
    })?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

/// Drops STORE's outcomes older than BEFORE; how many went. A request older than that is no longer a duplicate the
/// transport can send.
pub fn prune(c: &Connection, store: &str, before: u64) -> Result<usize> {
    Ok(c.execute(
        "delete from req where store = ?1 and at < ?2",
        (store, before as i64),
    )?)
}

/// [`prune`] for every store of the file: the outcomes older than BEFORE go, whoever's they are. How many went.
pub fn prune_all(c: &Connection, before: u64) -> Result<usize> {
    Ok(c.execute("delete from req where at < ?1", [before as i64])?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(SCHEMA).unwrap();
        c
    }

    // [D] pure
    #[test]
    fn a_duplicate_finds_the_first_outcome_and_the_first_stays() {
        let c = conn();
        assert_eq!(seen(&c, "history", "a", "1").unwrap(), None);
        keep(&c, "history", "a", "1", "first", 10).unwrap();
        keep(&c, "history", "a", "1", "second", 11).unwrap();
        assert_eq!(
            seen(&c, "history", "a", "1").unwrap().as_deref(),
            Some("first")
        );
        assert_eq!(
            seen(&c, "history", "b", "1").unwrap(),
            None,
            "another actor"
        );
        assert_eq!(seen(&c, "jobs", "a", "1").unwrap(), None, "another store");
    }

    // [D] pure
    #[test]
    fn prune_drops_only_the_old_outcomes_of_the_store() {
        let c = conn();
        keep(&c, "history", "a", "1", "x", 10).unwrap();
        keep(&c, "history", "a", "2", "y", 500).unwrap();
        keep(&c, "jobs", "a", "1", "z", 10).unwrap();
        assert_eq!(prune(&c, "history", 100).unwrap(), 1);
        assert!(seen(&c, "history", "a", "1").unwrap().is_none());
        assert!(seen(&c, "history", "a", "2").unwrap().is_some());
        assert!(seen(&c, "jobs", "a", "1").unwrap().is_some());
    }

    // [D] pure (hub supervisor design, S4): the retention of every store of the file drops the outcomes older than the
    // cut (the clients' retry horizon) and keeps the ones inside it
    #[test]
    fn req_retention_keeps_the_retry_horizon() {
        let c = conn();
        keep(&c, "history", "a", "1", "x", 10).unwrap();
        keep(&c, "history", "a", "2", "y", 500).unwrap();
        keep(&c, "jobs", "a", "1", "z", 10).unwrap();
        assert_eq!(prune_all(&c, 100).unwrap(), 2, "both stores' old ones");
        assert!(seen(&c, "history", "a", "1").unwrap().is_none());
        assert!(seen(&c, "jobs", "a", "1").unwrap().is_none());
        assert!(
            seen(&c, "history", "a", "2").unwrap().is_some(),
            "inside the horizon"
        );
    }
}
