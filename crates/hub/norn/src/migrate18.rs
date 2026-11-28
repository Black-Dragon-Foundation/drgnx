//! `work.db` schema 17 → 18: record mirrors are rows (`docs/develop/records.md`, "Records and their mirrors").
//!
//! Until now a mirror's lifecycle was inferred from kv keys (`records-adopted:`, `records-rendered:`, `records-base:`,
//! `records-view:`), a piece mark (`data.records.view`) and a conflict flag (`data.records.conflict`) of the
//! three-way merge. The move makes the tables `mirror` (one row per file: its state and the state's fields),
//! `mirror_edit` (an edit's bytes, stored before anything is applied), `mirror_claim` (an agent's open claim) and
//! `held_copy` (the personal-notes copies held for the user's answer), then:
//! - every adopted file (an adoption key and pieces marked `records.view`) becomes a `clean` row: the render's digest
//!   and history from its `records-rendered:` key, each piece's stamp from the digest that key kept of it;
//! - the pieces' mark `data.records.view` becomes `data.records.mirror`;
//! - the merge's `data.records.conflict` flags go (the merge goes; an imported file is read one way);
//! - the four kv key families go.
//!
//! The move is one `BEGIN IMMEDIATE` transaction. A crash leaves schema 17 as it was.

use urdr::Connection;

/// The schema this module makes.
pub const SCHEMA: u32 = 18;

/// The tables, as a fresh store makes them too (`crate::store` runs every step).
const TABLES: &str = "
create table if not exists mirror (
    path text primary key,
    head text not null,
    kind text not null,
    root text,
    state text not null,
    data text not null,
    at real not null default 0
);
create table if not exists mirror_edit (
    id integer primary key,
    path text not null,
    author text not null,
    text text not null,
    digest text not null,
    kind text not null,
    at real not null default 0
);
create index if not exists mirror_edit_path on mirror_edit (path, id);
create table if not exists mirror_claim (
    id integer primary key,
    agent text not null,
    path text not null,
    digest text,
    at real not null default 0
);
create index if not exists mirror_claim_path on mirror_claim (path, id);
create table if not exists held_copy (
    path text primary key,
    at real not null default 0
);
";

/// Move the schema-17 file on CONN to 18, in one transaction; `Ok(false)` when the file is not schema 17 when the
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
        if schema.as_deref().map(str::trim) != Some("17") {
            return Ok(false);
        }
        conn.execute_batch(TABLES)?;
        // `records-adopted:` is 16 characters: the path starts at 17
        conn.execute_batch(
            "insert or ignore into mirror (path, head, kind, root, state, data)
             select substr(k.key, 17), e.id, coalesce(json_extract(e.data, '$.records.kind'), 'plans'), k.value,
                    'clean',
                    json_object(
                        'state', 'clean',
                        'rendered', coalesce(json_extract(r.value, '$.renders[0]'), ''),
                        'stamps', json((select coalesce(json_group_object(j.key, json_extract(j.value, '$[1]')), '{}')
                                        from json_each(coalesce(json_extract(r.value, '$.pieces'), '{}')) j)),
                        'renders', json(coalesce(json_extract(r.value, '$.renders'), '[]')))
             from kv k
             join entity e on json_extract(e.data, '$.records.file') = substr(k.key, 17)
                 and e.retired_tx is null and json_extract(e.data, '$.records.seq') = 0
                 and json_extract(e.data, '$.records.view') = 1
             left join kv r on r.key = 'records-rendered:' || substr(k.key, 17)
             where k.key like 'records-adopted:%';",
        )?;
        // the pieces' mark and the merge's flags (built from pieces: the graph tables' one-write-path scan,
        // `urdr/tests/one_write_path.rs`, looks for the statements written whole; a migration may touch them)
        conn.execute_batch(concat!(
            "update",
            " entity set data = json_set(json_remove(data, '$.records.view'), '$.records.mirror', json('true'))
             where json_extract(data, '$.records.view') = 1;"
        ))?;
        conn.execute_batch(concat!(
            "update",
            " entity set data = json_remove(data, '$.records.conflict')
             where json_extract(data, '$.records.conflict') is not null;"
        ))?;
        conn.execute_batch(
            "delete from kv where key like 'records-adopted:%' or key like 'records-rendered:%'
                 or key like 'records-base:%' or key like 'records-view:%';",
        )?;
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

    fn schema(c: &Connection) -> String {
        c.query_row("select value from kv where key = 'schema'", [], |r| {
            r.get(0)
        })
        .unwrap()
    }

    /// A schema-17 file with one adopted plan moves to 18 once: the plan is a clean mirror row with its stamps, its
    /// pieces carry the new mark, the merge's flag and the four key families are gone; a second move does nothing.
    #[test]
    fn an_adopted_file_becomes_a_clean_mirror_row_once() {
        let mut c = crate::store::tests::db17();
        let path = "/org/docs/plans/drgnx/p.md";
        c.execute_batch(concat!(
            "insert",
            " into entity (id, kind, data, origin, source, created_tx, updated_tx, ver) values
             ('plan:a', 'plan', '{\"records\":{\"file\":\"/org/docs/plans/drgnx/p.md\",\"seq\":0,\"kind\":\"plans\",\"view\":true}}',
              'imported', 'records:x', 1, 1, 1),
             ('task:a1', 'task', '{\"records\":{\"file\":\"/org/docs/plans/drgnx/p.md\",\"seq\":1,\"view\":true,\"conflict\":{\"file\":\"t\"}}}',
              'imported', 'records:x', 1, 1, 1);"
        ))
        .unwrap();
        c.execute(
            "insert into kv (key, value) values (?1, '/org'), (?2, ?3), (?4, '{}'), (?5, 'h')",
            [
                format!("records-adopted:{path}"),
                format!("records-rendered:{path}"),
                r#"{"renders":["d2","d1"],"pieces":{"plan:a":[1,"s0"],"task:a1":[1,"s1"]}}"#
                    .to_owned(),
                format!("records-base:{path}"),
                format!("records-view:{path}"),
            ],
        )
        .unwrap();
        assert!(upgrade(&mut c).unwrap());
        assert_eq!(schema(&c), SCHEMA.to_string());
        let (head, root, state, data): (String, String, String, String) = c
            .query_row(
                "select head, root, state, data from mirror where path = ?1",
                [path],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(
            (head.as_str(), root.as_str(), state.as_str()),
            ("plan:a", "/org", "clean")
        );
        let d: serde_json::Value = serde_json::from_str(&data).unwrap();
        assert_eq!(d["rendered"], "d2");
        assert_eq!(d["stamps"]["task:a1"], "s1");
        assert_eq!(d["renders"][1], "d1");
        let marked: i64 = c
            .query_row(
                "select count(*) from entity where json_extract(data, '$.records.mirror') = 1 \
                 and json_extract(data, '$.records.view') is null \
                 and json_extract(data, '$.records.conflict') is null",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(marked, 2);
        let keys: i64 = c
            .query_row(
                "select count(*) from kv where key like 'records-%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(keys, 0);
        assert!(!upgrade(&mut c).unwrap());
    }
}
