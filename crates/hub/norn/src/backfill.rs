//! Schema 25: an entity that was made without a project gets the one its own facts name (its scope, the record it
//! was made from, the file it was read from, its worktree, else its session), and one that no fact places stays without
//! and is counted ([`unplaced`]).  It never guesses.  The step itself marks the hub's own records (`hub`) and leaves
//! `meta.backfill`; the writer's opening rule runs this once, before the first request.  The pass also makes each
//! memory's title from its name and description, through the memory writer.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;
use urdr::Connection;
use urdr::graph::entity::{self, Changes, Home};
use urdr::graph::guard::Guard;
use urdr::graph::{Class, Tx, TxMeta};

use crate::project;
use crate::write::meta;

/// The `meta` key the schema step leaves.
pub(crate) const PENDING: &str = "backfill";

/// The records that are of no project and not the hub's: how many of each kind.
pub fn unplaced(conn: &Connection) -> Result<BTreeMap<String, i64>, urdr::SqliteError> {
    let mut st = conn.prepare(
        "select kind, count(*) from entity where project is null and hub = 0 and retired_tx is null group by kind",
    )?;
    st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
}

/// The kinds a session's project places: one a session makes about its own work.  A memory is not one: its scope names
/// its project.
const BY_SESSION: &[&str] = &[
    "task", "plan", "spec", "section", "decision", "ruling", "note", "run",
];

/// A row to place.
struct Lost {
    n: i64,
    kind: String,
    data: Value,
    created_tx: i64,
}

/// Run the backfill when the schema step asked for it.
pub(crate) fn run(b: &saman::Blocking, conn: &mut Connection) -> villa::Result<()> {
    let pending: i64 = conn
        .query_row("select count(*) from meta where key = ?1", [PENDING], |r| {
            r.get(0)
        })
        .map_err(sql)?;
    if pending == 0 {
        return Ok(());
    }
    conn.execute_batch("begin immediate").map_err(sql)?;
    let done = place(b, conn).and_then(|()| conn.execute_batch("commit").map_err(sql));
    // the first error is the answer: a rollback that fails too leaves a transaction that ends with the connection
    if done.is_err()
        && let Err(e) = conn.execute_batch("rollback")
    {
        tracing::warn!("work.db: the rollback failed too: {e}");
    }
    done
}

fn sql(e: urdr::SqliteError) -> villa::Error {
    villa::Error::internal(format!("work.db: the projects of its records: {e}"))
}

fn write(e: urdr::graph::WriteError) -> villa::Error {
    villa::Error::internal(format!("work.db: the projects of its records: {e}"))
}

fn place(b: &saman::Blocking, conn: &mut Connection) -> villa::Result<()> {
    let lost = lost(conn).map_err(sql)?;
    let at: f64 = conn
        .query_row(
            "select max(coalesce((select max(at) from tx), 0), unixepoch('subsec'))",
            [],
            |r| r.get(0),
        )
        .map_err(sql)?;
    let mut guard = Guard::default();
    crate::grants::register(&mut guard);
    let meta = TxMeta::new("hub", Class::System, "schema:project");
    let mut tx = Tx::in_rule(conn, meta, at, Arc::new(guard)).map_err(sql)?;
    let mut folders: HashMap<PathBuf, Option<i64>> = HashMap::new();
    for row in lost {
        let mut found = of_record(tx.sql(), &row).map_err(sql)?;
        if found.is_none()
            && let Some(dir) = folder_of(b, &row)
        {
            found = match folders.get(&dir) {
                Some(known) => *known,
                None => {
                    let n = of_folder(b, &mut tx, &dir)?;
                    folders.insert(dir, n);
                    n
                }
            };
        }
        if found.is_none() && BY_SESSION.contains(&row.kind.as_str()) {
            found = of_session(tx.sql(), row.created_tx).map_err(sql)?;
        }
        if let Some(p) = found {
            entity::update(
                &mut tx,
                row.n,
                None,
                Changes {
                    project: Some(Some(p)),
                    ..Changes::default()
                },
            )
            .map_err(write)?;
        }
    }
    for (kind, count) in unplaced(tx.sql()).map_err(sql)? {
        tracing::info!("work.db: {count} {kind} record(s) stay without a project");
    }
    // the same pass gives each memory the title of before the title held the description
    crate::write::memory::retitle(&mut tx).map_err(write)?;
    meta::delete(&tx, PENDING).map_err(sql)?;
    bind_again(tx.sql()).map_err(sql)?;
    tx.release_in_rule().map_err(sql)
}

