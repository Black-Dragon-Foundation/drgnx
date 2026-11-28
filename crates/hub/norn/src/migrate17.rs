//! `work.db` schema 16 → 17: `entity_vec_skip`, the entities a model's round may not send (Hrafn batch 5, F6).
//!
//! An entity the deny-list keeps from the provider was listed as stale by every round and counted as denied for ever.
//! Now the round records it once: a row `(n, model, ver, reason)` says that entity N at version VER is skipped for the
//! fingerprint MODEL, and `urdr::graph::search::vec_stale` passes over an entity whose row names its current version
//! (an edit is a new version: the entity is looked at again). One writer: the entity round (`muninn::embed`).
//!
//! The move is one `BEGIN IMMEDIATE` transaction: the table made, then `schema = 17`. A crash leaves schema 16 as it
//! was.

use urdr::Connection;

/// The schema this module makes.
pub const SCHEMA: u32 = 17;

/// Move the schema-16 file on CONN to 17, in one transaction; `Ok(false)` when the file is not schema 16 when the
/// transaction holds the lock (another process moved it, or it is another schema): nothing is done.
pub fn upgrade(conn: &mut Connection) -> Result<bool, urdr::SqliteError> {
    conn.execute_batch("begin immediate")?;
    let out = (|| {
        let schema: Option<String> = conn
            .query_row("select value from kv where key = 'schema'", [], |r| {
                r.get(0)
            })
            .map(Some)
            .or_else(|e| match e {
                urdr::SqliteError::QueryReturnedNoRows => Ok(None),
                e => Err(e),
            })?;
        if schema.as_deref().map(str::trim) != Some(&(SCHEMA - 1).to_string()) {
            return Ok(false);
        }
        conn.execute_batch(urdr::graph::schema::ENTITY_VEC_SKIP_DDL)?;
        conn.execute(
            "insert or replace into kv (key, value) values ('schema', ?1)",
            [SCHEMA.to_string()],
        )?;
        Ok(true)
    })();
    match out {
        Ok(done) => {
            conn.execute_batch("commit").inspect_err(|_| {
                crate::rollback(conn);
            })?;
            Ok(done)
        }
        Err(e) => {
            crate::rollback(conn);
            Err(e)
        }
    }
}
