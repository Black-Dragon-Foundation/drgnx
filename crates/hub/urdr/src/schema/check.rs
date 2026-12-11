//! The schema check: the normalized `sqlite_schema` of a file against the one that `create` makes on an empty
//! in-memory database. An `ALTER TABLE` changes a table's stored SQL text, so tables are compared by their columns and
//! keys, and the other objects by their SQL with the white space folded.

use super::{NumberIn, Schema};
use crate::{Connection, Result};

/// The `meta` table the manager makes in a file whose number is kept there.
pub(super) const META_TABLE: &str =
    "create table if not exists meta(key text primary key, value text not null)";

/// An in-memory database with the schema that `create` makes (and `meta`).
pub(super) fn fresh(s: &Schema) -> Result<Connection> {
    let conn = Connection::open_in_memory()?;
    if s.number == NumberIn::Meta {
        conn.execute_batch(META_TABLE)?;
    }
    conn.execute_batch(&(s.create)())?;
    Ok(conn)
}

fn fold(sql: &str) -> String {
    sql.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Every table, index, view and trigger of CONN, one line each, in a fixed order. The shadow tables of a virtual table
/// are its own: they are compared as the tables they are.
pub fn normalized(conn: &Connection) -> Result<Vec<String>> {
    let mut objects = conn.prepare(
        "select type, name, coalesce(sql, '') from sqlite_schema where name not like 'sqlite_%' order by type, name",
    )?;
    let rows: Vec<(String, String, String)> = objects
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<std::result::Result<_, _>>()?;
    let mut out = Vec::with_capacity(rows.len());
    for (kind, name, sql) in rows {
        if kind == "table" {
            let mut cols = conn.prepare(
                "select name, type, \"notnull\", coalesce(dflt_value, ''), pk, hidden from pragma_table_xinfo(?1) order by cid",
            )?;
            let cols: Vec<String> = cols
                .query_map([&name], |r| {
                    Ok(format!(
                        "{}:{}:{}:{}:{}:{}",
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, i64>(4)?,
                        r.get::<_, i64>(5)?
                    ))
                })?
                .collect::<std::result::Result<_, _>>()?;
            let mut fks = conn.prepare(
                "select \"from\", \"table\", coalesce(\"to\", ''), on_update, on_delete from pragma_foreign_key_list(?1) order by id, seq",
            )?;
            let fks: Vec<String> = fks
                .query_map([&name], |r| {
                    Ok(format!(
                        "{}>{}.{} {} {}",
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?
                    ))
                })?
                .collect::<std::result::Result<_, _>>()?;
            let virt = sql.to_ascii_lowercase().starts_with("create virtual");
            out.push(format!(
                "table {name} [{}] fk[{}]{}",
                cols.join(","),
                fks.join(","),
                if virt { " virtual" } else { "" }
            ));
        } else {
            out.push(format!("{kind} {name} {}", fold(&sql)));
        }
    }
    Ok(out)
}

/// The schema of CONN is the one `create` makes.
pub(super) fn matches_create(conn: &Connection, s: &Schema) -> Result<Option<String>> {
    let have = normalized(conn)?;
    let want = normalized(&fresh(s)?)?;
    if have == want {
        return Ok(None);
    }
    let missing: Vec<&String> = want.iter().filter(|w| !have.contains(w)).collect();
    let extra: Vec<&String> = have.iter().filter(|h| !want.contains(h)).collect();
    Ok(Some(format!(
        "the schema differs from the one `create` makes: missing {missing:?}, extra {extra:?}"
    )))
}

/// The committed dump of S at its target (the file `schema/<file>/<N>.sql`): the SQL of every object in creation order,
/// without `meta` and without the shadow tables of a virtual table.
pub fn dump_of(s: &Schema) -> Result<String> {
    let conn = fresh(s)?;
    let mut st = conn.prepare(
        "select name, sql from sqlite_schema where sql is not null and name not like 'sqlite_%' order by rowid",
    )?;
    let rows: Vec<(String, String)> = st
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<std::result::Result<_, _>>()?;
    let virtuals: Vec<String> = rows
        .iter()
        .filter(|(_, sql)| sql.to_ascii_lowercase().starts_with("create virtual"))
        .map(|(n, _)| format!("{n}_"))
        .collect();
    let mut out = format!(
        "-- drgnx schema dump: {} at {} (cargo test with UPDATE_SCHEMA_DUMPS=1 writes it)\n",
        s.file,
        s.target()
    );
    for (name, sql) in rows {
        if (s.number == NumberIn::Meta && name == "meta")
            || virtuals.iter().any(|v| name.starts_with(v.as_str()))
        {
            continue;
        }
        out.push_str(&sql);
        out.push_str(";\n");
    }
    Ok(out)
}