fn lost(conn: &Connection) -> Result<Vec<Lost>, urdr::SqliteError> {
    let mut st = conn.prepare(
        "select n, kind, data, created_tx from entity where project is null and hub = 0 and retired_tx is null \
         order by n",
    )?;
    st.query_map([], |r| {
        let data: String = r.get(2)?;
        Ok(Lost {
            n: r.get(0)?,
            kind: r.get(1)?,
            data: serde_json::from_str(&data).unwrap_or(Value::Null),
            created_tx: r.get(3)?,
        })
    })?
    .collect()
}

/// The project of the record ROW itself names: that of its scope (`project:NAME`), or of the research it was found
/// in.  Rows come oldest first, so that record is placed before.
fn of_record(conn: &Connection, row: &Lost) -> Result<Option<i64>, urdr::SqliteError> {
    if let Some(name) = row.data["scope"]
        .as_str()
        .and_then(|s| s.strip_prefix("project:"))
    {
        return Ok(Home::named(conn, name)?.project_n());
    }
    Ok(match row.data["research"].as_str() {
        Some(id) => entity::by_id(conn, id)?.and_then(|e| e.project),
        None => None,
    })
}

/// The folder ROW's facts name: that of the file it was read from, or its worktree.  A worktree that was removed
/// stands for the checkout that held it (`<checkout>/.claude/worktrees/<name>`); another folder that is gone places
/// nothing.
fn folder_of(b: &saman::Blocking, row: &Lost) -> Option<PathBuf> {
    let d = &row.data;
    let file = d["records"]["file"]
        .as_str()
        .or_else(|| d["ledger"].as_str());
    let named = match file {
        Some(f) => Path::new(f).parent()?,
        None => Path::new(d["worktree"].as_str()?),
    };
    if !named.is_absolute() {
        return None;
    }
    let exists = |p: &Path| eitri::fs::metadata(b, p).is_ok_and(|m| m.is_dir());
    if exists(named) {
        return Some(named.to_path_buf());
    }
    let checkout = named
        .ancestors()
        .find(|a| a.ends_with(".claude/worktrees"))?
        .parent()?
        .parent()?;
    exists(checkout).then(|| checkout.to_path_buf())
}

/// The project of DIR's repository, made when new.  `None` outside a repository, when git cannot answer, and when the
/// folder matches two projects.
fn of_folder(b: &saman::Blocking, tx: &mut Tx<'_>, dir: &Path) -> villa::Result<Option<i64>> {
    let found = match project::resolve(b, dir) {
        Ok(found) => found,
        Err(e) => {
            tracing::warn!("work.db: the project of {}: {e}", dir.display());
            return Ok(None);
        }
    };
    let Some(found) = found else {
        return Ok(None);
    };
    match project::register(tx, &found) {
        Ok(n) => Ok(Some(n)),
        Err(urdr::graph::WriteError::Refused(why)) => {
            tracing::warn!("work.db: the project of {}: {why}", dir.display());
            Ok(None)
        }
        Err(e) => Err(write(e)),
    }
}

/// The one project the session of transaction TX wrote in; `None` when it wrote in none or in several.
fn of_session(conn: &Connection, tx: i64) -> Result<Option<i64>, urdr::SqliteError> {
    let mut st = conn.prepare(
        "select distinct t2.project from tx t join tx t2 on t2.session = t.session \
         where t.id = ?1 and t2.project is not null limit 2",
    )?;
    let found = st
        .query_map([tx], |r| r.get(0))?
        .collect::<Result<Vec<i64>, _>>()?;
    Ok(match found.as_slice() {
        [one] => Some(*one),
        _ => None,
    })
}

/// A repository that was bound before this step has no grant on the project folder around it: say the command that
/// makes it (only the user grants).
fn bind_again(conn: &Connection) -> Result<(), urdr::SqliteError> {
    for b in crate::bindings::list(conn)? {
        if project::around(conn, &b.root)?.is_some() {
            tracing::info!(
                "to let the agents in {} read the records of the project folder around it, run `ratatoskr outside \
                 bind --kind {} --root {} --role {}`",
                b.root.display(),
                b.kind,
                b.root.display(),
                crate::bindings::role_word(b.role)
            );
        }
    }
    Ok(())
}
