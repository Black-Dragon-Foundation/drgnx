//! `work.db` schema 16 → 17: the lifecycles' rows (work tracking w5, `norn::lifecycle`).
//!
//! The w5 lifecycle fills this step in (the old words and fields rewritten into each kind's state); until then it only
//! moves the schema number, so the steps after it (`migrate18`) have their starting schema.
//!
//! The move is one `BEGIN IMMEDIATE` transaction. A crash leaves schema 16 as it was.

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
        if schema.as_deref().map(str::trim) != Some("16") {
            return Ok(false);
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A schema-16 file moves to 17 once; a second move does nothing.
    #[test]
    fn sixteen_moves_to_seventeen_once() {
        let mut c = crate::store::tests::db16();
        assert!(upgrade(&mut c).unwrap());
        let schema: String = c
            .query_row("select value from kv where key = 'schema'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(schema, "17");
        assert!(!upgrade(&mut c).unwrap());
    }
}
