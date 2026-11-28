//! A session's life in `asession` (runtime.db): the one store of its [`Row`] (docs/develop/hub.md, "A session's
//! life").  A write lands only over an older version (`rev`), so a late write never takes a session back; a delivered
//! wake leaves the `wake` table and joins the session's queue in one transaction; a row that does not read back is
//! `Ended(Unreadable)`, never a default.
//!
//! The row's columns (migration 21): `life` (the [`Life`] as JSON; none: a row from before the store, which starts
//! as a new session's), `since`, `turn`, `holds`, `queue`, `relaunches` (JSON), `rev`, and `ended_at` (an ended
//! session's `at`, what [`prune_ended`] reads).  `meta` keeps the session's notes (its topic note, design document
//! and module env), read back at its relaunch.

use super::super::queue::{Queue, Queued};
use super::life::{EndReason, Holds, Life, Row, Stamp, TurnMark};
use serde::Serialize;
use serde_json::Value;

/// V as the JSON a column keeps.
fn json<T: Serialize>(v: &T) -> Result<String, urdr::Error> {
    serde_json::to_string(v).map_err(|e| urdr::Error::Io(std::io::Error::other(e)))
}

/// The columns of a row, as read.
type Cols = (
    Option<String>,
    Option<i64>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<i64>,
);

/// A row from its columns: one that does not parse is `Ended(Unreadable)`, with the version it had.
fn row_of((life, since, turn, holds, queue, relaunches, rev): Cols) -> Row {
    let rev = rev.map_or(0, |r| r.max(0) as u64);
    let since = since.map_or(0, |s| s.max(0) as Stamp);
    let Some(life) = life else {
        return Row { rev, ..Row::new() };
    };
    let parsed = (|| -> Result<Row, serde_json::Error> {
        Ok(Row {
            life: serde_json::from_str::<Life>(&life)?,
            since,
            turn: match turn {
                Some(t) => serde_json::from_str::<TurnMark>(&t)?,
                None => TurnMark::Idle,
            },
            holds: match holds {
                Some(h) => serde_json::from_str::<Holds>(&h)?,
                None => Holds::new(),
            },
            queue: match queue {
                Some(q) => serde_json::from_str::<Queue>(&q)?,
                None => Queue::default(),
            },
            relaunches: match relaunches {
                Some(r) => serde_json::from_str::<Vec<Stamp>>(&r)?,
                None => Vec::new(),
            },
            rev,
        })
    })();
    parsed.unwrap_or_else(|e| Row {
        life: Life::Ended {
            reason: EndReason::Unreadable { why: e.to_string() },
            at: since,
        },
        since,
        rev,
        ..Row::new()
    })
}

/// SID's row, none when the hub holds no such session.
pub async fn read(db: &urdr::Handle, sid: &str) -> Result<Option<Row>, urdr::Error> {
    let sid = sid.to_owned();
    let cols = db
        .read(move |c| {
            let mut q = c.prepare(
                "select life, since, turn, holds, queue, relaunches, rev from asession where sid = ?1",
            )?;
            let mut rows = q.query_map([sid], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            })?;
            Ok(rows.next().transpose()?)
        })
        .await?;
    Ok(cols.map(row_of))
}

/// ROW as SID's, when its version is newer than the one kept (false: a newer one is there, or no such session).
pub async fn write(db: &urdr::Handle, sid: &str, row: &Row) -> Result<bool, urdr::Error> {
    let ended_at = match &row.life {
        Life::Ended { at, .. } => Some(*at as i64),
        _ => None,
    };
    let cols = (
        json(&row.life)?,
        row.since as i64,
        json(&row.turn)?,
        json(&row.holds)?,
        json(&row.queue)?,
        json(&row.relaunches)?,
        row.rev as i64,
        ended_at,
        sid.to_owned(),
    );
    db.write(move |c| {
        Ok(c.execute(
            "update asession set life = ?1, since = ?2, turn = ?3, holds = ?4, queue = ?5, relaunches = ?6, \
             rev = ?7, ended_at = ?8 where sid = ?9 and (rev is null or rev < ?7)",
            cols,
        )? == 1)
    })
    .await
}

/// The wake of JOB delivered to SID: its `wake` row gone and ITEM at the end of SID's queue, in one transaction (false:
/// no such wake, or no such session).  The row's version moves with it.
pub async fn deliver_wake(
    db: &urdr::Handle,
    job: &str,
    sid: &str,
    item: Queued,
) -> Result<bool, urdr::Error> {
    let (job, sid) = (job.to_owned(), sid.to_owned());
    db.write(move |c| {
        let waits = c.query_row(
            "select count(*) from wake where job = ?1 and session = ?2",
            (&job, &sid),
            |r| r.get::<_, i64>(0),
        )?;
        let cols: Option<(Option<String>, Option<i64>)> = {
            let mut q = c.prepare("select queue, rev from asession where sid = ?1")?;
            let mut rows = q.query_map([&sid], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.next().transpose()?
        };
        let (Some((queue, rev)), 1..) = (cols, waits) else {
            return Ok(false);
        };
        let mut queue: Queue = match queue {
            Some(q) => {
                serde_json::from_str(&q).map_err(|e| urdr::Error::Io(std::io::Error::other(e)))?
            }
            None => Queue::default(),
        };
        queue.push_keyed(item.text, item.origin, item.steer, item.key);
        c.execute(
            "update asession set queue = ?2, rev = ?3 where sid = ?1",
            (&sid, json(&queue)?, rev.unwrap_or(0) + 1),
        )?;
        c.execute("delete from wake where job = ?1", [&job])?;
        Ok(true)
    })
    .await
}

/// What SID's end leaves behind in `runtime.db`, gone in one transaction: its delegation and the wakes of its jobs (its
/// row stays, the tombstone).
pub async fn end_rows(db: &urdr::Handle, sid: &str) -> Result<(), urdr::Error> {
    let sid = sid.to_owned();
    db.write(move |c| {
        c.execute("delete from delegation where sid = ?1", [&sid])?;
        c.execute("delete from wake where session = ?1", [&sid])?;
        Ok(())
    })
    .await
}

/// The ended sessions' rows from before BEFORE, gone (with their delegation): how many.
pub async fn prune_ended(db: &urdr::Handle, before: Stamp) -> Result<usize, urdr::Error> {
    let before = before as i64;
    db.write(move |c| {
        c.execute(
            "delete from delegation where sid in (select sid from asession where ended_at < ?1)",
            [before],
        )?;
        Ok(c.execute("delete from asession where ended_at < ?1", [before])?)
    })
    .await
}

/// SID's notes (its topic note, design document and module env) kept for its relaunch.
pub async fn write_meta(db: &urdr::Handle, sid: &str, meta: &Value) -> Result<(), urdr::Error> {
    let (sid, meta) = (sid.to_owned(), meta.to_string());
    db.write(move |c| {
        c.execute("update asession set meta = ?2 where sid = ?1", (sid, meta))?;
        Ok(())
    })
    .await
}

/// SID's notes as [`write_meta`] kept them (null: none, or no such session).
pub async fn read_meta(db: &urdr::Handle, sid: &str) -> Result<Value, urdr::Error> {
    let sid = sid.to_owned();
    let meta: Option<String> = db
        .read(move |c| {
            let mut q = c.prepare("select meta from asession where sid = ?1")?;
            let mut rows = q.query_map([sid], |r| r.get::<_, Option<String>>(0))?;
            Ok(rows.next().transpose()?.flatten())
        })
        .await?;
    Ok(meta
        .and_then(|m| serde_json::from_str(&m).ok())
        .unwrap_or(Value::Null))
}
