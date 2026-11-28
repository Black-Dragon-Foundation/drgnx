//! `work.db` schema 18 → 20: task rows no state reads become states (work tracking, births).
//!
//! Before births the records importer wrote a file's word straight into a task's `status` (a bare `waiting`, with no
//! `on` and no bound). Such a row is one `norn::lifecycle::task::of_ent` refuses (`Corrupt`). The move rewrites each
//! through the same mapping a birth uses (`task::of_file`): a wait word is `open`, the word and its reason kept in
//! `data.records` for the views; and writes one `task` event per row (`op` `migrate`, with [`WHY`]). After it, a row
//! no state reads is refused everywhere, with no special case.
//!
//! Schema 19 is Hrafn's step (`task/hrafn-h5`); until it is in, this step moves 18 to 20 ([`FROM`]), and the merge that
//! brings both sets [`FROM`] to 19 and adds 19 to the steps.
//!
//! The entity rows are written through urdr (one tx of the hub's, `migrate20`), so their history keeps the move. The
//! move is one `BEGIN IMMEDIATE` transaction. A crash leaves the file as it was.

use std::sync::Arc;

use serde_json::json;
use urdr::Connection;
use urdr::graph::entity::{self, Changes};
use urdr::graph::guard::Guard;
use urdr::graph::{Class, Tx, TxMeta, WriteError};

use crate::lifecycle::task;

/// The schema this module makes.
pub const SCHEMA: u32 = 20;

/// The schema it moves from.
pub const FROM: u32 = 18;

/// The reason on the event of each row the move rewrites.
pub const WHY: &str = "stored before births: its word read through the file's mapping";

/// Move the file on CONN from [`FROM`] to [`SCHEMA`], in one transaction; `Ok(false)` when it is not at [`FROM`] when
/// the transaction holds the lock (another process moved it, or it is another schema): nothing is done.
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
        if schema.as_deref().map(str::trim) != Some(FROM.to_string().as_str()) {
            return Ok(false);
        }
        rows(conn)?;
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

/// A refused write of the move as the step's error (the guard never refuses the hub's own tx: a refusal is a bug).
fn sql_err(e: WriteError) -> urdr::SqliteError {
    urdr::SqliteError::ToSqlConversionFailure(Box::new(std::io::Error::other(e.to_string())))
}

/// The task rows no state reads, rewritten in the open transaction.
fn rows(conn: &mut Connection) -> Result<(), urdr::SqliteError> {
    let ids: Vec<i64> = {
        let mut st = conn.prepare(
            "select n from entity where retired_tx is null and kind = 'task' \
             and json_extract(data, '$.job') is null order by n",
        )?;
        st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?
    };
    // the changes first: a file with nothing to move gets no tx row
    let mut moves = Vec::new();
    for n in ids {
        if let Some(e) = entity::by_n(conn, n)?
            && let Some(m) = task::of_unread_row(&e)
        {
            moves.push((e, m));
        }
    }
    if moves.is_empty() {
        return Ok(());
    }
    let last: f64 = conn.query_row("select coalesce(max(at), 0) from tx", [], |r| r.get(0))?;
    let at = last.max(
        stund::wall()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64()),
    );
    let mut guard = Guard::default();
    crate::grants::register(&mut guard);
    let meta = TxMeta::new("hub", Class::System, "migrate20");
    let mut tx = Tx::in_rule(conn, meta, at, Arc::new(guard))?;
    let hub = crate::lifecycle::hub();
    for (e, (to, patch)) in moves {
        entity::update(
            &mut tx,
            e.n,
            None,
            Changes {
                status: Some(Some(to.word().to_owned())),
                data_patch: Some(patch),
                ..Changes::default()
            },
        )
        .map_err(sql_err)?;
        let title = e.title.clone().unwrap_or_default();
        crate::tracker::task_event(
            &mut tx,
            &hub,
            &format!("migrate {}: {title}", e.id),
            &e.id,
            &json!({"op": "migrate", "id": e.id, "ver": e.ver + 1, "state": to.word(), "why": WHY,
                    "was": e.status}),
        )
        .map_err(sql_err)?;
    }
    tx.release_in_rule()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema(c: &Connection) -> String {
        c.query_row("select value from kv where key = 'schema'", [], |r| {
            r.get(0)
        })
        .unwrap()
    }

    /// An imported task stored as a bare `waiting` (no `on`, no bound) moves once: it is `open`, its `data.state` the
    /// open state's, the word and its reason kept in `data.records`, and one `task` event says why; a task a state
    /// reads is left alone, and a second move does nothing.
    #[test]
    fn a_bare_waiting_task_becomes_open_with_its_word_kept_once() {
        let mut c = crate::store::tests::db18();
        c.execute_batch(concat!(
            "insert",
            " into entity (id, kind, status, data, origin, source, created_tx, updated_tx, ver) values
             ('task:w', 'task', 'waiting',
              '{\"status_reason\":\"on the desktop\",\"records\":{\"file\":\"/org/docs/plans/p.md\",\"seq\":1}}',
              'imported', 'records:x', 1, 1, 1),
             ('task:o', 'task', 'open', '{\"state\":{\"by\":null,\"card\":null,\"on\":null,\"until\":null,\"why\":null}}',
              'recorded', null, 1, 1, 1);"
        ))
        .unwrap();
        assert!(upgrade(&mut c).unwrap());
        assert_eq!(schema(&c), SCHEMA.to_string());
        let (status, word, reason, state): (String, String, String, String) = c
            .query_row(
                "select status, json_extract(data, '$.records.status_word'), \
                 json_extract(data, '$.records.status_reason'), json_type(data, '$.state') \
                 from entity where id = 'task:w'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(
            (
                status.as_str(),
                word.as_str(),
                reason.as_str(),
                state.as_str()
            ),
            ("open", "waiting", "on the desktop", "object")
        );
        let e = entity::by_id(&c, "task:w").unwrap().unwrap();
        assert_eq!(task::of_ent(&e), Ok(task::State::Open));
        let events: Vec<(String, String)> = c
            .prepare(
                "select task, json_extract(data, '$.why') from event where kind = 'task' \
                 and json_extract(data, '$.op') = 'migrate'",
            )
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(events, [("task:w".to_owned(), WHY.to_owned())]);
        let o = entity::by_id(&c, "task:o").unwrap().unwrap();
        assert_eq!(o.ver, 1, "a task a state reads is untouched");
        assert!(!upgrade(&mut c).unwrap());
    }
}
